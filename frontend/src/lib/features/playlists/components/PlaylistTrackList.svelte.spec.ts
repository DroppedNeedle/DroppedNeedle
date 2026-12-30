import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';

const mockGoto = vi.fn();
vi.mock('$app/navigation', () => ({
	goto: (...args: unknown[]) => mockGoto(...args)
}));

import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { toPageDetail } from '$lib/features/playlists/queries/playlistV3Adapter';
import { HomeQueryKeyFactory } from '$lib/queries/featureKeys';

import PlaylistTrackList from './PlaylistTrackList.svelte';

type Detail = RouteData<'GET /api/v3/playlists/{playlist_id}'>;
type Track = Detail['tracks'][number];

const GROUP = 'a0000000-0000-4000-8000-000000000001';

function track(id: string, name: string, overrides: Partial<Track> = {}): Track {
	return {
		id,
		position: 0,
		track_name: name,
		artist_name: 'Willow Fen',
		album_name: 'Harbour Lights',
		album_id: GROUP,
		artist_id: null,
		track_source_id: null,
		cover_url: null,
		source_type: '',
		available_sources: null,
		format: null,
		track_number: null,
		disc_number: null,
		duration: null,
		created_at: 1767225600,
		plex_rating_key: null,
		library_file_id: null,
		recording_mbid: null,
		...overrides
	};
}

function playlist(
	tracks: Track[] = [
		track('e1', 'Paper Lanterns'),
		track('e2', 'Salt Road'),
		track('e3', 'Lost Song', { album_id: null }),
		track('e4', 'On Jellyfin', { source_type: 'jellyfin', available_sources: ['jellyfin'] })
	]
): ReturnType<typeof toPageDetail> {
	return toPageDetail({
		id: 'pl-1',
		name: 'Road Trip',
		track_count: 4,
		total_duration: null,
		cover_urls: [],
		custom_cover_url: null,
		source_ref: null,
		created_at: 1767225600,
		updated_at: 1767225600,
		is_public: false,
		is_owner: false,
		is_shared: true,
		can_edit: true,
		can_delete: false,
		owner_name: 'Ada',
		is_redacted: false,
		kind: 'own',
		tracks
	});
}

const STATE: RouteData<'GET /api/v3/playlists/{playlist_id}/request-state'> = {
	import: null,
	finding_albums: false,
	requestable_albums: 1,
	requestable_songs: 1,
	no_album_songs: 1,
	track_request_job: null,
	entries: [
		{ entry_id: 'e1', state: 'requestable' },
		{ entry_id: 'e2', state: 'awaiting_approval' },
		{ entry_id: 'e3', state: 'no_album_yet', spotify_album_id: 'sp0Album' }
	]
};

beforeEach(() => {
	mockGoto.mockReset();
	queryClient.clear();
	localStorage.clear();
	authStore.setUser(
		toAuthUser({
			id: 'editor-1',
			display_name: 'Editor',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'editor',
			username_display: 'Editor'
		})
	);
});

