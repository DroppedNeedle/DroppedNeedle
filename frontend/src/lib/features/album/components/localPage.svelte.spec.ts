import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { apiError, fakeApi, type FakeApi, type RouteData } from '$lib/test/api';
import { makeTrack, signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';

vi.mock('$app/state', () => ({
	page: { params: { id: 'local-album-1' }, url: new URL('http://localhost/album/local-album-1') }
}));
vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$lib/features/player/state/player.svelte', () => ({
	playerStore: {
		playQueue: vi.fn(),
		addMultipleToQueue: vi.fn(),
		playMultipleNext: vi.fn(),
		dropTracks: vi.fn()
	}
}));

import LocalAlbumPage from './LocalAlbumPage.svelte';
import { goto } from '$app/navigation';
import { clearCoverRefresh } from '$lib/media/coverRefresh.svelte';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { toastStore } from '$lib/stores/toast';
import { applyEffects, ratingSharingChanged, ratingsChanged } from '$lib/queries/effects';
import { withBasePath } from '$lib/utils/basePath';
import { profileHref } from '$lib/features/settings/state/settingsPages';
import { queryClient } from '$lib/queries/QueryClient';

const album: RouteData<'GET /api/v3/library/albums/{id}'> = {
	id: 'local-album-1',
	title: 'Local Only Album',
	artist_id: 'local-artist-1',
	artist_name: 'Local Artist',
	identity_state: 'local_only',
	guess_contradicted: false,
	is_compilation: false,
	track_count: 1,
	total_duration_seconds: 181,
	total_size_bytes: 1024,
	format: 'flac',
	year: 2026,
	cover_available: false,
	art_missing: false,
	favorite: false,
	place: 'yours',
	date_added: 1,
	row_revision: 3,
	listing_revision: 1,
	can_forget: false,
	grouping_locked: false
};

const track: RouteData<'GET /api/v3/library/albums/{id}/tracks'>['items'][number] = makeTrack({
	id: 'local-track-1',
	title: 'Unmatched Song',
	album_id: album.id,
	album_title: album.title,
	artist_id: album.artist_id,
	artist_name: album.artist_name,
	album_artist_id: album.artist_id,
	album_artist_name: album.artist_name,
	year: 2026,
	genre: 'Electronic',
	duration_seconds: 181,
	bit_rate: 900000,
	sample_rate: 48000,
	bit_depth: 24,
	channels: 2,
	art_missing: false
});

const appearance: RouteData<'GET /api/v3/me/appearance'> = {
	theme: null,
	sidebar_expanded: false,
	custom_css: { text: '', enabled: true, saved_at: null },
	site: { css: '', allow_user_css: true, direct_remote_images: true },
	stored: false,
	track_popularity_flames: 'all'
};

function fakeLibrary(options: { downloadAllowed: boolean; verified?: string[] }): FakeApi {
	return fakeApi({
		'GET /api/v3/me/shares': { can_share: false, max_days: 365, shares: [] },
		'GET /api/v3/me/appearance': appearance,
		'GET /api/v3/library/albums/{id}': album,
		'GET /api/v3/library/albums/{id}/tracks': {
			items: [track],
			total: 1,
			offset: 0,
			limit: 100,
			verified_track_ids: options.verified ?? []
		},
		'GET /api/v3/download/access': { allowed: options.downloadAllowed },
		'GET /api/v3/library/albums/{album_id}/edition': {
			album_id: album.id,
			candidates: [],
			edition_kind: 'none',
			files_by_itself: true,
			keeps_own_tags: false,
			identifying: false,
			identity_revision: 0,
			placing: null,
			reason: { code: 'UNIDENTIFIED', message: 'Not matched yet.', action: '' },
			release_mbid: null,
			release_group_mbid: null,
			state: 'unidentified',
			undo_available: false,
			writing: false,
			disputed_tracks: [],
			looks_wrong: false,
			looks_wrong_count: 0
		},
		'GET /api/v3/library/albums/{album_id}/history': { items: [] },
		'GET /api/v3/library/tracks/{id}/loudness': {},
		'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: {} },
		'GET /api/v3/discover/found': { items: [] }
	});
}

beforeEach(() => {
	localStorage.clear();
	clearCoverRefresh();
	signInAs('user');
});

describe('an album on the server, for a person whose adds wait', () => {
	it('asks to add it by its local id, then waits and does not play', async () => {
		const api = fakeLibrary({ downloadAllowed: true });
		let place: 'on_server' | 'waiting' | 'yours' = 'on_server';
		api.use({
			'GET /api/v3/library/albums/{id}': () => ({ ...album, place }),
			'POST /api/v3/me/library/albums': () => {
				place = 'waiting';
				return { albums: [{ id: album.id, place }] };
			},
			'DELETE /api/v3/me/library/albums': () => {
				place = 'on_server';
				return { removed: [{ album_id: album.id, whole: true, track_ids: [] }] };
			}
		});
		// The switch waits adds only on an own library: a whole one adds and plays.
		signInAs('user', { adds_need_approval: true, library_mode: 'whole' });
		const whole = await renderWithQuery(LocalAlbumPage, { albumId: album.id });
		await expect.element(page.getByRole('button', { name: 'Add to my library' })).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Play', exact: true })).toBeVisible();
		whole.unmount();

		signInAs('user', { adds_need_approval: true, library_mode: 'own' });
		// The Add's refresh goes to the app's client, as in the app.
		await renderWithQuery(LocalAlbumPage, { albumId: album.id }, { client: queryClient });

		await expect.element(page.getByText('On the server')).toBeVisible();
		expect(page.getByRole('button', { name: 'Play', exact: true }).elements()).toHaveLength(0);
		await page.getByRole('button', { name: 'Ask to add' }).click();
		await expect.element(page.getByText('Waiting for approval')).toBeVisible();
		expect(api.calls('POST /api/v3/me/library/albums')[0]?.body).toEqual({
			album_ids: [album.id]
		});
		await expect.element(page.getByRole('button', { name: 'Cancel ask' })).toBeVisible();
		await expect.element(page.getByText('Plays once an admin approves it.')).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Play Unmatched Song' })).toBeDisabled();

		// Once theirs, Remove asks first and offers no Undo: adding it back waits again.
		place = 'yours';
		await queryClient.invalidateQueries();
		const toast = vi.spyOn(toastStore, 'show');
		await page.getByLabelText('More album actions').click();
		await page.getByRole('menuitem', { name: 'Remove from my library' }).click();
		await expect
			.element(page.getByText("Adding it back will need an admin's approval."))
			.toBeVisible();
		await page.getByRole('dialog').getByRole('button', { name: 'Remove', exact: true }).click();
		await expect.poll(() => api.calls('DELETE /api/v3/me/library/albums').length).toBe(1);
		await expect
			.poll(() => toast.mock.calls.at(-1)?.[0])
			.toEqual({ message: 'Removed from your library.', type: 'info', action: undefined });
		toast.mockRestore();
	});
});

