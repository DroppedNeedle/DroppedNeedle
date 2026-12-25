import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import {
	fetchRemoteGenreSongs,
	fetchRemoteTracksPage,
	readRemoteAlbumTracks
} from '../queries/RemoteQueries.svelte';
import type { RemoteAlbum } from '../queries/types';
import SourceAlbumModal from './SourceAlbumModal.svelte';

const ALBUM_TRACKS = 'GET /api/v3/remotes/{source}/albums/{id}/tracks';
const REMOTE_TRACKS = 'GET /api/v3/remotes/{source}/tracks';
const GENRE_SONGS = 'GET /api/v3/remotes/{source}/genres/songs';

function makeAlbum(id: string, title: string): RemoteAlbum {
	return {
		source: 'plex',
		id,
		title,
		artist_name: `Artist ${id}`,
		artist_id: `ar-${id}`,
		year: 2024,
		track_count: 2,
		image_url: null,
		release_group_mbid: null,
		artist_mbid: null
	};
}

function tracksPage(prefix: string): RouteData<typeof ALBUM_TRACKS> {
	return {
		items: [
			{
				source: 'plex',
				id: `${prefix}-t1`,
				title: `${prefix} Opener`,
				artist_name: `Artist ${prefix}`,
				album_name: `Album ${prefix}`,
				album_id: prefix,
				track_number: 1,
				disc_number: 1,
				duration_secs: 200,
				image_url: null
			}
		],
		total: 1,
		limit: 50,
		offset: 0
	};
}

beforeEach(() => {
	queryClient.clear();
	signInAs('user', { id: 'user-a' });
});

afterEach(() => {
	vi.restoreAllMocks();
	queryClient.clear();
	authStore.clear();
});

describe('SourceAlbumModal AbortSignal cancellation', () => {
	it('aborts the in-flight album tracks request when closed while keeping or clearing album', async () => {
		for (const clearAlbum of [false, true]) {
			queryClient.clear();
			const gate = Promise.withResolvers<RouteData<typeof ALBUM_TRACKS>>();
			const api = fakeApi({
				[ALBUM_TRACKS]: () => gate.promise
			});

			const albumA = makeAlbum('album-a', 'Album A');
			const view = await renderWithQuery(
				SourceAlbumModal,
				{
					open: true,
					sourceType: 'plex',
					album: albumA,
					onclose: () => undefined
				},
				{ client: queryClient }
			);

			await vi.waitFor(() => expect(api.calls(ALBUM_TRACKS)).toHaveLength(1));
			const reqA = api.calls(ALBUM_TRACKS)[0];
			expect(reqA?.signal).toBeInstanceOf(AbortSignal);
			expect(reqA?.signal?.aborted).toBe(false);

			await view.rerender({
				open: false,
				album: clearAlbum ? null : albumA
			});

			await vi.waitFor(() => expect(reqA?.signal?.aborted).toBe(true));
			view.unmount();
		}
	});

	it('aborts Album A when switching to Album B and retries failed track fetches cleanly', async () => {
		const gateA = Promise.withResolvers<RouteData<typeof ALBUM_TRACKS>>();
		let failB = true;
		const api = fakeApi({
			[ALBUM_TRACKS]: ({ params }) => {
				if (params.id === 'album-a') return gateA.promise;
				if (failB) {
					failB = false;
					return apiError(500, 'INTERNAL', 'Track list failed');
				}
				return tracksPage('album-b');
			}
		});

		const view = await renderWithQuery(
			SourceAlbumModal,
			{
				open: true,
				sourceType: 'plex',
				album: makeAlbum('album-a', 'Album A'),
				onclose: () => undefined
			},
			{ client: queryClient }
		);

		await vi.waitFor(() => expect(api.calls(ALBUM_TRACKS)).toHaveLength(1));
		const reqA = api.calls(ALBUM_TRACKS)[0];
		expect(reqA?.signal?.aborted).toBe(false);

		await view.rerender({ album: makeAlbum('album-b', 'Album B') });
		await vi.waitFor(() => expect(reqA?.signal?.aborted).toBe(true));

		const alert = page.getByRole('alert');
		await expect.element(alert).toBeVisible();
		await expect.element(alert).toHaveTextContent('Track list failed');

		await alert.getByRole('button', { name: 'Try again' }).click();
		await expect.element(page.getByText('album-b Opener')).toBeVisible();
	});
});

