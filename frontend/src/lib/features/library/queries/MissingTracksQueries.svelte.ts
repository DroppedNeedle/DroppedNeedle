// "Get missing tracks" for every album the Missing tracks filter lists
// (curators): the albums as the list pages them, one press asking for each
// album's missing tracks alone, and the press's progress while it runs.
import { createQuery } from '@tanstack/svelte-query';
import type { Getter } from 'runed';

import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { DownloadQueryKeyFactory } from '$lib/features/downloads/queries/DownloadQueryKeyFactory';
import { albumsQuery } from '$lib/features/library/queries/listQueries';
import type { LibraryV3AlbumsParams } from '$lib/features/library/queries/LibraryQueryKeyFactory';
import type { AlbumView } from '$lib/features/library/queries/types';
import { STALE_LIVE } from '$lib/queries/staleTime';
import { createAppMutation, downloadsChanged } from '$lib/queries/effects';
import { authStore } from '$lib/stores/authStore.svelte';

export type MissingTracksProgress = components['schemas']['MissingTracksProgress'];

/** Most albums one press asks for, as the server takes them. */
export const MOST_ALBUMS = 500;
const PAGE = 200;
const PROGRESS_POLL_MS = 2_000;

/** Tracks an album's copy lacks, by its edition's track count. */
export function missingOf(album: AlbumView): number {
	return Math.max(0, (album.expected_track_count ?? 0) - album.track_count);
}

/** The albums `params` lists, page by page, at most {@link MOST_ALBUMS}. */
export async function listedAlbums(params: LibraryV3AlbumsParams): Promise<{
	albums: AlbumView[];
	more: boolean;
}> {
	const albums: AlbumView[] = [];
	let after: string | null = null;
	do {
		const page: components['schemas']['AlbumPage'] = await api.v3.GET(
			v3('/api/v3/library/albums', { query: albumsQuery({ ...params, limit: PAGE }, after) })
		);
		albums.push(...page.items);
		after = page.next ?? null;
	} while (after && albums.length < MOST_ALBUMS);
	return { albums: albums.slice(0, MOST_ALBUMS), more: !!after || albums.length > MOST_ALBUMS };
}

export function createFetchMissingTracksMutation() {
	return createAppMutation(() => ({
		mutationFn: (albums: AlbumView[]) =>
			api.v3.POST(v3('/api/v3/requests/missing-tracks'), {
				albums: albums.map((album) => ({
					album_id: album.id,
					release_group_mbid: album.release_group_mbid ?? ''
				}))
			}),
		effects: () => [downloadsChanged(authStore.user?.id)]
	}));
}

export function missingTracksLive(progress: MissingTracksProgress | undefined): boolean {
	return progress?.state === 'queued' || progress?.state === 'running';
}

export const getMissingTracksProgressQuery = (getJobId: Getter<string | null>) =>
	createQuery(() => {
		const userId = authStore.user?.id;
		const jobId = getJobId();
		return {
			queryKey: DownloadQueryKeyFactory.missingTracks(userId, jobId ?? ''),
			enabled: !!userId && !!jobId,
			staleTime: STALE_LIVE,
			refetchInterval: (query: { state: { data?: MissingTracksProgress } }) =>
				missingTracksLive(query.state.data) ? PROGRESS_POLL_MS : false,
			queryFn: ({ signal }: { signal: AbortSignal }) =>
				api.v3.GET(
					v3('/api/v3/requests/missing-tracks/{job_id}', { path: { job_id: jobId ?? '' } }),
					{ signal }
				)
		};
	});
