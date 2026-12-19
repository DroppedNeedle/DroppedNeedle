import { tracksQuery } from '$lib/features/library/queries/listQueries';
import { v3 } from '$lib/api/v3/endpoint';
import { api } from '$lib/api/client';
import type { components } from '$lib/api/v3/openapi';
import type { LibraryV3TracksParams } from './LibraryQueryKeyFactory';

/**
 * Track list orders the v3 catalog serves. `hearted` is the favourites' own
 * order, the newest heart first.
 */
type NamedSort = 'title' | 'artist' | 'album';
export type LibraryTrackSort =
	| 'recent'
	| 'oldest'
	| NamedSort
	| `${NamedSort}-desc`
	| 'random'
	| 'hearted'
	| 'server-plays'
	| 'server-plays-desc';
const orders: Record<
	Exclude<LibraryTrackSort, 'hearted'>,
	Pick<LibraryV3TracksParams, 'sort' | 'order'>
> = {
	recent: { sort: 'date_added', order: 'desc' },
	oldest: { sort: 'date_added', order: 'asc' },
	title: { sort: 'title', order: 'asc' },
	'title-desc': { sort: 'title', order: 'desc' },
	artist: { sort: 'artist', order: 'asc' },
	'artist-desc': { sort: 'artist', order: 'desc' },
	album: { sort: 'album', order: 'asc' },
	'album-desc': { sort: 'album', order: 'desc' },
	random: { sort: 'random', order: 'asc' },
	'server-plays': { sort: 'server_plays', order: 'asc' },
	'server-plays-desc': { sort: 'server_plays', order: 'desc' }
};

/** One page of the track list; `next` reads the page after it. */
export type LibraryTrackPage = Pick<
	components['schemas']['TrackListPage'],
	'items' | 'total' | 'next' | 'play_stats' | 'server_plays'
>;

/** The track list's format, rating and compound rule filters. */
export type LibraryTrackFilters = Pick<
	LibraryV3TracksParams,
	'formats' | 'formatMode' | 'rating' | 'ratingMode' | 'ruleGroup' | 'view'
>;

/** The track list's params for one order and search, the cursor aside. */
export function libraryTrackParams(
	limit: number,
	sort: LibraryTrackSort,
	q: string = '',
	favorites = false,
	filters: LibraryTrackFilters = {}
): LibraryV3TracksParams {
	return {
		limit,
		...(filters.view ? { view: filters.view } : {}),
		...(sort === 'hearted' ? {} : orders[sort]),
		...(q ? { q } : {}),
		...(filters.formats?.length
			? {
					formats: filters.formats,
					...(filters.formatMode === 'without' ? { formatMode: 'without' as const } : {})
				}
			: {}),
		...(filters.rating
			? {
					rating: filters.rating,
					...(filters.ratingMode === 'at_most' ? { ratingMode: 'at_most' as const } : {})
				}
			: {}),
		...(filters.ruleGroup ? { ruleGroup: filters.ruleGroup } : {}),
		...(favorites ? { favorites: true } : {})
	};
}

/** One page of the local catalog's tracks: the first, or the one `after` names. */
export function fetchLibraryTracks(
	params: LibraryV3TracksParams,
	after: string | null,
	signal?: AbortSignal
): Promise<LibraryTrackPage> {
	return api.v3.GET(
		v3('/api/v3/library/tracks', {
			query: tracksQuery(params, after)
		}),
		{ signal }
	);
}

/**
 * One page of the local catalog's tracks from a position in the list, its
 * `next` reading on from there. A random order reads `params.seed`.
 */
export function fetchLibraryTracksAt(
	params: LibraryV3TracksParams,
	offset: number,
	signal?: AbortSignal
): Promise<LibraryTrackPage> {
	return api.v3.GET(
		v3('/api/v3/library/tracks', {
			query: {
				...tracksQuery(params, null),
				offset,
				...(params.seed !== undefined ? { seed: params.seed } : {})
			}
		}),
		{ signal }
	);
}
