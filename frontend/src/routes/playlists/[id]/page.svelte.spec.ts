import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { PlaylistQueryKeyFactory } from '$lib/features/playlists/queries/PlaylistQueryKeyFactory';
import type { PlaylistDetailV3 } from '$lib/features/playlists/queries/PlaylistV3Queries.svelte';
import { queryClient } from '$lib/queries/QueryClient';
import { toastStore } from '$lib/stores/toast';
import { fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';

const mockPlayQueue = vi.fn();
const mockAddToQueue = vi.fn();
const mockPlayNext = vi.fn();
vi.mock('$lib/features/player/state/player.svelte', () => ({
	playerStore: {
		playQueue: (...args: unknown[]) => mockPlayQueue(...args),
		addMultipleToQueue: (...args: unknown[]) => mockAddToQueue(...args),
		playMultipleNext: (...args: unknown[]) => mockPlayNext(...args),
		updateQueueItemByPlaylistTrackId: vi.fn()
	}
}));

const mockGoto = vi.fn();
vi.mock('$app/navigation', () => ({
	goto: (...args: unknown[]) => mockGoto(...args)
}));

import DetailPage from './+page.svelte';

function makeTrack(overrides: Record<string, unknown> = {}): PlaylistDetailV3['tracks'][number] {
	return {
		id: 'trk-1',
		position: 0,
		track_name: 'Test Track',
		artist_name: 'Test Artist',
		album_name: 'Test Album',
		album_id: 'alb-1',
		artist_id: 'art-1',
		track_source_id: 'vid-1',
		cover_url: '/cover.jpg',
		source_type: 'local',
		available_sources: ['local'],
		format: 'flac',
		track_number: 1,
		disc_number: null,
		duration: 240,
		created_at: 1767225600,
		plex_rating_key: null,
		library_file_id: null,
		...overrides
	};
}

function makePlaylist(overrides: Record<string, unknown> = {}): PlaylistDetailV3 {
	return {
		id: 'pl-1',
		name: 'My Playlist',
		track_count: 2,
		total_duration: 480,
		cover_urls: [],
		custom_cover_url: null,
		source_ref: null,
		created_at: 1767225600,
		updated_at: 1767312000,
		is_public: false,
		is_owner: true,
		is_shared: false,
		can_edit: true,
		can_delete: true,
		owner_name: null,
		is_redacted: false,
		kind: 'own',
		tracks: [
			makeTrack({ id: 'trk-1', position: 0, track_name: 'First Track', duration: 240 }),
			makeTrack({
				id: 'trk-2',
				position: 1,
				track_name: 'Second Track',
				artist_name: 'Other Artist',
				duration: 240
			})
		],
		...overrides
	};
}

function servePlaylist(detail: PlaylistDetailV3, overrides: FakeRoutes = {}) {
	return fakeApi({
		'GET /api/v3/playlists/{playlist_id}': detail,
		'POST /api/v3/playlists/{playlist_id}/resolve-sources': {
			sources: {}
		} as RouteData<'POST /api/v3/playlists/{playlist_id}/resolve-sources'>,
		'GET /api/v3/playlists/{playlist_id}/request-state': {
			finding_albums: false,
			entries: [],
			import: null,
			track_request_job: null
		} as unknown as RouteData<'GET /api/v3/playlists/{playlist_id}/request-state'>,
		'GET /api/v3/playlists/{playlist_id}/sync': {
			configured: false
		} as unknown as RouteData<'GET /api/v3/playlists/{playlist_id}/sync'>,
		'GET /api/v3/me/shares': {
			can_share: false,
			shares: []
		} as unknown as RouteData<'GET /api/v3/me/shares'>,
		'GET /api/v3/playlist-folders': { folders: [], placements: [] },
		'GET /api/v3/playlists': { playlists: [] },
		...overrides
	});
}

async function renderDetail(playlistId = 'pl-1') {
	return await renderWithQuery(
		DetailPage,
		{ data: { playlistId } } as unknown as Parameters<typeof DetailPage>[1],
		{ client: queryClient }
	);
}

describe('Playlist detail page', () => {
	beforeEach(() => {
		queryClient.clear();
		signInAs('user', { id: 'user-1' });
		mockPlayQueue.mockReset();
		mockAddToQueue.mockReset();
		mockPlayNext.mockReset();
		mockGoto.mockReset();
		try {
			localStorage.clear();
		} catch {
			// may throw in environments without localStorage
		}
	});

	afterEach(() => {
		vi.restoreAllMocks();
	});

	it('does not cache empty resolve results', async () => {
		const invalidateSpy = vi.spyOn(queryClient, 'invalidateQueries');
		const api = servePlaylist(makePlaylist());
		await renderDetail('pl-1');

		await expect
			.element(page.getByRole('heading', { name: 'My Playlist', level: 1 }))
			.toBeVisible();
		await vi.waitFor(() => {
			expect(api.calls('POST /api/v3/playlists/{playlist_id}/resolve-sources')).toHaveLength(1);
		});
		expect(api.calls('POST /api/v3/playlists/{playlist_id}/resolve-sources')[0]?.params).toEqual({
			playlist_id: 'pl-1'
		});

		// Empty resolve maps are never fresh, so the kept answer is invalidated and dropped.
		const sourcesKey = PlaylistQueryKeyFactory.sources('user-1', 'pl-1');
		await vi.waitFor(() => {
			expect(
				invalidateSpy.mock.calls.some(
					([filters]) => JSON.stringify(filters?.queryKey) === JSON.stringify(sourcesKey)
				)
			).toBe(true);
		});
		expect(queryClient.getQueryState(sourcesKey)?.isInvalidated).toBe(true);
	});

	it('plays the clicked row when an earlier row has no file to play', async () => {
		const toast = vi.spyOn(toastStore, 'show');
		servePlaylist(
			makePlaylist({
				track_count: 4,
				tracks: [
					makeTrack({
						id: 'trk-0',
						position: 0,
						track_name: 'Unplayable Track',
						track_source_id: null,
						available_sources: []
					}),
					makeTrack({ id: 'trk-1', position: 1, track_name: 'Second Track' }),
					makeTrack({ id: 'trk-2', position: 2, track_name: 'Third Track' }),
					makeTrack({ id: 'trk-3', position: 3, track_name: 'Fourth Track' })
				]
			})
		);
		await renderDetail('pl-1');

		await page.getByRole('button', { name: 'Play Third Track' }).click();
		expect(mockPlayQueue).toHaveBeenCalledTimes(1);
		const [items, startIndex] = mockPlayQueue.mock.calls[0];
		expect(items[startIndex]).toMatchObject({ trackName: 'Third Track' });

		await page.getByRole('button', { name: 'Play Unplayable Track' }).click();
		expect(mockPlayQueue).toHaveBeenCalledTimes(1);
		expect(toast).toHaveBeenCalledWith({ message: 'Track is not playable', type: 'error' });
	});

	it('fires resolve-sources in parallel with detail and does not re-fetch detail after sources resolve', async () => {
		const detailGate = Promise.withResolvers<PlaylistDetailV3>();
		const api = servePlaylist(makePlaylist(), {
			'GET /api/v3/playlists/{playlist_id}': () => detailGate.promise,
			'POST /api/v3/playlists/{playlist_id}/resolve-sources': {
				sources: {
					'trk-1': ['local', 'jellyfin']
				}
			} as RouteData<'POST /api/v3/playlists/{playlist_id}/resolve-sources'>
		});
		await renderDetail('pl-1');

		// resolve-sources starts immediately alongside detail instead of waiting a full RTT.
		await vi.waitFor(() => {
			expect(api.calls('POST /api/v3/playlists/{playlist_id}/resolve-sources')).toHaveLength(1);
		});
		expect(api.calls('GET /api/v3/playlists/{playlist_id}')).toHaveLength(1);

		detailGate.resolve(
			makePlaylist({
				tracks: [
					makeTrack({
						id: 'trk-1',
						position: 0,
						track_name: 'Healed Track',
						available_sources: []
					})
				],
				track_count: 1
			})
		);

		await expect
			.element(page.getByRole('heading', { name: 'My Playlist', level: 1 }))
			.toBeVisible();
		await page.getByRole('button', { name: 'Play Healed Track' }).click();
		expect(mockPlayQueue).toHaveBeenCalledTimes(1);
		// Resolved sources overlay reactively onto detailQuery without a 3rd-RTT detail refetch.
		expect(api.calls('GET /api/v3/playlists/{playlist_id}')).toHaveLength(1);
	});

	it('re-runs resolve-sources when returning after navigating away from an empty-sources playlist', async () => {
		const pl1 = makePlaylist({ id: 'pl-1', name: 'Empty One' });
		const pl2 = makePlaylist({ id: 'pl-2', name: 'Second Playlist' });
		const api = servePlaylist(pl1, {
			'GET /api/v3/playlists/{playlist_id}': ({ params }) =>
				params.playlist_id === 'pl-2' ? pl2 : pl1,
			'POST /api/v3/playlists/{playlist_id}/resolve-sources': {
				sources: {}
			} as RouteData<'POST /api/v3/playlists/{playlist_id}/resolve-sources'>
		});

		const view = await renderDetail('pl-1');
		await vi.waitFor(() => {
			expect(
				api
					.calls('POST /api/v3/playlists/{playlist_id}/resolve-sources')
					.filter((c) => c.params.playlist_id === 'pl-1')
			).toHaveLength(1);
		});

		await view.rerender({ data: { playlistId: 'pl-2' } } as unknown as Parameters<
			typeof DetailPage
		>[1]);
		await vi.waitFor(() => {
			expect(
				api
					.calls('POST /api/v3/playlists/{playlist_id}/resolve-sources')
					.filter((c) => c.params.playlist_id === 'pl-2')
			).toHaveLength(1);
		});

		await view.rerender({ data: { playlistId: 'pl-1' } } as unknown as Parameters<
			typeof DetailPage
		>[1]);
		await vi.waitFor(() => {
			expect(
				api
					.calls('POST /api/v3/playlists/{playlist_id}/resolve-sources')
					.filter((c) => c.params.playlist_id === 'pl-1')
			).toHaveLength(2);
		});
	});

	it('optimistically switches source and re-enables resolve-sources after handleSourceChange', async () => {
		const track = makeTrack({
			id: 'trk-1',
			track_name: 'Switchable Track',
			source_type: 'local',
			available_sources: ['local', 'jellyfin']
		});
		const detail = makePlaylist({ id: 'pl-1', track_count: 1, tracks: [track] });
		const patchGate =
			Promise.withResolvers<RouteData<'PATCH /api/v3/playlists/{playlist_id}/tracks/{track_id}'>>();
		const refetchGate = Promise.withResolvers<PlaylistDetailV3>();
		let detailGets = 0;
		const api = servePlaylist(detail, {
			'GET /api/v3/playlists/{playlist_id}': () => {
				detailGets += 1;
				return detailGets === 1 ? detail : refetchGate.promise;
			},
			'POST /api/v3/playlists/{playlist_id}/resolve-sources': {
				sources: {}
			} as RouteData<'POST /api/v3/playlists/{playlist_id}/resolve-sources'>,
			'PATCH /api/v3/playlists/{playlist_id}/tracks/{track_id}': () => patchGate.promise
		});

		await renderDetail('pl-1');
		await vi.waitFor(() => {
			expect(api.calls('POST /api/v3/playlists/{playlist_id}/resolve-sources')).toHaveLength(1);
		});

		await page.getByRole('button', { name: 'Local' }).click();
		await page.getByRole('button', { name: 'Jellyfin' }).click();

		// Optimistic source flip must update the DOM while PATCH is still in flight.
		await expect.element(page.getByRole('button', { name: 'Jellyfin' })).toBeVisible();
		expect(api.calls('PATCH /api/v3/playlists/{playlist_id}/tracks/{track_id}')).toHaveLength(1);

		patchGate.resolve({
			...track,
			source_type: 'jellyfin',
			track_source_id: 'jf-track-1',
			available_sources: ['local', 'jellyfin']
		} as unknown as RouteData<'PATCH /api/v3/playlists/{playlist_id}/tracks/{track_id}'>);

		// Optimistic state stays visible while the invalidated detail refetch is still in flight.
		await vi.waitFor(() => {
			expect(api.calls('GET /api/v3/playlists/{playlist_id}')).toHaveLength(2);
		});
		await expect.element(page.getByRole('button', { name: 'Jellyfin' })).toBeVisible();

		// Even if the refetch returns the older snapshot, patchTrack applies the resolved PATCH fields.
		refetchGate.resolve(detail);

		await vi.waitFor(() => {
			expect(api.calls('POST /api/v3/playlists/{playlist_id}/resolve-sources')).toHaveLength(2);
		});
		await expect.element(page.getByRole('button', { name: 'Jellyfin' })).toBeVisible();
	});

	it('applies newly healed sources when parallel resolve-sources settles before detailQuery', async () => {
		const detailGate = Promise.withResolvers<PlaylistDetailV3>();
		const api = servePlaylist(makePlaylist(), {
			'GET /api/v3/playlists/{playlist_id}': () => detailGate.promise,
			'POST /api/v3/playlists/{playlist_id}/resolve-sources': {
				sources: {
					'trk-1': ['local', 'jellyfin']
				}
			} as RouteData<'POST /api/v3/playlists/{playlist_id}/resolve-sources'>
		});

		await renderDetail('pl-1');
		// Wait until resolve-sources settles BEFORE detailQuery resolves so its dataUpdatedAt is earlier.
		const sourcesKey = PlaylistQueryKeyFactory.sources('user-1', 'pl-1');
		await vi.waitFor(() => {
			expect(queryClient.getQueryData(sourcesKey)).toBeDefined();
		});
		expect(api.calls('GET /api/v3/playlists/{playlist_id}')).toHaveLength(1);

		detailGate.resolve(
			makePlaylist({
				track_count: 1,
				tracks: [
					makeTrack({
						id: 'trk-1',
						position: 0,
						track_name: 'Partial Source Track',
						source_type: 'local',
						available_sources: ['local']
					})
				]
			})
		);

		// Track had partial ['local'] sources, so healed ['local', 'jellyfin'] must turn the badge into a picker button.
		const sourcePickerButton = page.getByRole('button', { name: 'Local' });
		await expect.element(sourcePickerButton).toBeVisible();
		await sourcePickerButton.click();
		await expect.element(page.getByRole('button', { name: 'Jellyfin' })).toBeVisible();
	});

	it('applies newly healed sources on pl-1 -> pl-2 navigation when pl-2 resolve-sources settles first', async () => {
		const pl1 = makePlaylist({ id: 'pl-1', name: 'First Playlist' });
		const pl2DetailGate = Promise.withResolvers<PlaylistDetailV3>();
		servePlaylist(pl1, {
			'GET /api/v3/playlists/{playlist_id}': ({ params }) =>
				params.playlist_id === 'pl-2' ? pl2DetailGate.promise : pl1,
			'POST /api/v3/playlists/{playlist_id}/resolve-sources': ({ params }) =>
				({
					sources: params.playlist_id === 'pl-2' ? { 'trk-2': ['local', 'jellyfin'] } : {}
				}) as RouteData<'POST /api/v3/playlists/{playlist_id}/resolve-sources'>
		});

		const view = await renderDetail('pl-1');
		await expect.element(page.getByRole('heading', { name: 'First Playlist' })).toBeVisible();

		await view.rerender({ data: { playlistId: 'pl-2' } } as unknown as Parameters<
			typeof DetailPage
		>[1]);

		const pl2SourcesKey = PlaylistQueryKeyFactory.sources('user-1', 'pl-2');
		await vi.waitFor(() => {
			expect(queryClient.getQueryData(pl2SourcesKey)).toBeDefined();
		});

		pl2DetailGate.resolve(
			makePlaylist({
				id: 'pl-2',
				name: 'Second Playlist',
				track_count: 1,
				tracks: [
					makeTrack({
						id: 'trk-2',
						position: 0,
						track_name: 'Navigated Partial Track',
						source_type: 'local',
						available_sources: ['local']
					})
				]
			})
		);

		const sourcePickerButton = page.getByRole('button', { name: 'Local' });
		await expect.element(sourcePickerButton).toBeVisible();
		await sourcePickerButton.click();
		await expect.element(page.getByRole('button', { name: 'Jellyfin' })).toBeVisible();
	});
});
