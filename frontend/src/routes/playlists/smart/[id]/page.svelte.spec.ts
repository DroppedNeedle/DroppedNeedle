import { page } from 'vitest/browser';
import { beforeEach, expect, it, onTestFinished, vi } from 'vitest';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { testGoto } from '$lib/test/page.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { PlaylistQueryKeyFactory as keys } from '$lib/features/playlists/queries/PlaylistQueryKeyFactory';

vi.mock('$app/navigation', async () => ({
	goto: (await import('$lib/test/page.svelte')).testGoto
}));

import SmartPlaylistPage from './+page.svelte';

type Track = RouteData<'GET /api/v3/smart-playlists/{playlist_id}/tracks'>['items'][number];

const track = (title: string): Track => ({
	id: title,
	title,
	album_id: 'album-' + title,
	album_title: 'Collection',
	artist_name: 'Quartet',
	album_artist_name: 'Quartet',
	art_missing: true,
	cover_available: false,
	favorite: false,
	disc_number: 1,
	track_number: 1,
	duration_seconds: 228,
	file_size_bytes: 1024,
	format: 'flac',
	row_revision: 1
});

const props = () => ({
	params: { id: 'ratings' },
	data: { primarySource: 'listenbrainz' as const, user: authStore.user }
});

// Two pages of matches: Side A, then Side B after the cursor. `rule`
// stands for the saved rule, which another client may change.
function routes(rule = { min: 5, revision: 1 }) {
	const definition = () => ({
		id: 'ratings',
		name: 'Keepers',
		revision: rule.revision,
		min_rating: rule.min,
		track_count: 2,
		cover_urls: []
	});
	return fakeApi({
		'GET /api/v3/smart-playlists/{playlist_id}': definition,
		'GET /api/v3/smart-playlists/{playlist_id}/tracks': ({ query }) =>
			query.get('cursor') === 'next'
				? { items: [track('Side B')], next_cursor: null, total: 2 }
				: {
						items: [track(rule.min === 5 ? 'Side A' : 'Four stars')],
						next_cursor: 'next',
						total: 2
					},
		'PUT /api/v3/smart-playlists/{playlist_id}': ({ body, query }) => {
			if (query.get('expected_revision') !== String(rule.revision)) {
				return apiError(
					409,
					'CONFLICT',
					'This smart playlist has changed. Open it again before making changes.'
				);
			}
			rule.min = (body as { min_rating: number }).min_rating;
			rule.revision++;
			return definition();
		},
		'DELETE /api/v3/smart-playlists/{playlist_id}': undefined,
		'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: { 'Side A': 5 } }
	});
}

beforeEach(() => {
	testGoto.mockClear();
	authStore.setUser(
		toAuthUser({
			id: 'owner',
			role: 'user',
			display_name: 'Owner',
			email: null,
			avatar_url: null,
			username: 'owner',
			username_display: 'Owner'
		})
	);
});

it('shows the playlist hero and reads more songs as the list scrolls', async () => {
	routes();
	// Stars show beside each song from a tablet's width up.
	await page.viewport(1024, 900);
	onTestFinished(() => page.viewport(414, 896));
	await renderWithQuery(SmartPlaylistPage, props());

	await expect.element(page.getByRole('heading', { level: 1, name: 'Keepers' })).toBeVisible();
	await expect.element(page.getByText('Smart playlist', { exact: true })).toBeVisible();
	await expect.element(page.getByText('Rated 5 stars')).toBeVisible();
	await expect.element(page.getByText('2 songs')).toBeVisible();
	await expect.element(page.getByText('Side A', { exact: true })).toBeVisible();
	await expect.element(page.getByText('3:48').first()).toBeVisible();
	await expect
		.element(page.getByRole('group', { name: 'Side A: 5 of 5 stars' }))
		.toBeInTheDocument();
	await expect.element(page.getByText('Side B', { exact: true })).toBeVisible();
});

it('stops reading on when a page fails, and reads it again on Retry', async () => {
	let failNext = true;
	const api = fakeApi({
		'GET /api/v3/smart-playlists/{playlist_id}': {
			id: 'ratings',
			name: 'Keepers',
			revision: 1,
			min_rating: 5,
			track_count: 2,
			cover_urls: []
		},
		'GET /api/v3/smart-playlists/{playlist_id}/tracks': ({ query }) => {
			if (!query.get('cursor')) return { items: [track('Side A')], next_cursor: 'next', total: 2 };
			if (failNext) return apiError(503, 'SERVER_BUSY');
			return { items: [track('Side B')], next_cursor: null, total: 2 };
		},
		'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: {} }
	});
	const pageTwo = () =>
		api
			.calls('GET /api/v3/smart-playlists/{playlist_id}/tracks')
			.filter((call) => call.query.get('cursor') === 'next');
	await renderWithQuery(SmartPlaylistPage, props());

	await expect.element(page.getByText("Couldn't load more songs")).toBeVisible();
	expect(pageTwo()).toHaveLength(1);

	failNext = false;
	await page.getByRole('button', { name: 'Retry' }).click();
	await expect.element(page.getByText('Side B', { exact: true })).toBeVisible();
	expect(pageTwo()).toHaveLength(2);
	expect(page.getByText("Couldn't load more songs").elements()).toHaveLength(0);
});

