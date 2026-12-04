import type { components } from '$lib/api/v3/openapi';

export type FavoriteTabId = 'albums' | 'artists' | 'tracks';

type FavoriteCounts = Pick<
	components['schemas']['StatsView'],
	'favorite_albums' | 'favorite_artists' | 'favorite_tracks'
>;

/**
 * The first favourites tab that holds items, so landing on Favourites opens a
 * non-empty list when the user only hearted artists or tracks. Defaults to
 * albums when counts are absent or all zero.
 */
export function firstFavoriteTab(stats: FavoriteCounts | null | undefined): FavoriteTabId {
	if (!stats) return 'albums';
	if (stats.favorite_albums > 0) return 'albums';
	if (stats.favorite_artists > 0) return 'artists';
	if (stats.favorite_tracks > 0) return 'tracks';
	return 'albums';
}