describe('missing songs on a playlist', () => {
	it('shows what each missing song waits for, asks for a requestable album and sends one with none to Harmony', async () => {
		const api = fakeApi({
			'GET /api/v3/playlists/{playlist_id}/request-state': STATE,
			'POST /api/v3/playlists/{playlist_id}/request-missing': {
				batch_id: null,
				requested: 1,
				in_library: 0,
				already_requested: 0,
				rejected_before: 0,
				over_cap: 0,
				over_quota: 0,
				needs_approval: true
			}
		});
		await renderWithQuery(PlaylistTrackList, {
			playlist: playlist(),
			ontrackchange: () => {},
			canRequest: true
		});

		await expect.element(page.getByText('Waiting for approval')).toBeVisible();
		await expect.element(page.getByText('No album found yet')).toBeVisible();
		await expect.element(page.getByText('Downloading')).not.toBeInTheDocument();

		await page.getByLabelText('More actions for Salt Road').click();
		await expect
			.element(page.getByRole('menuitem', { name: 'Request album' }))
			.not.toBeInTheDocument();
		await page.getByLabelText('More actions for Salt Road').click();

		await page.getByLabelText('More actions for Paper Lanterns').click();
		await expect
			.element(page.getByRole('menuitem', { name: 'Request just this song' }))
			.toBeVisible();
		await page.getByRole('menuitem', { name: 'Request album' }).click();

		await expect
			.poll(() => api.calls('POST /api/v3/playlists/{playlist_id}/request-missing').length)
			.toBe(1);
		const [call] = api.calls('POST /api/v3/playlists/{playlist_id}/request-missing');
		expect(call?.params).toEqual({ playlist_id: 'pl-1' });
		const body = call?.body as { idempotency_key: string; entry_id: string };
		expect(body.entry_id).toBe('e1');
		expect(body.idempotency_key).toMatch(/^[0-9a-f-]{36}$/);

		const open = vi.spyOn(window, 'open').mockReturnValue(null);
		try {
			await page.getByLabelText('More actions for Lost Song').click();
			await page.getByRole('menuitem', { name: 'Add to MusicBrainz' }).click();
			expect(open).toHaveBeenCalledWith(
				'https://harmony.pulsewidth.org.uk/release?url=https%3A%2F%2Fopen.spotify.com%2Falbum%2Fsp0Album',
				'_blank',
				'noopener,noreferrer'
			);
		} finally {
			open.mockRestore();
		}
	});

	it('shows a viewer no states and no request actions', async () => {
		const api = fakeApi({ 'GET /api/v3/playlists/{playlist_id}/request-state': STATE });
		await renderWithQuery(PlaylistTrackList, {
			playlist: playlist(),
			ontrackchange: () => {},
			readonly: true
		});

		await page.getByLabelText('More actions for Paper Lanterns').click();
		await expect.element(page.getByRole('menuitem', { name: 'Add to Queue' })).toBeVisible();
		await expect
			.element(page.getByRole('menuitem', { name: 'Request album' }))
			.not.toBeInTheDocument();
		await expect.element(page.getByText('Waiting for approval')).not.toBeInTheDocument();
		expect(api.calls('GET /api/v3/playlists/{playlist_id}/request-state')).toEqual([]);
	});

	it('says where Spotify lists a moved song and lets only the owner keep it there', async () => {
		const moved: RouteData<'GET /api/v3/playlists/{playlist_id}/request-state'> = {
			...STATE,
			entries: [{ entry_id: 'e1', state: 'queued', listed_on: 'Pop Classics' }]
		};
		const api = fakeApi({
			'GET /api/v3/playlists/{playlist_id}/request-state': moved,
			'POST /api/v3/playlists/{playlist_id}/tracks/{track_id}/spotify-album': {
				album_id: null,
				cancelled: true
			}
		});
		const shown = await renderWithQuery(PlaylistTrackList, {
			playlist: playlist(),
			ontrackchange: () => {},
			canRequest: true
		});

		await expect.element(page.getByText('Queued')).toBeVisible();
		await expect.element(page.getByText('Spotify lists it on Pop Classics').first()).toBeVisible();
		await page.getByLabelText('More actions for Paper Lanterns').click();
		await expect
			.element(page.getByRole('menuitem', { name: "Use Spotify's album" }))
			.not.toBeInTheDocument();
		await page.getByLabelText('More actions for Paper Lanterns').click();
		shown.unmount();

		await renderWithQuery(PlaylistTrackList, {
			playlist: playlist(),
			ontrackchange: () => {},
			canRequest: true,
			isOwner: true
		});
		await page.getByLabelText('More actions for Paper Lanterns').click();
		await page.getByRole('menuitem', { name: "Use Spotify's album" }).click();

		await expect
			.poll(
				() =>
					api.calls('POST /api/v3/playlists/{playlist_id}/tracks/{track_id}/spotify-album')[0]
						?.params
			)
			.toEqual({ playlist_id: 'pl-1', track_id: 'e1' });
	});

	it('offers Request K songs in the multi-select bar for ticked requestable and partial-album rows', async () => {
		const multiState: RouteData<'GET /api/v3/playlists/{playlist_id}/request-state'> = {
			...STATE,
			requestable_songs: 2,
			entries: [
				{ entry_id: 'e1', state: 'requestable' },
				{ entry_id: 'e2', state: 'album_in_library' },
				{ entry_id: 'e3', state: 'no_album_yet' }
			]
		};
		const api = fakeApi({
			'GET /api/v3/playlists/{playlist_id}/request-state': multiState,
			'POST /api/v3/playlists/{playlist_id}/request-tracks': {
				state: 'completed',
				batch_id: '5c2a1b7e-0000-4000-8000-000000000010',
				requested: 2,
				in_library: 0,
				already_requested: 0,
				rejected_before: 0,
				over_cap: 0,
				over_quota: 0,
				unresolved: 0,
				needs_approval: true
			}
		});
		await renderWithQuery(PlaylistTrackList, {
			playlist: playlist(),
			ontrackchange: () => {},
			canRequest: true
		});

		await expect.element(page.getByText('Album in library')).toBeVisible();
		await page.getByRole('checkbox', { name: 'Select Paper Lanterns' }).click();
		await page.getByRole('checkbox', { name: 'Select Salt Road' }).click();
		await page.getByRole('checkbox', { name: 'Select On Jellyfin' }).click();

		await expect.element(page.getByText('3 selected')).toBeVisible();
		await page.getByRole('button', { name: 'Request 2 songs' }).click();

		await expect
			.poll(() => api.calls('POST /api/v3/playlists/{playlist_id}/request-tracks').length)
			.toBe(1);
		const [call] = api.calls('POST /api/v3/playlists/{playlist_id}/request-tracks');
		expect(call?.params).toEqual({ playlist_id: 'pl-1' });
		const body = call?.body as { idempotency_key: string; entry_ids: string[] };
		expect(body.idempotency_key).toMatch(/^[0-9a-f-]{36}$/);
		expect(body.entry_ids).toEqual(['e1', 'e2']);
	});
});

