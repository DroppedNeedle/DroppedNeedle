import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { toPageDetail } from '$lib/features/playlists/queries/playlistV3Adapter';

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
		fakeApi({});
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
	it("adds an on-server song's album by its local id, and a waiting song does not play", async () => {
		const api = fakeApi({
			'POST /api/v3/me/library/albums': { albums: [{ id: 'album-7', place: 'yours' }] }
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
