import { SvelteMap } from 'svelte/reactivity';
import {
	createFavoriteTracksQuery,
	createSetFavoriteMutation
} from '$lib/features/library/queries/FavoriteMutations.svelte';
import { readonlySet } from '$lib/utils/collections';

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
	const query = createFavoriteTracksQuery(getEnabled);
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
