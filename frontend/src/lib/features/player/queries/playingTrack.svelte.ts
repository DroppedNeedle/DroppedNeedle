import { createQuery, useQueryClient, type QueryClient } from '@tanstack/svelte-query';
import type { Getter } from 'runed';
import { api } from '$lib/api/client';
import type { components } from '$lib/api/v3/openapi';
import { v3 } from '$lib/api/v3/endpoint';
import { LibraryQueryKeyFactory } from '$lib/features/library/queries/LibraryQueryKeyFactory';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { libraryTrackId } from '$lib/features/player/state/skipByRating.svelte';
import { STALE_SLOW } from '$lib/queries/staleTime';
import { authStore } from '$lib/stores/authStore.svelte';

type TrackView = components['schemas']['TrackView'];

const TRACK_LIST_KINDS = new Set(['album-tracks', 'tracks', 'track-block']);

function isRecord(value: unknown): value is Record<string, unknown> {
	return typeof value === 'object' && value !== null;
}

function isTrackView(value: unknown): value is TrackView {
	if (!isRecord(value)) return false;
	return (
		typeof value.id === 'string' &&
		typeof value.title === 'string' &&
		typeof value.album_id === 'string' &&
		typeof value.album_title === 'string' &&
		typeof value.album_artist_name === 'string' &&
		typeof value.artist_name === 'string' &&
		typeof value.disc_number === 'number' &&
		typeof value.track_number === 'number' &&
		typeof value.format === 'string' &&
		typeof value.file_size_bytes === 'number' &&
		typeof value.row_revision === 'number' &&
		typeof value.favorite === 'boolean' &&
		typeof value.cover_available === 'boolean' &&
		typeof value.art_missing === 'boolean' &&
		typeof value.place === 'string' &&
		(value.genre === undefined || value.genre === null || typeof value.genre === 'string')
	);
}

function findInItems(items: unknown[], trackId: string): TrackView | undefined {
	for (const item of items) {
		if (isTrackView(item) && item.id === trackId) return item;
	}
	return undefined;
}

function findInCachedData(data: unknown, trackId: string): TrackView | undefined {
	if (!isRecord(data)) return undefined;
	if (Array.isArray(data.items)) {
		return findInItems(data.items, trackId);
	}
	if (Array.isArray(data.pages)) {
		for (const page of data.pages) {
			if (isRecord(page) && Array.isArray(page.items)) {
				const found = findInItems(page.items, trackId);
				if (found) return found;
			}
		}
	}
	return undefined;
}

function findCachedTrack(
	client: QueryClient,
	userId: string,
	trackId: string
): { data: TrackView; updatedAt: number } | undefined {
	let best: { data: TrackView; updatedAt: number } | undefined;
	const queries = client.getQueryCache().findAll({
		queryKey: LibraryQueryKeyFactory.catalog.root(userId)
	});
	for (const query of queries) {
		const kind = query.queryKey[3];
		if (typeof kind !== 'string' || !TRACK_LIST_KINDS.has(kind)) continue;
		const { data, dataUpdatedAt, isInvalidated } = query.state;
		if (isInvalidated || !dataUpdatedAt) continue;
		if (best && dataUpdatedAt <= best.updatedAt) continue;
		const found = findInCachedData(data, trackId);
		if (found) {
			best = { data: found, updatedAt: dataUpdatedAt };
		}
	}
	return best;
}

/** The library track playing: its own id, or its library copy's. */
export function playingTrackId(): string | null {
	const np = playerStore.nowPlaying;
	const item = playerStore.currentQueueItem;
	if (item && item.trackSourceId === np?.trackSourceId) return libraryTrackId(item);
	return np?.sourceType === 'local' ? (np.trackSourceId ?? null) : null;
}

/** One library track, seeded from warm catalog lists and read only while there is an id. */
export const getLibraryTrackQuery = (getTrackId: Getter<string | null>) => {
	const client = useQueryClient();
	return createQuery(() => {
		const id = getTrackId();
		const userId = authStore.user?.id;
		const queryKey = LibraryQueryKeyFactory.catalog.trackDetail(userId, id ?? '');
		const cached =
			userId && id && client.getQueryData(queryKey) === undefined
				? findCachedTrack(client, userId, id)
				: undefined;
		return {
			queryKey,
			queryFn: ({ signal }) =>
				api.v3.GET(v3('/api/v3/library/tracks/{id}', { path: { id: id ?? '' } }), { signal }),
			enabled: Boolean(userId && id),
			staleTime: STALE_SLOW,
			...(cached ? { initialData: cached.data, initialDataUpdatedAt: cached.updatedAt } : {})
		};
	});
};
