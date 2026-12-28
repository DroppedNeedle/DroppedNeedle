import { createInfiniteQuery, useQueryClient } from '@tanstack/svelte-query';
import { SvelteMap } from 'svelte/reactivity';
import { v3 } from '$lib/api/v3/endpoint';
import { api } from '$lib/api/client';
import { createSetFavoriteMutation } from '$lib/features/library/queries/FavoriteMutations.svelte';
import { LibraryQueryKeyFactory } from '$lib/features/library/queries/LibraryQueryKeyFactory';
import { authStore } from '$lib/stores/authStore.svelte';
import { readonlySet } from '$lib/utils/collections';

// Matches `favoriteTrack.svelte.ts` so playlists reuse the exact same single
// cached favourite-tracks query instead of firing per-row lookups.
const FAVORITES_PARAMS = { limit: 500, favorites: true } as const;
const MAX_PAGES = 20;

interface OptimisticFavorite {
	favorite: boolean;
	token: number;
	/** `null` while the mutation is in flight; `query.dataUpdatedAt` once settled. */
	settledAt: number | null;
}

/**
 * Shared favourite-track membership and optimistic heart toggle for playlist
 * rows backed by local library files (zero N+1 requests).
 */
export function createPlaylistTrackFavorites(getEnabled: () => boolean) {
	const client = useQueryClient();
	const key = () => LibraryQueryKeyFactory.catalog.tracks(authStore.user?.id, FAVORITES_PARAMS);
	const query = createInfiniteQuery(() => ({
		queryKey: key(),
		enabled: Boolean(authStore.user?.id && getEnabled()),
		initialPageParam: null as string | null,
		queryFn: ({ pageParam, signal }) =>
			api.v3.GET(
				v3('/api/v3/library/tracks', {
					query: { ...FAVORITES_PARAMS, ...(pageParam ? { after: pageParam } : {}) }
				}),
				{ signal }
			),
		getNextPageParam: (page, pages) =>
			pages.length < MAX_PAGES ? (page.next ?? undefined) : undefined
	}));

	$effect(() => {
		if (query.hasNextPage && !query.isFetchingNextPage) void query.fetchNextPage();
	});

	$effect(() => {
		if (!query.isStale || query.isFetching || !getEnabled()) return;
		if (client.getQueryState(key())?.isInvalidated) void query.refetch();
	});

	const heart = createSetFavoriteMutation();
	let nextToken = 0;
	const optimistic = new SvelteMap<string, OptimisticFavorite>();

	// Drop settled optimistic entries once the favourites list has refetched past them.
	$effect(() => {
		const updatedAt = query.dataUpdatedAt;
		for (const [trackId, entry] of optimistic) {
			if (entry.settledAt !== null && updatedAt > entry.settledAt) {
				optimistic.delete(trackId);
			}
		}
	});

	const favoriteIds = $derived.by(() => {
		const ids = readonlySet<string>();
		for (const page of query.data?.pages ?? []) {
			for (const track of page.items) {
				if (track.favorite) ids.add(track.id);
			}
		}
		return ids;
	});

	return {
		isFavorite(trackId: string): boolean {
			const pending = optimistic.get(trackId);
			if (pending && (pending.settledAt === null || query.dataUpdatedAt <= pending.settledAt)) {
				return pending.favorite;
			}
			return favoriteIds.has(trackId);
		},
		toggle(trackId: string, favorited: boolean): void {
			const token = ++nextToken;
			optimistic.set(trackId, { favorite: favorited, token, settledAt: null });
			heart.mutate(
				{ kind: 'track', itemId: trackId, favorited },
				{
					onSuccess: () => {
						const cur = optimistic.get(trackId);
						if (cur?.token === token) {
							optimistic.set(trackId, { ...cur, settledAt: query.dataUpdatedAt });
						}
					},
					onError: () => {
						const cur = optimistic.get(trackId);
						if (cur?.token === token) optimistic.delete(trackId);
					}
				}
			);
		}
	};
}
