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
type SmartPlaylist = RouteData<'GET /api/v3/smart-playlists/{playlist_id}'>;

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
	place: 'yours',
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
function routes(
	state: {
		name: string;
		min: number;
		revision: number;
		limit: number | null;
		failNextCreate?: boolean;
	} = { name: 'Keepers', min: 5, revision: 1, limit: null }
) {
	const definition = (): SmartPlaylist => ({
		id: 'ratings',
		name: state.name,
		revision: state.revision,
		rule_group: {
			match: 'all',
			rules: [{ field: 'rating', op: 'at_least', value: state.min }]
		},
		sort: 'title',
		order: 'asc',
		limit: state.limit,
		track_count: 2,
		cover_urls: ['/api/v3/covers/album/alb-1?size=250&v=1'],
		artist_names: {}
	});
	return fakeApi({
		'GET /api/v3/smart-playlists/{playlist_id}': definition,
		'GET /api/v3/library/tracks': { items: [], total: 2, next: null },
		'GET /api/v3/smart-playlists/{playlist_id}/tracks': ({ query }) =>
			query.get('cursor') === 'next'
				? { items: [track('Side B')], next_cursor: null, total: 2 }
				: {
						items: [track(state.min === 5 ? 'Side A' : 'Four stars')],
						next_cursor: 'next',
						total: 2
					},
		'PUT /api/v3/smart-playlists/{playlist_id}': ({ body, query }) => {
			if (query.get('expected_revision') !== String(state.revision)) {
				return apiError(
					409,
					'CONFLICT',
					'This smart playlist has changed. Open it again before making changes.'
				);
			}
			const payload = body as {
				name: string;
				rule_group: SmartPlaylist['rule_group'];
				limit?: number | null;
			};
			state.name = payload.name;
			const first = payload.rule_group.rules[0];
			if (first?.field === 'rating' && typeof first.value === 'number') {
				state.min = first.value;
			}
			state.limit = payload.limit ?? null;
			state.revision++;
			return definition();
		},
		'POST /api/v3/smart-playlists': ({ body }) => {
			if (state.failNextCreate) {
				state.failNextCreate = false;
				return apiError(400, 'LIMIT_REACHED', 'You can save at most 100 smart playlists.');
			}
			const payload = body as {
				name: string;
				rule_group: SmartPlaylist['rule_group'];
				sort: SmartPlaylist['sort'];
				order: SmartPlaylist['order'];
				limit?: number | null;
			};
			return {
				id: 'saved-copy',
				name: payload.name,
				revision: 1,
				rule_group: payload.rule_group,
				sort: payload.sort,
				order: payload.order,
				limit: payload.limit ?? null,
				track_count: 2,
				cover_urls: [],
				artist_names: {}
			};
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
	await expect.element(page.getByText('5+ stars')).toBeVisible();
	await expect.element(page.getByText('2 tracks · Title (asc)')).toBeVisible();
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
			rule_group: { match: 'all', rules: [{ field: 'rating', op: 'at_least', value: 5 }] },
			sort: 'title',
			order: 'asc',
			limit: null,
			track_count: 2,
			cover_urls: [],
			artist_names: {}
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

it('edits rules, preserves unsaved draft on 409 conflict, and supports Reload latest and Save as new', async () => {
	const state = {
		name: 'Keepers',
		min: 5,
		revision: 1,
		limit: null as number | null,
		failNextCreate: false
	};
	const api = routes(state);
	const view = await renderWithQuery(SmartPlaylistPage, props());
	await expect.element(page.getByText('Side A', { exact: true })).toBeVisible();

	await page.getByRole('button', { name: 'Edit rules' }).click();
	const dialog = page.getByRole('dialog', { name: 'Edit smart playlist' });
	await expect.element(dialog).toBeVisible();
	await dialog.getByRole('combobox', { name: 'Rule 1 star rating' }).selectOptions('4');
	await dialog.getByRole('button', { name: 'Save changes' }).click();
	await expect.element(page.getByText('Four stars', { exact: true })).toBeVisible();
	await expect.element(page.getByText('4+ stars')).toBeVisible();
	expect(api.calls('PUT /api/v3/smart-playlists/{playlist_id}')[0]?.body).toEqual({
		name: 'Keepers',
		rule_group: { match: 'all', rules: [{ field: 'rating', op: 'at_least', value: 4 }] },
		sort: 'title',
		order: 'asc',
		limit: null
	});
	expect(
		api.calls('PUT /api/v3/smart-playlists/{playlist_id}')[0]?.query.get('expected_revision')
	).toBe('1');

	// Stale save -> 409 preserves the unsaved draft inside the open sheet.
	await page.getByRole('button', { name: 'Edit rules' }).click();
	state.name = 'Server Updated';
	state.min = 3;
	state.revision = 3;
	await dialog.getByRole('textbox', { name: 'Playlist name' }).fill('My Unsaved Draft');
	await dialog.getByRole('combobox', { name: 'Rule 1 star rating' }).selectOptions('2');
	await dialog.getByRole('button', { name: 'Save changes' }).click();
	await expect
		.element(
			dialog.getByText('This playlist was changed on another device. Your draft is still here.')
		)
		.toBeVisible();
	await expect
		.element(dialog.getByRole('textbox', { name: 'Playlist name' }))
		.toHaveValue('My Unsaved Draft');
	await expect
		.element(dialog.getByRole('combobox', { name: 'Rule 1 star rating' }))
		.toHaveValue('2');

	// Reload latest fetches the server copy and replaces the draft.
	await dialog.getByRole('button', { name: 'Reload latest' }).click();
	await expect
		.element(dialog.getByRole('textbox', { name: 'Playlist name' }))
		.toHaveValue('Server Updated');
	await expect
		.element(dialog.getByRole('combobox', { name: 'Rule 1 star rating' }))
		.toHaveValue('3');

	// Trigger 409 again, verify a failed Save as new surfaces its error while keeping the banner,
	// then retry Save as new to persist the draft as a brand-new playlist.
	state.revision = 4;
	state.failNextCreate = true;
	await dialog.getByRole('textbox', { name: 'Playlist name' }).fill('Forked Draft');
	await dialog.getByRole('button', { name: 'Save changes' }).click();
	await expect
		.element(
			dialog.getByText('This playlist was changed on another device. Your draft is still here.')
		)
		.toBeVisible();
	await dialog.getByRole('button', { name: 'Save as new' }).click();
	await expect.element(dialog.getByText('You can save at most 100 smart playlists.')).toBeVisible();
	await expect.element(dialog.getByRole('button', { name: 'Reload latest' })).toBeVisible();
	await dialog.getByRole('button', { name: 'Save as new' }).click();

	await expect.poll(() => testGoto.mock.calls.at(-1)?.[0]).toBe('/playlists/smart/saved-copy');
	const postCalls = api.calls('POST /api/v3/smart-playlists');
	expect(postCalls).toHaveLength(2);
	const postBody = postCalls[1]?.body as Record<string, unknown>;
	expect(postBody?.name).toBe('Forked Draft');
	expect(postBody?.idempotency_key).toEqual(expect.any(String));
	expect(postBody?.idempotency_key).toBe(
		(postCalls[0]?.body as Record<string, unknown>)?.idempotency_key
	);

	// Another signed-in client changes the rule while this page is closed.
	await view.unmount();
	state.min = 2;
	state.revision = 5;
	await renderWithQuery(SmartPlaylistPage, props(), { client: view.client });
	await expect.element(page.getByText('2+ stars')).toBeVisible();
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

it('plays the displayed random order for Play All and Shuffle without drawing a new shuffle', async () => {
	const calls: URLSearchParams[] = [];
	const api = fakeApi({
		'GET /api/v3/smart-playlists/{playlist_id}': {
			id: 'ratings',
			name: 'Random mix',
			revision: 1,
			rule_group: { match: 'all', rules: [{ field: 'rating', op: 'at_least', value: 4 }] },
			sort: 'random',
			order: 'asc',
			limit: null,
			track_count: 2,
			cover_urls: [],
			artist_names: {}
		},
		'GET /api/v3/smart-playlists/{playlist_id}/tracks': ({ query }) => {
			calls.push(new URLSearchParams(query));
			if (query.get('cursor') === 'next') {
				return { items: [track('Side B')], next_cursor: null, total: 2 };
			}
			if (query.get('seed')) {
				return { items: [track('Side A')], next_cursor: 'next', total: 2 };
			}
			return { items: [track('Side C')], next_cursor: null, total: 2 };
		},
		'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: {} }
	});
	const play = vi.spyOn(playerStore, 'playQueue').mockImplementation(() => {});
	const append = vi.spyOn(playerStore, 'appendQueueSilent').mockImplementation(() => {});
	const shuffleOrder = vi.spyOn(playerStore, 'regenerateShuffleOrder').mockImplementation(() => {});
	try {
		await renderWithQuery(SmartPlaylistPage, props());
		await expect.element(page.getByText('Side A', { exact: true })).toBeVisible();
		const firstPage = calls.find((query) => !query.get('cursor'));
		expect(firstPage?.get('seed')).toBeTruthy();

		await page.getByRole('button', { name: 'Play All' }).click();
		await expect.poll(() => play.mock.calls.length).toBe(1);
		await expect
			.poll(() => [
				...play.mock.calls[0]![0].map((item) => item.trackName),
				...append.mock.calls.flatMap((call) => call[0].map((item) => item.trackName))
			])
			.toEqual(['Side A', 'Side B']);
		expect(play.mock.calls[0]?.[2]).toBe(false);

		await page.getByRole('button', { name: 'Shuffle' }).click();
		await expect.poll(() => play.mock.calls.length).toBe(2);
		await expect
			.poll(() => [
				...play.mock.calls[1]![0].map((item) => item.trackName),
				...append.mock.calls.slice(1).flatMap((call) => call[0].map((item) => item.trackName))
			])
			.toEqual(['Side A', 'Side B']);
		expect(calls.filter((query) => !query.get('cursor')).every((query) => query.get('seed'))).toBe(
			true
		);
		expect(calls.some((query) => query.get('limit') === '500')).toBe(false);
		expect(api.calls('GET /api/v3/smart-playlists/{playlist_id}/tracks').length).toBeGreaterThan(0);
		expect(shuffleOrder).not.toHaveBeenCalled();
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