it('starts again from the first match when the rule changes', async () => {
	const rule = { min: 5, revision: 1 };
	const api = routes(rule);
	const view = await renderWithQuery(SmartPlaylistPage, props());
	await expect.element(page.getByText('Side A', { exact: true })).toBeVisible();

	await page.getByRole('button', { name: 'Edit rule' }).click();
	await page.getByRole('combobox', { name: 'My rating is at least' }).selectOptions('4');
	await page.getByRole('button', { name: 'Save' }).click();
	await expect.element(page.getByText('Four stars', { exact: true })).toBeVisible();
	await expect.element(page.getByText('Rated 4+ stars')).toBeVisible();
	expect(api.calls('PUT /api/v3/smart-playlists/{playlist_id}')[0]?.body).toEqual({
		name: 'Keepers',
		min_rating: 4
	});
	expect(
		api.calls('PUT /api/v3/smart-playlists/{playlist_id}')[0]?.query.get('expected_revision')
	).toBe('1');

	// A stale save shows the conflict message and refreshes the definition.
	await page.getByRole('button', { name: 'Edit rule' }).click();
	rule.min = 3;
	rule.revision = 3;
	await page.getByRole('combobox', { name: 'My rating is at least' }).selectOptions('2');
	await page.getByRole('button', { name: 'Save' }).click();
	await expect
		.element(page.getByRole('alert'))
		.toHaveTextContent('This smart playlist has changed. Open it again before making changes.');
	await page.getByRole('button', { name: 'Cancel' }).click();
	await expect.element(page.getByText('Rated 3+ stars')).toBeVisible();

	// Another signed-in client changes the rule while this page is closed.
	await view.unmount();
	rule.min = 2;
	rule.revision = 4;
	await renderWithQuery(SmartPlaylistPage, props(), { client: view.client });
	await expect.element(page.getByText('Rated 2+ stars')).toBeVisible();
});

it('queues every match for Play All and Shuffle, not one page', async () => {
	routes();
	const play = vi.spyOn(playerStore, 'playQueue').mockImplementation(() => {});
	const append = vi.spyOn(playerStore, 'appendQueueSilent').mockImplementation(() => {});
	vi.spyOn(playerStore, 'regenerateShuffleOrder').mockImplementation(() => {});
	try {
		await renderWithQuery(SmartPlaylistPage, props());
		await page.getByRole('button', { name: 'Play All' }).click();
		await expect.poll(() => append.mock.calls.length).toBe(1);
		expect(play.mock.calls[0]?.[0].map((item) => item.trackName)).toEqual(['Side A']);
		expect(play.mock.calls[0]?.[2]).toBe(false);
		expect(append.mock.calls[0]?.[0].map((item) => item.trackName)).toEqual(['Side B']);

		await page.getByRole('button', { name: 'Shuffle' }).click();
		await expect.poll(() => append.mock.calls.length).toBe(2);
		expect(play.mock.calls[1]?.[2]).toBe(true);
	} finally {
		vi.restoreAllMocks();
	}
});

it('deletes the playlist behind a plain confirm and goes back to Playlists', async () => {
	const api = routes();
	const { client } = await renderWithQuery(SmartPlaylistPage, props());

	await page.getByLabelText('Smart playlist actions').click();
	await page.getByRole('menuitem', { name: 'Delete smart playlist' }).click();
	await expect
		.element(page.getByText('Delete "Keepers"? Your songs and ratings stay.'))
		.toBeVisible();
	expect(page.getByRole('textbox').elements()).toHaveLength(0);
	await page.getByRole('button', { name: 'Delete', exact: true }).click();

	await expect.poll(() => testGoto.mock.calls.at(-1)?.[0]).toBe('/playlists');
	expect(api.calls('DELETE /api/v3/smart-playlists/{playlist_id}')).toHaveLength(1);
	expect(
		api.calls('DELETE /api/v3/smart-playlists/{playlist_id}')[0]?.query.get('expected_revision')
	).toBe('1');
	// Back to the deleted playlist's page shows nothing kept from before.
	expect(client.getQueryData(keys.smartDetail('owner', 'ratings'))).toBeUndefined();
	expect(client.getQueryData(keys.smartTracks('owner', 'ratings'))).toBeUndefined();
});