describe("a playlist song's source", () => {
	it('shows Local, with nothing to switch to, on a song linked to the library', async () => {
		fakeApi({
			'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: {} },
			'GET /api/v3/library/tracks': { items: [], total: 0, next: null }
		});
		const linked = track('e5', 'Night Drive', {
			source_type: 'youtube',
			track_source_id: 'yt-1',
			available_sources: ['local', 'youtube'],
			library_file_id: 'lt-1'
		});
		await renderWithQuery(PlaylistTrackList, {
			playlist: playlist([linked]),
			ontrackchange: () => {}
		});

		await expect.element(page.getByText('Local', { exact: true })).toBeInTheDocument();
		await expect.element(page.getByText('YouTube', { exact: true })).not.toBeInTheDocument();
		await expect.element(page.getByRole('button', { name: 'Local' })).not.toBeInTheDocument();
	});
});

describe('songs outside your library', () => {
	it('adds an on-server song or its album by local id, and a waiting song does not play', async () => {
		const api = fakeApi({
			'POST /api/v3/me/library/albums': { albums: [{ id: 'album-7', place: 'yours' }] },
			'POST /api/v3/me/library/tracks': { tracks: [{ id: 'lt-7', place: 'yours' }] },
			'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: {} },
			'GET /api/v3/library/tracks': { items: [], total: 0, next: null }
		});
		const local = { source_type: 'local', library_file_id: 'lt-7', available_sources: ['local'] };
		await renderWithQuery(PlaylistTrackList, {
			playlist: playlist([
				track('e7', 'Harbour Bells', { ...local, place: 'on_server', local_album_id: 'album-7' }),
				track('e8', 'Rust Belt Lullaby', { ...local, place: 'waiting', local_album_id: 'album-8' })
			]),
			ontrackchange: () => {}
		});

		await expect.element(page.getByText('On the server').first()).toBeInTheDocument();
		await expect.element(page.getByText('Waiting for approval')).toBeVisible();
		await expect.element(page.getByRole('button', { name: "Can't play yet" })).toBeDisabled();

		await page.getByLabelText('More actions for Harbour Bells').click();
		await page.getByRole('menuitem', { name: 'Add album' }).click();
		await expect.poll(() => api.calls('POST /api/v3/me/library/albums').length).toBe(1);
		expect(api.calls('POST /api/v3/me/library/albums')[0]?.body).toEqual({
			album_ids: ['album-7']
		});

		await page.getByLabelText('More actions for Harbour Bells').click();
		await page.getByRole('menuitem', { name: 'Add song' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/me/library/tracks').map((call) => call.body))
			.toEqual([{ track_ids: ['lt-7'] }]);
	});
});

describe('modal-safe keyboard deletion', () => {
	it('ignores Backspace and Delete while a modal dialog or side drawer is open over selected tracks', async () => {
		const api = fakeApi({
			'POST /api/v3/playlists/{playlist_id}/tracks/remove': {
				message: 'Removed',
				removed: 1,
				status: 'ok'
			}
		});
		await renderWithQuery(PlaylistTrackList, {
			playlist: playlist(),
			ontrackchange: () => {}
		});

		await page.getByRole('checkbox', { name: 'Select Paper Lanterns' }).click();
		await expect.element(page.getByText('1 selected')).toBeVisible();

		// Simulate an open modal <dialog> and verify Backspace/Delete do not remove tracks.
		const modal = document.createElement('dialog');
		document.body.append(modal);
		modal.showModal();
		try {
			window.dispatchEvent(
				new KeyboardEvent('keydown', { key: 'Backspace', bubbles: true, cancelable: true })
			);
			window.dispatchEvent(
				new KeyboardEvent('keydown', { key: 'Delete', bubbles: true, cancelable: true })
			);
		} finally {
			modal.close();
			modal.remove();
		}

		// Simulate an open SideDrawer ([aria-modal="true"]).
		const drawer = document.createElement('div');
		drawer.setAttribute('role', 'dialog');
		drawer.setAttribute('aria-modal', 'true');
		document.body.append(drawer);
		try {
			window.dispatchEvent(
				new KeyboardEvent('keydown', { key: 'Backspace', bubbles: true, cancelable: true })
			);
		} finally {
			drawer.remove();
		}

		expect(api.calls('POST /api/v3/playlists/{playlist_id}/tracks/remove')).toHaveLength(0);
		await expect.element(page.getByText('Paper Lanterns')).toBeVisible();
		await expect.element(page.getByText('1 selected')).toBeVisible();
	});
});

describe('inline ratings, hearts, TrackPlayCell, and Sound Map jump on playlist rows', () => {
	it('batch-warms visible local ratings once, toggles heart/stars without playing, and jumps to Sound Map', async () => {
		const [beforeW, beforeH] = [window.innerWidth, window.innerHeight];
		await page.viewport(1280, 800);
		onTestFinished(() => page.viewport(beforeW, beforeH));
		queryClient.setQueryData(HomeQueryKeyFactory.integrationStatus('editor-1'), {
			sound_analysis: true
		});
		const api = fakeApi({
			'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: { 'lt-1': 3 } },
			'GET /api/v3/library/tracks': { items: [], total: 0, next: null },
			'PUT /api/v3/ratings/{kind}/{item_id}': ({ params, body }) => ({
				kind: 'track' as const,
				item_id: params.item_id,
				rating: (body as { rating: number }).rating,
				recording_copy_ids: []
			}),
			'PUT /api/v3/favorites/{kind}/{item_id}': ({ params, body }) => ({
				kind: params.kind,
				item_id: params.item_id,
				favorited: (body as { favorited: boolean }).favorited
			})
		});
		const onplaytrack = vi.fn();
		const localRows = [
			track('e1', 'Harbour Mist', {
				position: 0,
				source_type: 'local',
				available_sources: ['local'],
				library_file_id: 'lt-1',
				local_album_id: 'alb-local-1'
			}),
			track('e2', 'Low Tide', {
				position: 1,
				source_type: 'local',
				available_sources: ['local'],
				library_file_id: 'lt-2',
				local_album_id: 'alb-local-2'
			})
		];

		await renderWithQuery(
			PlaylistTrackList,
			{
				playlist: playlist(localRows),
				ontrackchange: () => {},
				onplaytrack
			},
			{ client: queryClient }
		);

		const stars = page.getByRole('group', { name: 'Harbour Mist: 3 of 5 stars' });
		await expect.element(stars).toBeVisible();
		// Single batch lookup for both local rows in the visible window.
		expect(api.calls('POST /api/v3/ratings/lookup')).toHaveLength(1);
		expect(
			(api.calls('POST /api/v3/ratings/lookup')[0]?.body as { track_ids: string[] }).track_ids
		).toEqual(['lt-1', 'lt-2']);

		// Inline rating and heart never trigger playback.
		await stars.getByRole('button', { name: '5 stars' }).click();
		await expect.poll(() => api.calls('PUT /api/v3/ratings/{kind}/{item_id}').length).toBe(1);
		const hearts = await page.getByRole('button', { name: 'Add to favourites' }).all();
		await hearts[0].click();
		await expect.poll(() => api.calls('PUT /api/v3/favorites/{kind}/{item_id}').length).toBe(1);
		expect(onplaytrack).not.toHaveBeenCalled();

		// TrackPlayCell button starts playback on the clicked row.
		await page.getByRole('button', { name: 'Play Harbour Mist' }).click();
		expect(onplaytrack).toHaveBeenCalledWith(0);

		// ContextMenu exposes "See on Sound Map" for local tracks with local_album_id.
		await page.getByLabelText('More actions for Harbour Mist').click();
		await page.getByRole('menuitem', { name: 'See on Sound Map' }).click();
		expect(mockGoto).toHaveBeenCalledWith(
			'/sound?tab=map&album=alb-local-1&track=lt-1',
			expect.anything()
		);
	});
});
