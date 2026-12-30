import { createFavoriteTracksQuery } from '$lib/features/library/queries/FavoriteMutations.svelte';

/**
 * Whether the caller hearted this library track, read from their own
 * favourites list (no read answers for one track). False until it is read.
 */
export function getTrackFavoriteQuery(getTrackId: () => string | null) {
	const query = createFavoriteTracksQuery(() => Boolean(getTrackId()));

	return {
		get favorite(): boolean {
			const id = getTrackId();
			return Boolean(
				id &&
				query.data?.pages.some((page) =>
					page.items.some((track) => track.id === id && track.favorite)
				)
			);
		},
		/** When the list was last read, so a heart being saved knows when it shows. */
		get readAt(): number {
			return query.dataUpdatedAt;
		}
	};
}