describe('remote AbortSignal forwarding', () => {
	it('aborts fetchRemoteTracksPage on both caller AbortController and queryClient.cancelQueries', async () => {
		const gate1 = Promise.withResolvers<RouteData<typeof REMOTE_TRACKS>>();
		const gate2 = Promise.withResolvers<RouteData<typeof REMOTE_TRACKS>>();
		let count = 0;
		const api = fakeApi({
			[REMOTE_TRACKS]: () => (++count === 1 ? gate1.promise : gate2.promise)
		});

		const caller = new AbortController();
		const p1 = fetchRemoteTracksPage('plex', { limit: 50, offset: 0 }, caller.signal).catch(
			() => undefined
		);
		await vi.waitFor(() => expect(api.calls(REMOTE_TRACKS)).toHaveLength(1));
		const req1 = api.calls(REMOTE_TRACKS)[0];
		expect(req1?.signal?.aborted).toBe(false);
		caller.abort();
		expect(req1?.signal?.aborted).toBe(true);
		gate1.resolve({ items: [], total: 0, limit: 50, offset: 0 });
		await p1;

		const caller2 = new AbortController();
		const p2 = fetchRemoteTracksPage('plex', { limit: 50, offset: 50 }, caller2.signal).catch(
			() => undefined
		);
		await vi.waitFor(() => expect(api.calls(REMOTE_TRACKS)).toHaveLength(2));
		const req2 = api.calls(REMOTE_TRACKS)[1];
		expect(req2?.signal?.aborted).toBe(false);
		await queryClient.cancelQueries();
		expect(req2?.signal?.aborted).toBe(true);
		gate2.resolve({ items: [], total: 0, limit: 50, offset: 50 });
		await p2;
	});

	it('forwards caller AbortSignal through readRemoteAlbumTracks and fetchRemoteGenreSongs', async () => {
		const albumGate = Promise.withResolvers<RouteData<typeof ALBUM_TRACKS>>();
		const genreGate = Promise.withResolvers<RouteData<typeof GENRE_SONGS>>();
		const api = fakeApi({
			[ALBUM_TRACKS]: () => albumGate.promise,
			[GENRE_SONGS]: () => genreGate.promise
		});

		const albumController = new AbortController();
		const pAlbum = readRemoteAlbumTracks('plex', 'a-1', albumController.signal).catch(
			() => undefined
		);
		await vi.waitFor(() => expect(api.calls(ALBUM_TRACKS)).toHaveLength(1));
		expect(api.calls(ALBUM_TRACKS)[0]?.signal?.aborted).toBe(false);
		albumController.abort();
		expect(api.calls(ALBUM_TRACKS)[0]?.signal?.aborted).toBe(true);
		albumGate.resolve(tracksPage('a-1'));
		await pAlbum;

		const genreController = new AbortController();
		const pGenre = fetchRemoteGenreSongs(
			'plex',
			['Rock'],
			false,
			{ limit: 50, offset: 0 },
			genreController.signal
		).catch(() => undefined);
		await vi.waitFor(() => expect(api.calls(GENRE_SONGS)).toHaveLength(1));
		expect(api.calls(GENRE_SONGS)[0]?.signal?.aborted).toBe(false);
		genreController.abort();
		expect(api.calls(GENRE_SONGS)[0]?.signal?.aborted).toBe(true);
		genreGate.resolve({ items: [], total: 0, limit: 50, offset: 0 });
		await pGenre;
	});

	it('cancels the TanStack query synchronously on caller abort so an immediate same-key fetch starts fresh', async () => {
		let callCount = 0;
		const api = fakeApi({
			[GENRE_SONGS]: ({ signal }) => {
				callCount += 1;
				if (callCount === 1) {
					return new Promise<RouteData<typeof GENRE_SONGS>>((_resolve, reject) => {
						signal?.addEventListener(
							'abort',
							() => reject(new DOMException('The request was cancelled', 'AbortError')),
							{ once: true }
						);
					});
				}
				return tracksPage('rock-fresh');
			}
		});

		const controller1 = new AbortController();
		const call1 = fetchRemoteGenreSongs(
			'plex',
			['Rock'],
			false,
			{ limit: 50, offset: 0 },
			controller1.signal
		);
		await vi.waitFor(() => expect(api.calls(GENRE_SONGS)).toHaveLength(1));

		const controller2 = new AbortController();
		controller1.abort();
		const call2 = fetchRemoteGenreSongs(
			'plex',
			['Rock'],
			false,
			{ limit: 50, offset: 0 },
			controller2.signal
		);

		await expect(call1).rejects.toThrow();
		await expect(call2).resolves.toEqual(tracksPage('rock-fresh').items);
		expect(api.calls(GENRE_SONGS)).toHaveLength(2);

		// Pre-aborted caller signal rejects immediately without hitting the API.
		const aborted = new AbortController();
		aborted.abort();
		await expect(
			fetchRemoteGenreSongs('plex', ['Rock'], false, { limit: 50, offset: 0 }, aborted.signal)
		).rejects.toMatchObject({ name: 'AbortError' });
		expect(api.calls(GENRE_SONGS)).toHaveLength(2);
	});
});