describe('an album they have a part of', () => {
	const song = (id: string, title: string, place: typeof track.place): typeof track => ({
		...track,
		id,
		title,
		place
	});
	const tracksPage = (items: (typeof track)[]) => ({
		items,
		total: items.length,
		offset: 0,
		limit: 100,
		verified_track_ids: []
	});

	async function songMenu(title: string) {
		await page
			.getByRole('listitem')
			.filter({ hasText: title })
			.getByLabelText('More actions')
			.click();
	}

	it('counts, plays and removes the songs they have, and adds one they lack', async () => {
		const api = fakeLibrary({ downloadAllowed: true });
		api.use({
			'GET /api/v3/library/albums/{id}': { ...album, track_count: 3, mine_track_count: 2 },
			'GET /api/v3/library/albums/{id}/tracks': tracksPage([
				song('t-1', 'Opener', 'yours'),
				song('t-2', 'Interlude', 'on_server'),
				song('t-3', 'Closer', 'yours')
			]),
			'POST /api/v3/me/library/tracks': { tracks: [{ id: 't-2', place: 'yours' }] },
			'DELETE /api/v3/me/library/tracks': { tracks: [{ id: 't-1', place: 'on_server' }] },
			'POST /api/v3/me/library/albums': { albums: [{ id: album.id, place: 'yours' }] }
		});
		const played = vi.mocked(playerStore.playQueue);
		played.mockClear();
		const playedIds = () => played.mock.calls.at(-1)?.[0].map((item) => item.trackSourceId);
		await renderWithQuery(LocalAlbumPage, { albumId: album.id });

		await expect.element(page.getByText('2 of 3 tracks')).toBeVisible();
		await page.getByRole('button', { name: 'Play', exact: true }).click();
		expect(playedIds()).toEqual(['t-1', 't-3']);

		// A song they lack plays from its own row, with the ones they have.
		const lacked = page.getByRole('listitem').filter({ hasText: 'Interlude' });
		await expect.element(lacked.getByText('On the server')).toBeVisible();
		await page.getByRole('button', { name: 'Play Interlude' }).click();
		expect(playedIds()).toEqual(['t-1', 't-2', 't-3']);
		expect(played.mock.calls.at(-1)?.[1]).toBe(1);

		await page.getByRole('button', { name: 'Add Interlude to your library' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/me/library/tracks').map((call) => call.body))
			.toEqual([{ track_ids: ['t-2'] }]);

		const toast = vi.spyOn(toastStore, 'show');
		await songMenu('Opener');
		await page.getByRole('menuitem', { name: 'Remove from my library' }).click();
		await expect
			.poll(() => api.calls('DELETE /api/v3/me/library/tracks').map((call) => call.body))
			.toEqual([{ track_ids: ['t-1'] }]);
		await expect
			.poll(() => toast.mock.calls.at(-1)?.[0].message)
			.toBe('Removed from your library.');
		await toast.mock.calls.at(-1)?.[0].action?.run();
		expect(api.calls('POST /api/v3/me/library/tracks').at(-1)?.body).toEqual({
			track_ids: ['t-1']
		});
		toast.mockRestore();

		// Option A: "Add whole album" is visibly shown in the hero action row (not buried in overflow).
		const addWholeBtn = page.getByRole('button', { name: 'Add whole album' });
		await expect.element(addWholeBtn).toBeVisible();
		await addWholeBtn.click();
		await expect
			.poll(() => api.calls('POST /api/v3/me/library/albums').map((call) => call.body))
			.toEqual([{ album_ids: [album.id] }]);
	});

	it('takes the album out with its last song, and Undo puts back exactly that', async () => {
		const api = fakeLibrary({ downloadAllowed: true });
		const removed = [{ album_id: album.id, whole: false, track_ids: ['t-1'] }];
		api.use({
			'GET /api/v3/library/albums/{id}': { ...album, track_count: 2, mine_track_count: 1 },
			'GET /api/v3/library/albums/{id}/tracks': tracksPage([
				song('t-1', 'Opener', 'yours'),
				song('t-2', 'Interlude', 'on_server')
			]),
			'DELETE /api/v3/me/library/albums': { removed },
			'POST /api/v3/me/library/restore': { albums: [{ id: album.id, place: 'yours' }] }
		});
		const toast = vi.spyOn(toastStore, 'show');
		await renderWithQuery(LocalAlbumPage, { albumId: album.id });

		await expect.element(page.getByText('Opener')).toBeVisible();
		await songMenu('Opener');
		await page.getByRole('menuitem', { name: 'Remove from my library' }).click();
		await expect.element(page.getByText(/Opener is the last song of/)).toBeVisible();
		await page.getByRole('button', { name: 'Remove album' }).click();
		await expect
			.poll(() => api.calls('DELETE /api/v3/me/library/albums').map((call) => call.body))
			.toEqual([{ album_ids: [album.id] }]);
		expect(api.calls('DELETE /api/v3/me/library/tracks')).toHaveLength(0);

		await expect
			.poll(() => toast.mock.calls.at(-1)?.[0].message)
			.toBe('Removed from your library.');
		await toast.mock.calls.at(-1)?.[0].action?.run();
		expect(api.calls('POST /api/v3/me/library/restore').map((call) => call.body)).toEqual([
			{ albums: removed }
		]);
		toast.mockRestore();
	});

	it('asks for a song they lack when their adds wait, and confirms a Remove without Undo', async () => {
		const api = fakeLibrary({ downloadAllowed: true });
		api.use({
			'GET /api/v3/library/albums/{id}': { ...album, track_count: 4, mine_track_count: 2 },
			'GET /api/v3/library/albums/{id}/tracks': tracksPage([
				song('t-1', 'Opener', 'yours'),
				song('t-2', 'Interlude', 'on_server'),
				song('t-3', 'Closer', 'yours'),
				song('t-4', 'Encore', 'waiting')
			]),
			'POST /api/v3/me/library/tracks': { tracks: [{ id: 't-2', place: 'waiting' }] },
			'DELETE /api/v3/me/library/tracks': { tracks: [{ id: 't-1', place: 'on_server' }] }
		});
		signInAs('user', { adds_need_approval: true, library_mode: 'own' });
		const toast = vi.spyOn(toastStore, 'show');
		await renderWithQuery(LocalAlbumPage, { albumId: album.id });

		await expect.element(page.getByRole('button', { name: 'Play Interlude' })).toBeDisabled();
		await expect.element(page.getByRole('button', { name: 'Play Encore' })).toBeDisabled();
		await page.getByRole('button', { name: 'Ask to add Interlude to your library' }).click();
		await expect
			.poll(() => toast.mock.calls.at(-1)?.[0])
			.toEqual({ message: 'Waiting for approval.', type: 'info' });

		await songMenu('Opener');
		await page.getByRole('menuitem', { name: 'Remove from my library' }).click();
		await expect
			.element(page.getByRole('dialog').getByText("Adding it back will need an admin's approval."))
			.toBeVisible();
		expect(api.calls('DELETE /api/v3/me/library/tracks')).toHaveLength(0);
		await page.getByRole('dialog').getByRole('button', { name: 'Remove', exact: true }).click();
		await expect
			.poll(() => toast.mock.calls.at(-1)?.[0])
			.toEqual({ message: 'Removed from your library.', type: 'info', action: undefined });

		await songMenu('Encore');
		await page.getByRole('menuitem', { name: 'Cancel ask' }).click();
		await expect
			.poll(() => api.calls('DELETE /api/v3/me/library/tracks').at(-1)?.body)
			.toEqual({ track_ids: ['t-4'] });
		toast.mockRestore();
	});

	it('offers only the songs that are here when the copy on the server is short', async () => {
		const api = fakeLibrary({ downloadAllowed: true });
		const short = {
			...album,
			release_group_mbid: 'rg-1',
			place: 'on_server' as const,
			track_count: 2
		};
		api.use({
			'GET /api/v3/library/albums/{id}': { ...short, expected_track_count: 9 },
			'GET /api/v3/library/albums/{id}/tracks': tracksPage([
				song('t-1', 'Opener', 'on_server'),
				song('t-2', 'Interlude', 'on_server')
			]),
			'POST /api/v3/me/library/tracks': {
				tracks: [
					{ id: 't-1', place: 'yours' },
					{ id: 't-2', place: 'yours' }
				]
			}
		});
		const view = await renderWithQuery(LocalAlbumPage, { albumId: album.id });

		await expect.element(page.getByRole('button', { name: 'Add whole album' })).toBeVisible();
		await page.getByRole('button', { name: 'Add only these 2' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/me/library/tracks').map((call) => call.body))
			.toEqual([{ track_ids: ['t-1', 't-2'] }]);
		view.unmount();

		api.use({ 'GET /api/v3/library/albums/{id}': { ...short, expected_track_count: 2 } });
		await renderWithQuery(LocalAlbumPage, { albumId: album.id });
		await expect.element(page.getByRole('button', { name: 'Add to my library' })).toBeVisible();
		expect(page.getByRole('button', { name: /Add only/ }).elements()).toHaveLength(0);
	});
});

describe('local album page track menu', () => {
	it('hides the button and omits the menu Download item when restricted', async () => {
		expect.assertions(7);
		fakeLibrary({ downloadAllowed: false });
		await renderWithQuery(LocalAlbumPage, { albumId: album.id });

		await expect.element(page.getByText('Unmatched Song')).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Electronic' }))
			.toHaveAttribute('href', '/genre?name=Electronic');
		await expect
			.element(page.getByRole('button', { name: /Download album/ }))
			.not.toBeInTheDocument();
		await (await page.getByLabelText('More actions').all())[0].click();
		await expect.element(page.getByRole('menuitem', { name: 'Add to Queue' })).toBeVisible();
		expect(page.getByRole('menuitem', { name: 'Download' }).elements()).toHaveLength(0);
		expect(page.getByRole('menuitem', { name: 'Edit tags' }).elements()).toHaveLength(0);
		// An unverified recording has no copies to find.
		expect(page.getByRole('menuitem', { name: 'Find other copies' }).elements()).toHaveLength(0);
	});

	it("a verified track's menu finds its other copies, with stars kept current, and rates them all", async () => {
		const other = {
			...track,
			id: 'other-track',
			album_id: 'other-album',
			album_title: 'Other Album',
			release_group_mbid: 'rg-2',
			year: 2017,
			disc_number: 2,
			format: 'mp3',
			bit_rate: 320,
			sample_rate: null,
			bit_depth: null
		};
		let otherStars = 2;
		let trackStars = 4;
		const copies = {
			recording_mbid: 'aaaaaaaa-0000-4000-8000-000000000001',
			copies: [
				{ track, this_copy: true },
				{ track: other, this_copy: false }
			],
			sharing: false
		};
		const toastSpy = vi.spyOn(toastStore, 'show');
		const api = fakeLibrary({ downloadAllowed: false, verified: [track.id] });
		api.use({
			'GET /api/v3/library/tracks/{id}/copies': copies,
			'POST /api/v3/ratings/lookup': ({ body }) => {
				const ids = (body as { track_ids: string[] }).track_ids;
				const stars: Record<string, number> = { [track.id]: trackStars, [other.id]: otherStars };
				return {
					albums: {},
					artists: {},
					tracks: Object.fromEntries(ids.filter((id) => stars[id] > 0).map((id) => [id, stars[id]]))
				};
			},
			'PUT /api/v3/ratings/{kind}/{item_id}': ({ body }) => {
				const { rating } = body as { rating: number };
				trackStars = otherStars = rating;
				return {
					kind: 'track',
					item_id: track.id,
					rating,
					recording_copy_ids: [track.id, other.id]
				};
			}
		});
		await renderWithQuery(LocalAlbumPage, { albumId: album.id });

		await expect.element(page.getByText('Unmatched Song')).toBeVisible();
		expect(api.calls('GET /api/v3/library/tracks/{id}/copies')).toHaveLength(0);
		await (await page.getByLabelText('More actions').all())[0].click();
		await page.getByRole('menuitem', { name: 'Find other copies' }).click();

		const dialog = page.getByRole('dialog', { name: 'Other copies' });
		await expect.element(dialog.getByText('1 other copy')).toBeVisible();
		await expect
			.element(dialog.getByRole('link', { name: 'Other Album' }))
			.toHaveAttribute('href', withBasePath('/album/rg-2?copy=other-album'));
		await expect.element(dialog.getByText('MP3 · 320 kbps')).toBeVisible();
		await expect.element(dialog.getByText('FLAC · 24-bit / 48 kHz')).toBeVisible();
		await expect
			.element(dialog.getByRole('img', { name: 'Unmatched Song: 4 of 5 stars' }))
			.toBeVisible();
		await expect
			.element(dialog.getByRole('img', { name: 'Other Album: 2 of 5 stars' }))
			.toBeVisible();

		// A rating changed elsewhere shows here once the cache reads it again.
		otherStars = 5;
		await applyEffects(ratingsChanged('user-1'));
		await expect
			.element(dialog.getByRole('img', { name: 'Other Album: 5 of 5 stars' }))
			.toBeVisible();

		// The footer starts from this copy's stars and rates every copy at once.
		await expect.element(dialog.getByText('Rate all 2')).toBeVisible();
		await expect
			.element(dialog.getByRole('group', { name: 'All 2 copies: 4 of 5 stars' }))
			.toBeVisible();
		await dialog.getByRole('button', { name: '5 stars' }).click();
		await dialog.getByRole('button', { name: 'Apply to 2 copies' }).click();
		await expect
			.element(dialog.getByRole('img', { name: 'Unmatched Song: 5 of 5 stars' }))
			.toBeVisible();
		await expect
			.element(dialog.getByRole('img', { name: 'Other Album: 5 of 5 stars' }))
			.toBeVisible();
		expect(api.calls('PUT /api/v3/ratings/{kind}/{item_id}').map((call) => call.body)).toEqual([
			{ rating: 5, include_recording_copies: true }
		]);
		expect(toastSpy).toHaveBeenCalledWith({ message: 'Rated 2 copies 5 stars.', type: 'success' });
		// Every copy holds the pick already.
		await expect.element(dialog.getByRole('button', { name: 'Apply to 2 copies' })).toBeDisabled();
		expect(dialog.getByRole('status').elements()).toHaveLength(0);

		// The given star again clears every copy.
		await dialog.getByRole('button', { name: '5 stars' }).click();
		await dialog.getByRole('button', { name: 'Clear rating on 2 copies' }).click();
		await expect.element(dialog.getByRole('img', { name: 'Other Album: not rated' })).toBeVisible();
		await expect
			.element(dialog.getByRole('button', { name: 'Clear rating on 2 copies' }))
			.toBeDisabled();
		expect(toastSpy).toHaveBeenCalledWith({
			message: 'Cleared rating on 2 copies.',
			type: 'success'
		});
		toastSpy.mockRestore();

		// With sharing turned on, the footer says so and links to the switch.
		api.use({ 'GET /api/v3/library/tracks/{id}/copies': { ...copies, sharing: true } });
		await applyEffects(ratingSharingChanged('user-1'));
		await dialog.getByRole('button', { name: 'Close' }).first().click();
		await (await page.getByLabelText('More actions').all())[0].click();
		await page.getByRole('menuitem', { name: 'Find other copies' }).click();
		await expect
			.element(dialog.getByText('Ratings share across copies automatically -'))
			.toBeVisible();
		await expect
			.element(dialog.getByRole('link', { name: 'Profile' }))
			.toHaveAttribute('href', profileHref('shared-ratings'));
		expect(dialog.getByText('Rate all').elements()).toHaveLength(0);
	});

	it('an admin opens the tag editor for the clicked track', async () => {
		const tagEditorRoute = 'GET /api/v3/library/management/tracks/{track_id}/tag-editor' as const;
		signInAs('admin');
		const api = fakeLibrary({ downloadAllowed: true });
		api.use({
			'GET /api/v3/library/albums/{album_id}/removals': { items: [] },
			'GET /api/v3/library/retag-pairs': { items: [], next_cursor: null, total: 0 },
			[tagEditorRoute]: {
				local_track_id: track.id,
				local_album_id: album.id,
				root_id: 'root-1',
				profile_id: 'profile-1',
				profile_name: 'Picard-style Organizer',
				settings_revision: 'settings-1',
				policy_revision: 'policy-1',
				track_revision: 1,
				album_revision: 1,
				accepted_identity: false,
				local_tags: true,
				identity_reason: 'IDENTITY_NOT_ACCEPTED',
				fields: [
					{
						field_name: 'title',
						scope: 'track',
						cardinality: 'string',
						current_value: track.title,
						override_id: null,
						override_mode: null,
						override_row_revision: null
					}
				]
			}
		});
		await renderWithQuery(LocalAlbumPage, { albumId: album.id });

		await expect.element(page.getByText('Unmatched Song', { exact: true })).toBeVisible();
		await (await page.getByLabelText('More actions').all())[0].click();
		await page.getByRole('menuitem', { name: 'Edit tags' }).click();
		await expect
			.element(page.getByRole('heading', { name: 'Edit tags for Unmatched Song' }))
			.toBeVisible();
		await vi.waitFor(() =>
			expect(api.calls(tagEditorRoute).map((call) => call.params.track_id)).toEqual([track.id])
		);
	});

	it('expands file details via 3-dot menu and chevron on local-only albums, showing relative_path when present', async () => {
		const path = 'Local Artist/Local Only Album/01 Unmatched Song.flac';
		const api = fakeLibrary({ downloadAllowed: true });
		api.use({
			'GET /api/v3/library/albums/{id}/tracks': {
				items: [{ ...track, relative_path: path }],
				total: 1,
				offset: 0,
				limit: 100,
				verified_track_ids: []
			}
		});
		await renderWithQuery(LocalAlbumPage, { albumId: album.id });

		await expect.element(page.getByText('Unmatched Song', { exact: true })).toBeVisible();
		await expect.element(page.getByText(path)).not.toBeInTheDocument();

		await (await page.getByLabelText('More actions').all())[0].click();
		await page.getByRole('menuitem', { name: 'File details' }).click();
		await expect.element(page.getByText(path)).toBeVisible();
		await expect.element(page.getByText(track.id)).toBeVisible();

		await (await page.getByLabelText('More actions').all())[0].click();
		await page.getByRole('menuitem', { name: 'Hide file details' }).click();
		await expect.element(page.getByText(path)).not.toBeInTheDocument();

		await page.getByRole('button', { name: 'Show file details' }).click();
		await expect.element(page.getByText(path)).toBeVisible();
	});
});

describe('a local album with no files left', () => {
	it('shows no files and reads no edition', async () => {
		const editionRoute = 'GET /api/v3/library/albums/{album_id}/edition' as const;
		const planRoute = 'GET /api/v3/library/albums/{album_id}/edition/plan' as const;
		signInAs('trusted');
		const api = fakeLibrary({ downloadAllowed: true });
		api.use({
			'GET /api/v3/library/albums/{id}': { ...album, track_count: 0 },
			'GET /api/v3/library/albums/{id}/tracks': {
				items: [],
				total: 0,
				offset: 0,
				limit: 100,
				verified_track_ids: []
			},
			'GET /api/v3/library/albums/{album_id}/removals': { items: [] },
			[editionRoute]: {
				album_id: album.id,
				candidates: [],
				edition_kind: 'release',
				files_by_itself: true,
				keeps_own_tags: false,
				identifying: false,
				identity_revision: 0,
				placing: null,
				reason: { code: 'CHOSEN', message: '', action: '' },
				release_mbid: 'release-1',
				release_group_mbid: 'group-1',
				state: 'chosen',
				undo_available: false,
				writing: false,
				disputed_tracks: [],
				looks_wrong: false,
				looks_wrong_count: 0
			},
			[planRoute]: {
				album_id: album.id,
				artist_name: album.artist_name,
				title: album.title,
				release_group_mbid: 'group-1',
				release_mbid: 'release-1',
				identity_revision: 0,
				is_current: true,
				same_album: true,
				edition: {
					title: album.title,
					disc_count: 1,
					track_count: 0,
					video_discs: [],
					formats: ['CD']
				},
				kept_count: 0,
				missing_count: 0,
				other_version_count: 0,
				unowned_count: 0,
				duplicate_count: 0,
				extra_count: 0,
				files: [],
				tracks: []
			}
		});
		const view = await renderWithQuery(LocalAlbumPage, { albumId: album.id });

		await expect.element(page.getByText('No files')).toBeVisible();
		await vi.waitFor(() => expect(view.client.isFetching()).toBe(0));
		await expect.element(page.getByRole('button', { name: /^Edition:/ })).not.toBeInTheDocument();
		expect(api.calls(editionRoute)).toHaveLength(0);
		expect(api.calls(planRoute)).toHaveLength(0);
	});
});

describe('removing a local-only album', () => {
	const statusRoute = 'GET /api/v3/library/albums/{id}/status' as const;
	const removeRoute = 'DELETE /api/v3/library/albums/{id}' as const;

	it('an admin removes a local-only album from its menu', async () => {
		signInAs('admin');
		vi.mocked(goto).mockClear();
		const api = fakeLibrary({ downloadAllowed: true });
		api.use({
			[statusRoute]: {
				in_library: true,
				place: 'yours',
				album_id: album.id,
				track_count: 1,
				tracks: []
			},
			'GET /api/v3/library/albums': { items: [], total: 0, next: null },
			'GET /api/v3/library/albums/{album_id}/removals': { items: [] },
			'GET /api/v3/library/retag-pairs': { items: [], next_cursor: null, total: 0 },
			'GET /api/v3/settings/library-management': apiError(500, 'INTERNAL', 'No settings'),
			[removeRoute]: { id: album.id, removed_track_ids: [] }
		});
		await renderWithQuery(LocalAlbumPage, { albumId: album.id });
		await expect.element(page.getByText('Unmatched Song', { exact: true })).toBeVisible();

		await page.getByLabelText('More album actions').click();
		await page.getByRole('menuitem', { name: 'Remove from server...' }).click();

		await expect.element(page.getByRole('heading', { name: 'Remove Album' })).toBeVisible();
		await expect.element(page.getByText(/go to the recycle bin/)).toBeVisible();
		await vi.waitFor(() => expect(api.calls(statusRoute)).toHaveLength(1));

		await page.getByRole('button', { name: 'Remove', exact: true }).click();

		await vi.waitFor(() => expect(api.calls(removeRoute)).toHaveLength(1));
		const [call] = api.calls(removeRoute);
		expect(call.params.id).toBe(album.id);
		expect(call.query.get('expected_revision')).toBe('3');
		expect(call.query.get('expected_listing_revision')).toBe('1');
		expect(call.query.get('delete_files')).toBe('true');
		await vi.waitFor(() => expect(vi.mocked(goto)).toHaveBeenCalled());
		expect(vi.mocked(goto).mock.calls.at(-1)?.[0]).toMatch(/\/library$/);
	});

	it('a trusted user sees no remove entry', async () => {
		signInAs('trusted');
		const api = fakeLibrary({ downloadAllowed: true });
		api.use({
			'GET /api/v3/library/albums/{album_id}/removals': { items: [] }
		});
		await renderWithQuery(LocalAlbumPage, { albumId: album.id });
		await expect.element(page.getByText('Unmatched Song', { exact: true })).toBeVisible();

		await page.getByLabelText('More album actions').click();

		await expect
			.element(page.getByRole('menuitem', { name: 'Contribute to MusicBrainz' }))
			.toBeVisible();
		expect(page.getByRole('menuitem', { name: 'Remove album...' }).elements()).toHaveLength(0);
	});
});

describe('local album page with a pending review', () => {
	const pending = { ...album, pending_review_id: 'review-1' };
	const guess: RouteData<'GET /api/v3/library/albums/{album_id}/edition'> = {
		album_id: album.id,
		candidates: [],
		edition_kind: 'release',
		files_by_itself: false,
		keeps_own_tags: false,
		identifying: false,
		identity_revision: 2,
		placing: null,
		reason: {
			code: 'WEAK_MATCH',
			message: 'Closest we found, but some tracks differ.',
			action: ''
		},
		release_mbid: 'release-1',
		release_group_mbid: 'group-1',
		state: 'unconfirmed',
		undo_available: false,
		writing: false,
		disputed_tracks: [],
		looks_wrong: false,
		looks_wrong_count: 0
	};
	it('shows a user why it is a guess and "Looks wrong", and an admin the review link', async () => {
		for (const role of ['user', 'admin'] as const) {
			signInAs(role);
			fakeLibrary({ downloadAllowed: true }).use({
				'GET /api/v3/library/albums/{id}': pending,
				'GET /api/v3/library/albums': { items: [], total: 0, next: null },
				'GET /api/v3/library/albums/{album_id}/removals': { items: [] },
				'GET /api/v3/library/retag-pairs': { items: [], next_cursor: null, total: 0 },
				'GET /api/v3/library/albums/{album_id}/edition': guess,
				'GET /api/v3/library/albums/{album_id}/edition/plan': apiError(404, 'NOT_FOUND', 'No plan')
			});
			const view = await renderWithQuery(LocalAlbumPage, { albumId: album.id });
			const review = page.getByRole('link', { name: 'Needs you: open its review' });
			const looksWrong = page.getByRole('button', { name: 'Looks wrong' });
			if (role === 'user') {
				await expect
					.element(page.getByText('Closest we found, but some tracks differ.'))
					.toBeVisible();
				await expect.element(looksWrong).toBeVisible();
				await expect.element(review).not.toBeInTheDocument();
			} else {
				await expect
					.element(review)
					.toHaveAttribute('href', expect.stringContaining('/library/review?review=review-1'));
				await expect.element(looksWrong).not.toBeInTheDocument();
			}
			view.unmount();
		}
	});
});

describe('forgetting an empty local-only album', () => {
	const forgetRoute = 'POST /api/v3/library/albums/{id}/forget' as const;

	it('shows Forget album hero button and menu item for admin when can_forget is true, and navigates to library on confirm', async () => {
		signInAs('admin');
		vi.mocked(goto).mockClear();
		const api = fakeLibrary({ downloadAllowed: true });
		api.use({
			'GET /api/v3/library/albums/{id}': { ...album, track_count: 0, can_forget: true },
			'GET /api/v3/library/albums/{id}/tracks': {
				items: [],
				total: 0,
				offset: 0,
				limit: 100,
				verified_track_ids: []
			},
			'GET /api/v3/library/albums': { items: [], total: 0, next: null },
			'GET /api/v3/library/albums/{album_id}/removals': { items: [] },
			'GET /api/v3/library/retag-pairs': { items: [], next_cursor: null, total: 0 },
			[forgetRoute]: { id: album.id, forgotten_track_ids: ['local-track-1'] }
		});

		await renderWithQuery(LocalAlbumPage, { albumId: album.id });
		const heroButton = page.getByRole('button', { name: 'Forget album', exact: true });
		await expect.element(heroButton).toBeVisible();

		await page.getByLabelText('More album actions').click();
		await expect.element(page.getByRole('menuitem', { name: 'Forget album...' })).toBeVisible();
		await page.getByRole('menuitem', { name: 'Forget album...' }).click();

		await expect.element(page.getByRole('dialog')).toBeVisible();
		await page.getByRole('dialog').getByRole('button', { name: 'Forget album' }).click();

		await vi.waitFor(() => expect(api.calls(forgetRoute)).toHaveLength(1));
		expect(api.calls(forgetRoute)[0].body).toEqual({
			expected_revision: 3,
			expected_listing_revision: 1
		});
		await vi.waitFor(() => expect(vi.mocked(goto)).toHaveBeenCalled());
		expect(vi.mocked(goto).mock.calls.at(-1)?.[0]).toMatch(/\/library$/);
	});

	it('hides Forget album for plain users and when can_forget is false', async () => {
		signInAs('user');
		const api = fakeLibrary({ downloadAllowed: true });
		api.use({
			'GET /api/v3/library/albums/{id}': { ...album, track_count: 0, can_forget: true },
			'GET /api/v3/library/albums/{id}/tracks': {
				items: [],
				total: 0,
				offset: 0,
				limit: 100,
				verified_track_ids: []
			}
		});
		const userView = await renderWithQuery(LocalAlbumPage, { albumId: album.id });
		await expect.element(page.getByText('No files')).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Forget album', exact: true }))
			.not.toBeInTheDocument();
		await expect.element(page.getByLabelText('More album actions')).not.toBeInTheDocument();
		userView.unmount();

		signInAs('admin');
		api.use({
			'GET /api/v3/library/albums/{id}': { ...album, track_count: 0, can_forget: false },
			'GET /api/v3/library/albums/{id}/tracks': {
				items: [],
				total: 0,
				offset: 0,
				limit: 100,
				verified_track_ids: []
			},
			'GET /api/v3/library/albums': { items: [], total: 0, next: null },
			'GET /api/v3/library/albums/{album_id}/removals': { items: [] },
			'GET /api/v3/library/retag-pairs': { items: [], next_cursor: null, total: 0 }
		});
		await renderWithQuery(LocalAlbumPage, { albumId: album.id });
		await expect.element(page.getByText('No files')).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Forget album', exact: true }))
			.not.toBeInTheDocument();
		await page.getByLabelText('More album actions').click();
		await expect.element(page.getByRole('menuitem', { name: 'Split album...' })).toBeVisible();
		await expect
			.element(page.getByRole('menuitem', { name: 'Forget album...' }))
			.not.toBeInTheDocument();
	});
});

describe('organizing a single album from the local album menu', () => {
	it('shows Organize this album for admins on live albums and hides it for non-admins or keeps_own_tags', async () => {
		signInAs('admin');
		const api = fakeLibrary({ downloadAllowed: true });
		api.use({
			'GET /api/v3/library/albums': { items: [], total: 0, next: null },
			'GET /api/v3/library/albums/{album_id}/removals': { items: [] },
			'GET /api/v3/library/retag-pairs': { items: [], next_cursor: null, total: 0 }
		});
		const adminView = await renderWithQuery(LocalAlbumPage, { albumId: album.id });
		await expect.element(page.getByText('Unmatched Song', { exact: true })).toBeVisible();
		await page.getByLabelText('More album actions').click();
		await expect
			.element(page.getByRole('menuitem', { name: 'Organize this album...' }))
			.toBeVisible();
		await expect.element(page.getByRole('menuitem', { name: 'Edit genres...' })).toBeVisible();
		adminView.unmount();

		api.use({
			'GET /api/v3/library/albums/{album_id}/edition': {
				album_id: album.id,
				candidates: [],
				edition_kind: 'none',
				files_by_itself: false,
				keeps_own_tags: true,
				identifying: false,
				identity_revision: 0,
				placing: null,
				reason: { code: 'FOLDER_KEEPS_TAGS', message: 'Folder keeps its own tags.', action: '' },
				release_mbid: null,
				release_group_mbid: null,
				state: 'unidentified',
				undo_available: false,
				writing: false,
				disputed_tracks: [],
				looks_wrong: false,
				looks_wrong_count: 0
			}
		});
		const keptView = await renderWithQuery(LocalAlbumPage, { albumId: album.id });
		await expect
			.element(page.getByText('Folder keeps its own tags', { exact: true }))
			.toBeVisible();
		await page.getByLabelText('More album actions').click();
		await expect
			.element(page.getByRole('menuitem', { name: 'Organize this album...' }))
			.not.toBeInTheDocument();
		await expect
			.element(page.getByRole('menuitem', { name: 'Edit genres...' }))
			.not.toBeInTheDocument();
		keptView.unmount();

		signInAs('trusted');
		api.use({
			'GET /api/v3/library/albums/{album_id}/edition': {
				album_id: album.id,
				candidates: [],
				edition_kind: 'none',
				files_by_itself: false,
				keeps_own_tags: false,
				identifying: false,
				identity_revision: 0,
				placing: null,
				reason: { code: 'UNIDENTIFIED', message: 'Not matched yet.', action: '' },
				release_mbid: null,
				release_group_mbid: null,
				state: 'unidentified',
				undo_available: false,
				writing: false,
				disputed_tracks: [],
				looks_wrong: false,
				looks_wrong_count: 0
			}
		});
		await renderWithQuery(LocalAlbumPage, { albumId: album.id });
		await expect.element(page.getByText('Unmatched Song', { exact: true })).toBeVisible();
		await page.getByLabelText('More album actions').click();
		await expect
			.element(page.getByRole('menuitem', { name: 'Organize this album...' }))
			.not.toBeInTheDocument();
		await expect
			.element(page.getByRole('menuitem', { name: 'Edit genres...' }))
			.not.toBeInTheDocument();
	});
});

describe('refreshing album cover from the local album menu', () => {
	const RG_MBID = 'b1392450-e666-3926-a536-22c65f834433';
	it('shows Refresh cover for admins on linked albums, invalidates art_missing, and busts cover URL', async () => {
		signInAs('admin');
		const toastSpy = vi.spyOn(toastStore, 'show');
		let refreshed = false;
		const linkedAlbum: RouteData<'GET /api/v3/library/albums/{id}'> = {
			...album,
			identity_state: 'matched',
			release_group_mbid: RG_MBID,
			release_mbid: '11111111-1111-4111-8111-111111111111',
			cover_available: false,
			art_missing: true
		};

		const api = fakeLibrary({ downloadAllowed: true });
		api.use({
			'GET /api/v3/library/albums/{id}': () => ({
				...linkedAlbum,
				art_missing: !refreshed
			}),
			'GET /api/v3/library/albums': { items: [], total: 0, next: null },
			'GET /api/v3/library/albums/{album_id}/removals': { items: [] },
			'GET /api/v3/library/retag-pairs': { items: [], next_cursor: null, total: 0 },
			'POST /api/v3/covers/refresh': () => {
				refreshed = true;
				return {
					outcome: 'found',
					cover_hash: 'cafe0123',
					has_local_art: false,
					prefer_local_cover_art: true
				};
			}
		});

		const { container } = await renderWithQuery(LocalAlbumPage, { albumId: album.id });
		await expect.element(page.getByText('Unmatched Song', { exact: true })).toBeVisible();
		// art_missing = true renders no <img> initially.
		expect(container.querySelector('img')).toBeNull();

		await page.getByLabelText('More album actions').click();
		const refreshItem = page.getByRole('menuitem', { name: 'Refresh cover' });
		await expect.element(refreshItem).toBeVisible();
		await refreshItem.click();

		await vi.waitFor(() => expect(api.calls('POST /api/v3/covers/refresh')).toHaveLength(1));
		expect(api.calls('POST /api/v3/covers/refresh')[0].body).toEqual({
			local_album_id: album.id,
			release_mbid: null,
			release_group_mbid: null
		});
		// Named effect `albumCoverRefreshed` invalidates album detail so art_missing flips to false.
		await vi.waitFor(() =>
			expect(api.calls('GET /api/v3/library/albums/{id}').length).toBeGreaterThanOrEqual(2)
		);
		await vi.waitFor(() => {
			const img = container.querySelector('img');
			expect(img).not.toBeNull();
			expect(img?.getAttribute('data-src') ?? img?.getAttribute('src') ?? '').toContain(
				`/api/v3/covers/album/${album.id}?size=500&_r=cafe0123`
			);
		});
		await vi.waitFor(() =>
			expect(toastSpy).toHaveBeenCalledWith({
				message: 'Cover refreshed from Cover Art Archive.',
				type: 'success'
			})
		);
		toastSpy.mockRestore();
	});

	it('hides Refresh cover on unlinked local-only albums and for non-admins', async () => {
		signInAs('admin');
		const api = fakeLibrary({ downloadAllowed: true });
		api.use({
			'GET /api/v3/library/albums': { items: [], total: 0, next: null },
			'GET /api/v3/library/albums/{album_id}/removals': { items: [] },
			'GET /api/v3/library/retag-pairs': { items: [], next_cursor: null, total: 0 }
		});
		const unlinkedView = await renderWithQuery(LocalAlbumPage, { albumId: album.id });
		await expect.element(page.getByText('Unmatched Song', { exact: true })).toBeVisible();
		await page.getByLabelText('More album actions').click();
		await expect
			.element(page.getByRole('menuitem', { name: 'Refresh cover' }))
			.not.toBeInTheDocument();
		unlinkedView.unmount();

		signInAs('trusted');
		api.use({
			'GET /api/v3/library/albums/{id}': {
				...album,
				identity_state: 'matched',
				release_group_mbid: RG_MBID
			}
		});
		await renderWithQuery(LocalAlbumPage, { albumId: album.id });
		await expect.element(page.getByText('Unmatched Song', { exact: true })).toBeVisible();
		await page.getByLabelText('More album actions').click();
		await expect
			.element(page.getByRole('menuitem', { name: 'Remove from my library' }))
			.toBeVisible();
		expect(page.getByRole('menuitem', { name: 'Refresh cover' }).elements()).toHaveLength(0);
	});
});

describe('automatic-edition undo receipt strip', () => {
	const undoRoute = 'POST /api/v3/library/albums/{album_id}/undo-automatic-edition' as const;
	const autoEdition: RouteData<'GET /api/v3/library/albums/{album_id}/edition'> = {
		album_id: album.id,
		candidates: [],
		edition_kind: 'release',
		files_by_itself: true,
		keeps_own_tags: false,
		identifying: false,
		identity_revision: 7,
		placing: null,
		reason: { code: 'SUPPORTED', message: 'Matched automatically.', action: '' },
		release_mbid: 'release-1',
		release_group_mbid: 'group-1',
		state: 'confirmed',
		undo_available: false,
		automatic_undo: {
			expected_album_revision: 4,
			expected_identity_revision: 7
		},
		writing: false,
		disputed_tracks: [],
		looks_wrong: false,
		looks_wrong_count: 0
	};

	it('shows the torn-paper ReceiptStrip for admins, calls undo-automatic-edition, and hides for non-admins', async () => {
		signInAs('user');
		const userApi = fakeLibrary({ downloadAllowed: true });
		userApi.use({
			'GET /api/v3/library/albums/{album_id}/edition': autoEdition,
			'GET /api/v3/library/albums/{album_id}/edition/plan': apiError(404, 'NOT_FOUND', 'No plan')
		});
		const userView = await renderWithQuery(LocalAlbumPage, { albumId: album.id });
		await expect.element(page.getByText('Unmatched Song', { exact: true })).toBeVisible();
		expect(page.getByText('MATCHED AUTOMATICALLY').elements()).toHaveLength(0);
		userView.unmount();

		signInAs('admin');
		const toastSpy = vi.spyOn(toastStore, 'notify');
		let undone = false;
		const adminApi = fakeLibrary({ downloadAllowed: true });
		adminApi.use({
			'GET /api/v3/library/albums': { items: [], total: 0, next: null },
			'GET /api/v3/library/albums/{album_id}/removals': { items: [] },
			'GET /api/v3/library/retag-pairs': { items: [], next_cursor: null, total: 0 },
			'GET /api/v3/library/albums/{album_id}/edition': () =>
				undone ? { ...autoEdition, automatic_undo: undefined } : autoEdition,
			'GET /api/v3/library/albums/{album_id}/edition/plan': apiError(404, 'NOT_FOUND', 'No plan'),
			[undoRoute]: () => {
				undone = true;
				return {
					local_album_id: album.id,
					outcome: 'cleared_to_review',
					review_id: 'review-after-undo'
				};
			}
		});
		queryClient.clear();
		await renderWithQuery(LocalAlbumPage, { albumId: album.id }, { client: queryClient });

		await expect.element(page.getByText('MATCHED AUTOMATICALLY')).toBeVisible();
		await page.getByRole('button', { name: 'Undo match' }).click();

		await vi.waitFor(() => expect(adminApi.calls(undoRoute)).toHaveLength(1));
		expect(adminApi.calls(undoRoute)[0].params.album_id).toBe(album.id);
		expect(adminApi.calls(undoRoute)[0].body).toEqual({
			expected_album_revision: 4,
			expected_identity_revision: 7
		});
		await vi.waitFor(() =>
			expect(toastSpy).toHaveBeenCalledWith('Automatic match undone', 'success')
		);
		await expect.element(page.getByText('MATCHED AUTOMATICALLY')).not.toBeInTheDocument();
		toastSpy.mockRestore();
	});

	it('dismisses the receipt strip for that revision pair on Keep, refreshes edition status on 409, and surfaces stale-revision errors', async () => {
		signInAs('admin');
		const errorSpy = vi.spyOn(toastStore, 'fromError');
		const api = fakeLibrary({ downloadAllowed: true });
		api.use({
			'GET /api/v3/library/albums': { items: [], total: 0, next: null },
			'GET /api/v3/library/albums/{album_id}/removals': { items: [] },
			'GET /api/v3/library/retag-pairs': { items: [], next_cursor: null, total: 0 },
			'GET /api/v3/library/albums/{album_id}/edition': autoEdition,
			'GET /api/v3/library/albums/{album_id}/edition/plan': apiError(404, 'NOT_FOUND', 'No plan'),
			[undoRoute]: () => apiError(409, 'STALE_REVISION', 'Album changed since it was read.')
		});
		queryClient.clear();
		const view = await renderWithQuery(
			LocalAlbumPage,
			{ albumId: album.id },
			{ client: queryClient }
		);

		await expect.element(page.getByText('MATCHED AUTOMATICALLY')).toBeVisible();
		const editionReadsBefore = api.calls('GET /api/v3/library/albums/{album_id}/edition').length;
		await page.getByRole('button', { name: 'Undo match' }).click();
		await vi.waitFor(() => expect(errorSpy).toHaveBeenCalled());
		await vi.waitFor(() =>
			expect(api.calls('GET /api/v3/library/albums/{album_id}/edition').length).toBeGreaterThan(
				editionReadsBefore
			)
		);
		errorSpy.mockRestore();

		await page.getByRole('button', { name: 'Keep', exact: true }).click();
		await expect.element(page.getByText('MATCHED AUTOMATICALLY')).not.toBeInTheDocument();
		view.unmount();

		// Remounting with the same revisions keeps the plate dismissed.
		await renderWithQuery(LocalAlbumPage, { albumId: album.id });
		await expect.element(page.getByText('Unmatched Song', { exact: true })).toBeVisible();
		expect(page.getByText('MATCHED AUTOMATICALLY').elements()).toHaveLength(0);
	});
});

describe('curator cover picker entry on local album page', () => {
	it('shows Choose cover for curators, hides it for plain users, and passes cover_version to the hero image', async () => {
		const api = fakeLibrary({ downloadAllowed: true });
		api.use({
			'GET /api/v3/library/albums/{id}': {
				...album,
				cover_available: true,
				cover_version: 7
			},
			'GET /api/v3/library/albums/{id}/cover-candidates': {
				album_id: album.id,
				active: {
					source: 'manual',
					is_manual: true,
					cover_version: 7,
					content_hash: 'manual-hash-7',
					width: 1000,
					height: 1000,
					format: 'PNG',
					byte_size: 204_800,
					locator_label: null
				},
				embedded: [],
				folder: [],
				archive_status: 'unlinked',
				archive: []
			}
		});

		// Plain user does not see "Choose cover..." in the album menu.
		signInAs('user');
		const userView = await renderWithQuery(LocalAlbumPage, { albumId: album.id });
		await expect.element(page.getByText('Unmatched Song', { exact: true })).toBeVisible();
		const heroImg = page.getByAltText(`Album cover for ${album.title} by ${album.artist_name}`);
		await expect.element(heroImg).toHaveAttribute('src', expect.stringContaining('v=7'));
		await page.getByLabelText('More album actions').click();
		await expect
			.element(page.getByRole('menuitem', { name: 'Remove from my library' }))
			.toBeVisible();
		expect(page.getByRole('menuitem', { name: 'Choose cover...' }).elements()).toHaveLength(0);
		userView.unmount();

		// Trusted curator sees "Choose cover..." and clicking it lazily opens the modal.
		signInAs('trusted');
		api.use({
			'GET /api/v3/library/albums/{album_id}/removals': { items: [] }
		});
		await renderWithQuery(LocalAlbumPage, { albumId: album.id });
		await expect.element(page.getByText('Unmatched Song', { exact: true })).toBeVisible();
		await page.getByLabelText('More album actions').click();
		const chooseCoverItem = page.getByRole('menuitem', { name: 'Choose cover...' });
		await expect.element(chooseCoverItem).toBeVisible();
		await chooseCoverItem.click();
		await expect.element(page.getByRole('heading', { name: 'Choose cover' })).toBeVisible();
		await expect.element(page.getByText('Protected from library scans.')).toBeVisible();
	});
});

describe('mono technical receipt strip', () => {
	it('renders probed format, depth/rate, and measured album LUFS, and omits LUFS when unmeasured', async () => {
		const api = fakeLibrary({ downloadAllowed: false });
		api.use({
			'GET /api/v3/library/tracks/{id}/loudness': { album_gain_db: -9.8 }
		});
		const measured = await renderWithQuery(LocalAlbumPage, { albumId: album.id });
		const strip = page.getByLabelText('Audio specifications');
		await expect.element(strip).toBeVisible();
		await expect.element(strip).toHaveTextContent('FLAC');
		await expect.element(strip).toHaveTextContent('24-bit / 48 kHz');
		await expect.element(strip).toHaveTextContent('-8.2 LUFS');
		measured.unmount();

		api.use({
			'GET /api/v3/library/tracks/{id}/loudness': {}
		});
		await renderWithQuery(LocalAlbumPage, { albumId: album.id });
		const unmeasuredStrip = page.getByLabelText('Audio specifications');
		await expect.element(unmeasuredStrip).toBeVisible();
		await expect.element(unmeasuredStrip).toHaveTextContent('FLAC');
		await expect.element(unmeasuredStrip).toHaveTextContent('24-bit / 48 kHz');
		expect(unmeasuredStrip.element().textContent).not.toContain('LUFS');
	});
});
