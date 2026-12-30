import { cursorQuery } from '$lib/features/library/queries/listQueries';
import { pageQuery } from '$lib/features/library/queries/listQueries';
import { tracksQuery } from '$lib/features/library/queries/listQueries';
import { artistsQuery } from '$lib/features/library/queries/listQueries';
import { albumsQuery } from '$lib/features/library/queries/listQueries';
import { v3 } from '$lib/api/v3/endpoint';
import {
	createInfiniteQuery,
	createQueries,
	createQuery,
	keepPreviousData,
	queryOptions
} from '@tanstack/svelte-query';
import type { Getter } from 'runed';
import { api } from '$lib/api/client';
import type { V3Body } from '$lib/api/v3/client';
import {
	LibraryQueryKeyFactory,
	type LibraryV3AlbumsParams,
	type LibraryV3ArtistsParams,
	type LibraryV3LettersParams,
	type LibraryV3TracksParams,
	type LibraryV3UserId
} from './LibraryQueryKeyFactory';
import { toMusicBrainzAlbums } from '$lib/features/search/queries/SearchV3Adapters';
import type { SearchRemoteStatus } from '$lib/features/search/queries/types';
import { fetchLibraryTracks, fetchLibraryTracksAt } from './libraryTracks';
import type { components } from '$lib/api/v3/openapi';
import type { Album } from '$lib/features/album/queries/types';
import type {
	AlbumDetailView,
	AlbumView,
	ArtistSort,
	ArtistView,
	LibraryAlbumStatus,
	LibraryArtistScope,
	TrackView
} from '$lib/features/library/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { PERSIST } from '$lib/queries/persistedCache';

type LibraryMembershipResponse = components['schemas']['LibraryMembershipResponse'];

// Catalog reads for the local library. Keys come from the v3 key set, which
// carries the user id because the views include per-caller favorite flags.

const userId = () => authStore.user?.id;

export const getLibraryMembershipQueryOptions = (
	userId: string | undefined,
	identifiers: string[]
) => {
	const albumIds = identifiers
		.map((id) => id.trim().toLowerCase())
		.filter((id, index, allIds) => Boolean(id) && allIds.indexOf(id) === index)
		.sort();
	return queryOptions({
		enabled: Boolean(userId && albumIds.length),
		queryKey: LibraryQueryKeyFactory.membership(userId, albumIds),
		queryFn: async ({ signal }) => {
			let ownedIds: string[] = [];
			let requestedIds: string[] = [];
			let heldTracks: LibraryMembershipResponse['held_tracks'] = [];
			let places: LibraryMembershipResponse['places'] = [];
			for (let offset = 0; offset < albumIds.length; offset += 500) {
				const membership: LibraryMembershipResponse = await api.v3.POST(
					v3('/api/v3/library/membership'),
					{ album_ids: albumIds.slice(offset, offset + 500) },
					{ signal }
				);
				ownedIds = ownedIds.concat(membership.owned_ids ?? []);
				requestedIds = requestedIds.concat(membership.requested_ids ?? []);
				heldTracks = heldTracks.concat(membership.held_tracks ?? []);
				places = places.concat(membership.places ?? []);
			}
			return {
				owned_ids: ownedIds.sort(),
				requested_ids: requestedIds.sort(),
				held_tracks: heldTracks.sort((a, b) => a.id.localeCompare(b.id)),
				places: places.sort((a, b) => a.id.localeCompare(b.id))
			};
		}
	});
};

export const getLibraryMembershipQuery = (getAlbumIds: Getter<string[]>) =>
	createQuery(() => getLibraryMembershipQueryOptions(authStore.user?.id, getAlbumIds()));

const getLibraryAlbumsQueryOptions = (forUser: LibraryV3UserId, params: LibraryV3AlbumsParams) =>
	queryOptions({
		placeholderData: keepPreviousData,
		meta: PERSIST,
		queryKey: LibraryQueryKeyFactory.catalog.albums(forUser, params),
		queryFn: ({ signal }) =>
			api.v3.GET(
				v3('/api/v3/library/albums', {
					query: albumsQuery(params, null)
				}),
				{ signal }
			)
	});

export const getLibraryAlbumsQuery = (
	getParams: Getter<LibraryV3AlbumsParams>,
	getEnabled: Getter<boolean> = () => true
) =>
	createQuery(() => ({
		...getLibraryAlbumsQueryOptions(userId(), getParams()),
		enabled: getEnabled()
	}));

type ArtistPage = components['schemas']['ArtistPage'];

/** How many albums each primary format has, for the album list's format filter. */
export const getLibraryAlbumFormatsQuery = (getEnabled: Getter<boolean> = () => true) =>
	createQuery(() => ({
		enabled: getEnabled(),
		meta: PERSIST,
		queryKey: LibraryQueryKeyFactory.catalog.albumFormats(userId()),
		queryFn: async ({ signal }) =>
			(await api.v3.GET(v3('/api/v3/library/albums/formats'), { signal })).items
	}));

export type GenreView = components['schemas']['GenreView'];

/** The library's genres, most tracks first. */
export const getLibraryGenresQuery = (getEnabled: () => boolean = () => true) =>
	createQuery(() => ({
		queryKey: LibraryQueryKeyFactory.catalog.genres(userId()),
		enabled: getEnabled() && Boolean(userId()),
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/library/genres'), { signal }).then((answer) => answer.items)
	}));

export interface LibraryArtistsParams {
	/** `hearted` is the favourites' own order: the newest heart first. */
	sortBy: ArtistSort | 'hearted';
	sortOrder: components['schemas']['ListOrder'];
	q: string;
	scope: LibraryArtistScope;
	/** Only artists with at least this many tracks in the library. */
	minTracks?: number;
	/** Read `minTracks` the other way: only artists with fewer. */
	tracksBelow?: boolean;
	/** Only artists the caller rated: this many stars, see `ratingMode`. */
	rating?: number;
	ratingMode?: LibraryV3ArtistsParams['ratingMode'];
	favorites?: boolean;
	/** JSON-encoded compound rule group (`ArtistRuleGroup`). */
	ruleGroup?: string;
	/** The caller's play figures for each artist on a page. */
	includePlayStats?: boolean;
	includeServerPlays?: boolean;
	view?: LibraryV3ArtistsParams['view'];
}

/** The artist list's server params for the page's `params`, `limit` rows a page. */
export function libraryArtistParams(
	params: LibraryArtistsParams,
	limit: number
): LibraryV3ArtistsParams {
	return {
		limit,
		view: params.view,
		...(params.sortBy === 'hearted' ? {} : { sort: params.sortBy, order: params.sortOrder }),
		q: params.q || undefined,
		scope: params.scope,
		...(params.minTracks && params.minTracks > 1
			? { minTracks: params.minTracks, ...(params.tracksBelow ? { tracksBelow: true } : {}) }
			: {}),
		...(params.rating
			? {
					rating: params.rating,
					...(params.ratingMode === 'at_most' ? { ratingMode: 'at_most' as const } : {})
				}
			: {}),
		...(params.favorites ? { favorites: true } : {}),
		...(params.ruleGroup ? { ruleGroup: params.ruleGroup } : {}),
		...(params.includePlayStats ? { includePlayStats: true } : {}),
		...(params.includeServerPlays ? { includeServerPlays: true } : {})
	};
}

function fetchArtists(
	params: LibraryV3ArtistsParams,
	after: string | null,
	signal?: AbortSignal
): Promise<ArtistPage> {
	return api.v3.GET(
		v3('/api/v3/library/artists', {
			query: artistsQuery(params, after)
		}),
		{ signal }
	);
}

// The long lists by position, for a list drawn whole: one block of rows from
// an offset, read on by the block's `next` like any page, and each list's
// letter index (the first position and count of each letter, in the list's
// order). A random order keeps one shuffle across blocks through `seed`.

type LetterIndex = components['schemas']['LetterIndex'];

const seedQuery = (params: { seed?: number }) =>
	params.seed !== undefined ? { seed: params.seed } : {};

function lettersParams<P extends { limit: number; seed?: number }>(
	params: P
): LibraryV3LettersParams<P> {
	const { limit: _limit, seed: _seed, ...rest } = params;
	return rest;
}

/** The rows of the album list from `offset`, `params.limit` of them. */
export const libraryAlbumBlockQueryOptions = (
	forUser: LibraryV3UserId,
	params: LibraryV3AlbumsParams,
	offset: number
) =>
	queryOptions({
		queryKey: LibraryQueryKeyFactory.catalog.albumBlock(forUser, params, offset),
		queryFn: ({ signal }) =>
			api.v3.GET(
				v3('/api/v3/library/albums', {
					query: { ...albumsQuery(params, null), offset, ...seedQuery(params) }
				}),
				{ signal }
			)
	});

/**
 * The album list's blocks at `getOffsets()`. Only the top one is saved
 * to the browser, and it stays on screen while another search or order loads.
 */
export const getLibraryAlbumBlocksQuery = (
	getParams: Getter<LibraryV3AlbumsParams>,
	getOffsets: Getter<number[]>
) =>
	createQueries(() => {
		const params = getParams();
		return {
			queries: getOffsets().map((offset) => ({
				...libraryAlbumBlockQueryOptions(userId(), params, offset),
				...(offset === 0
					? { ...(params.ruleGroup ? {} : { meta: PERSIST }), placeholderData: keepPreviousData }
					: {})
			}))
		};
	});

/** The rows of the artist list from `offset`; build `params` with `libraryArtistParams`. */
export const libraryArtistBlockQueryOptions = (
	forUser: LibraryV3UserId,
	params: LibraryV3ArtistsParams,
	offset: number
) =>
	queryOptions({
		queryKey: LibraryQueryKeyFactory.catalog.artistBlock(forUser, params, offset),
		queryFn: ({ signal }) =>
			api.v3.GET(
				v3('/api/v3/library/artists', {
					query: { ...artistsQuery(params, null), offset }
				}),
				{ signal }
			)
	});

/**
 * The artist list's blocks at `getOffsets()`. Only the top one is saved
 * to the browser, and it stays on screen while another search or order loads.
 */
export const getLibraryArtistBlocksQuery = (
	getParams: Getter<LibraryV3ArtistsParams>,
	getOffsets: Getter<number[]>
) =>
	createQueries(() => {
		const params = getParams();
		return {
			queries: getOffsets().map((offset) => ({
				...libraryArtistBlockQueryOptions(userId(), params, offset),
				...(offset === 0
					? { ...(params.ruleGroup ? {} : { meta: PERSIST }), placeholderData: keepPreviousData }
					: {})
			}))
		};
	});

/** The rows of the track list from `offset`, `params.limit` of them. */
export const libraryTrackBlockQueryOptions = (
	forUser: LibraryV3UserId,
	params: LibraryV3TracksParams,
	offset: number
) =>
	queryOptions({
		queryKey: LibraryQueryKeyFactory.catalog.trackBlock(forUser, params, offset),
		queryFn: ({ signal }) => fetchLibraryTracksAt(params, offset, signal)
	});

/**
 * The track list's blocks at `getOffsets()`. Only the top one is saved
 * to the browser, and it stays on screen while another search or order loads.
 */
export const getLibraryTrackBlocksQuery = (
	getParams: Getter<LibraryV3TracksParams>,
	getOffsets: Getter<number[]>
) =>
	createQueries(() => {
		const params = getParams();
		return {
			queries: getOffsets().map((offset) => ({
				...libraryTrackBlockQueryOptions(userId(), params, offset),
				...(offset === 0
					? { ...(params.ruleGroup ? {} : { meta: PERSIST }), placeholderData: keepPreviousData }
					: {})
			}))
		};
	});

/** The album list's letter index for `params`' filters and order. */
export const getLibraryAlbumLettersQuery = (
	getParams: Getter<LibraryV3AlbumsParams>,
	getEnabled: Getter<boolean> = () => true
) =>
	createQuery(() => {
		// The letters route reads no play figures.
		const { includeServerPlays: _serverPlays, ...params } = lettersParams(getParams());
		return queryOptions({
			enabled: getEnabled(),
			...(params.ruleGroup ? {} : { meta: PERSIST }),
			queryKey: LibraryQueryKeyFactory.catalog.albumLetters(userId(), params),
			queryFn: ({ signal }): Promise<LetterIndex> => {
				const { limit: _limit, ...query } = albumsQuery({ ...params, limit: 0 }, null);
				return api.v3.GET(v3('/api/v3/library/albums/letters', { query }), { signal });
			}
		});
	});

/** The artist list's letter index for `params`' scope, filters and order. */
export const getLibraryArtistLettersQuery = (
	getParams: Getter<LibraryV3ArtistsParams>,
	getEnabled: Getter<boolean> = () => true
) =>
	createQuery(() => {
		// The letters route reads no play figures.
		const {
			includePlayStats: _plays,
			includeServerPlays: _serverPlays,
			...params
		} = lettersParams(getParams());
		return queryOptions({
			enabled: getEnabled(),
			...(params.ruleGroup ? {} : { meta: PERSIST }),
			queryKey: LibraryQueryKeyFactory.catalog.artistLetters(userId(), params),
			queryFn: ({ signal }): Promise<LetterIndex> => {
				const { limit: _limit, ...query } = artistsQuery({ ...params, limit: 0 }, null);
				return api.v3.GET(v3('/api/v3/library/artists/letters', { query }), { signal });
			}
		});
	});

/** The track list's letter index for `params`' filters and order. */
export const getLibraryTrackLettersQuery = (
	getParams: Getter<LibraryV3TracksParams>,
	getEnabled: Getter<boolean> = () => true
) =>
	createQuery(() => {
		// The letters route reads no play figures.
		const {
			includePlayStats: _plays,
			includeServerPlays: _serverPlays,
			...params
		} = lettersParams(getParams());
		return queryOptions({
			enabled: getEnabled(),
			...(params.ruleGroup ? {} : { meta: PERSIST }),
			queryKey: LibraryQueryKeyFactory.catalog.trackLetters(userId(), params),
			queryFn: ({ signal }): Promise<LetterIndex> => {
				const { limit: _limit, ...query } = tracksQuery({ ...params, limit: 0 }, null);
				return api.v3.GET(v3('/api/v3/library/tracks/letters', { query }), { signal });
			}
		});
	});

/** Live match count for a draft album rule group, reusing `GET /api/v3/library/albums?limit=1`. */
export const getLibraryAlbumMatchCountQuery = (
	getParams: Getter<LibraryV3AlbumsParams>,
	getEnabled: Getter<boolean> = () => true
) =>
	createQuery(() => {
		const params: LibraryV3AlbumsParams = {
			...getParams(),
			limit: 1,
			sort: undefined,
			order: undefined,
			seed: undefined,
			includeServerPlays: undefined
		};
		return {
			enabled: getEnabled(),
			placeholderData: keepPreviousData,
			queryKey: LibraryQueryKeyFactory.catalog.albumCount(userId(), params),
			queryFn: ({ signal }) =>
				api.v3.GET(v3('/api/v3/library/albums', { query: albumsQuery(params, null) }), { signal })
		};
	});

/** Live match count for a draft artist rule group, reusing `GET /api/v3/library/artists?limit=1`. */
export const getLibraryArtistMatchCountQuery = (
	getParams: Getter<LibraryV3ArtistsParams>,
	getEnabled: Getter<boolean> = () => true
) =>
	createQuery(() => {
		const params: LibraryV3ArtistsParams = {
			...getParams(),
			limit: 1,
			sort: undefined,
			order: undefined,
			includePlayStats: undefined,
			includeServerPlays: undefined
		};
		return {
			enabled: getEnabled(),
			placeholderData: keepPreviousData,
			queryKey: LibraryQueryKeyFactory.catalog.artistCount(userId(), params),
			queryFn: ({ signal }) => fetchArtists(params, null, signal)
		};
	});

/** Live match count for a draft track rule group, reusing `GET /api/v3/library/tracks?limit=1`. */
export const getLibraryTrackMatchCountQuery = (
	getParams: Getter<LibraryV3TracksParams>,
	getEnabled: Getter<boolean> = () => true
) =>
	createQuery(() => {
		const params: LibraryV3TracksParams = {
			...getParams(),
			limit: 1,
			sort: undefined,
			order: undefined,
			seed: undefined,
			includePlayStats: undefined,
			includeServerPlays: undefined
		};
		return {
			enabled: getEnabled(),
			placeholderData: keepPreviousData,
			queryKey: LibraryQueryKeyFactory.catalog.trackCount(userId(), params),
			queryFn: ({ signal }) => fetchLibraryTracks(params, null, signal)
		};
	});

/** Search local library artists for a rule picker. */
export const getLibraryArtistSearchQuery = (
	getTerm: Getter<string>,
	getScope: Getter<components['schemas']['ArtistListScope']> = () => 'all',
	limit = 12
) =>
	createQuery(() => {
		const term = getTerm().trim();
		const scope = getScope();
		return {
			enabled: term.length >= 1,
			placeholderData: keepPreviousData,
			queryKey: LibraryQueryKeyFactory.catalog.artistSearch(userId(), term, scope, limit),
			queryFn: ({ signal }) =>
				fetchArtists({ limit, q: term, scope, sort: 'name', order: 'asc' }, null, signal)
		};
	});

/** Hydrate artist names and art metadata for URL-loaded artist rules. */
export const getLibraryArtistDetailsQuery = (getIds: Getter<string[]>) =>
	createQueries(() => ({
		queries: getIds().map((artistId) => ({
			...getLibraryArtistDetailQueryOptions(userId(), artistId),
			enabled: Boolean(artistId)
		}))
	}));

// separate from the paginated browse query so the hub avoids pulling a full 48-item page for a few thumbnails
const ARTIST_THUMBS_LIMIT = 12;

export const getLibraryArtistThumbsQuery = () =>
	createQuery(() => ({
		meta: PERSIST,
		queryKey: LibraryQueryKeyFactory.catalog.artistThumbs(userId()),
		queryFn: ({ signal }) =>
			fetchArtists({ limit: ARTIST_THUMBS_LIMIT, sort: 'album_count', order: 'desc' }, null, signal)
	}));

const getLibraryStatsQueryOptions = (forUser: LibraryV3UserId) =>
	queryOptions({
		meta: PERSIST,
		queryKey: LibraryQueryKeyFactory.catalog.stats(forUser),
		queryFn: async ({ signal }) => await api.v3.GET(v3('/api/v3/library/stats'), { signal })
	});

export const getLibraryStatsQuery = (getEnabled: Getter<boolean> = () => true) =>
	createQuery(() => ({ ...getLibraryStatsQueryOptions(userId()), enabled: getEnabled() }));

const RECENTLY_ADDED_LIMIT = 20;

export const getLibraryRecentlyAddedQuery = () =>
	createQuery(() => ({
		meta: PERSIST,
		queryKey: LibraryQueryKeyFactory.catalog.recentlyAdded(userId(), RECENTLY_ADDED_LIMIT),
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/library/recently-added', { query: { limit: RECENTLY_ADDED_LIMIT } }), {
				signal
			})
	}));

export const getLibraryAlbumDetailQueryOptions = (forUser: LibraryV3UserId, albumId: string) =>
	queryOptions({
		meta: PERSIST,
		queryKey: LibraryQueryKeyFactory.catalog.albumDetail(forUser, albumId),
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/library/albums/{id}', { path: { id: albumId } }), { signal })
	});

const HAND_BACK_POLL_MS = 5_000;

export const getLibraryAlbumDetailQuery = (getAlbumId: Getter<string>) =>
	createQuery(() => {
		const albumId = getAlbumId();
		return {
			...getLibraryAlbumDetailQueryOptions(userId(), albumId),
			enabled: !!albumId,
			// Read again until the album's turn to be handed back has come.
			refetchInterval: (query: { state: { data?: AlbumDetailView } }) =>
				query.state.data?.management_hold?.handing_back ? HAND_BACK_POLL_MS : false
		};
	});

// Album pages are reachable by local id and by release-group id. Before a
// local album's page moves to its release group's address, its detail is
// stored (and persisted) under its own local id, where the matched page that
// follows reads it.
export const cacheCanonicalLibraryAlbumDetail = (album: AlbumDetailView) =>
	setQueryDataWithPersister<AlbumDetailView>(
		LibraryQueryKeyFactory.catalog.albumDetail(userId(), album.id),
		album
	);

const getLibraryAlbumCopiesQueryOptions = (forUser: LibraryV3UserId, albumId: string) =>
	queryOptions({
		queryKey: LibraryQueryKeyFactory.catalog.albumCopies(forUser, albumId),
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/library/albums/{id}/copies', { path: { id: albumId } }), {
				signal
			})
	});

export const getLibraryAlbumCopiesQuery = (
	getAlbumId: Getter<string>,
	getEnabled: Getter<boolean> = () => true
) =>
	createQuery(() => {
		const albumId = getAlbumId();
		return {
			...getLibraryAlbumCopiesQueryOptions(userId(), albumId),
			enabled: getEnabled() && !!albumId
		};
	});

const ALBUM_TRACKS_PAGE = { limit: 1000 };

export const getLibraryAlbumTracksQuery = (getAlbumId: Getter<string>) =>
	createQuery(() => {
		const albumId = getAlbumId();
		return {
			enabled: !!albumId,
			meta: PERSIST,
			queryKey: LibraryQueryKeyFactory.catalog.albumTracks(userId(), albumId, ALBUM_TRACKS_PAGE),
			queryFn: ({ signal }) =>
				api.v3.GET(
					v3('/api/v3/library/albums/{id}/tracks', {
						path: { id: albumId },
						query: pageQuery(ALBUM_TRACKS_PAGE)
					}),
					{
						signal
					}
				)
		};
	});

// By library or MusicBrainz id. No such artist in the library answers 204,
// read as null and kept like any answer, so a visit asks only once.
export const getLibraryArtistDetailQueryOptions = (forUser: LibraryV3UserId, artistId: string) =>
	queryOptions({
		meta: PERSIST,
		queryKey: LibraryQueryKeyFactory.catalog.artistDetail(forUser, artistId),
		queryFn: async ({ signal }): Promise<ArtistView | null> =>
			(await api.v3.GET(v3('/api/v3/library/artists/{id}', { path: { id: artistId } }), {
				signal
			})) ?? null
	});

export const getLibraryArtistDetailQuery = (getArtistId: Getter<string>) =>
	createQuery(() => {
		const artistId = getArtistId();
		return { ...getLibraryArtistDetailQueryOptions(userId(), artistId), enabled: !!artistId };
	});

export const cacheCanonicalLibraryArtistDetail = (artist: ArtistView) =>
	setQueryDataWithPersister<ArtistView>(
		LibraryQueryKeyFactory.catalog.artistDetail(userId(), artist.id),
		artist
	);

const ARTIST_ALBUMS_PAGE = { limit: 200 };

export const getLibraryArtistAlbumsQuery = (getArtistId: Getter<string>) =>
	createQuery(() => {
		const artistId = getArtistId();
		return {
			enabled: !!artistId,
			meta: PERSIST,
			queryKey: LibraryQueryKeyFactory.catalog.artistAlbums(userId(), artistId, ARTIST_ALBUMS_PAGE),
			queryFn: ({ signal }) =>
				api.v3.GET(
					v3('/api/v3/library/artists/{id}/albums', {
						path: { id: artistId },
						query: cursorQuery(ARTIST_ALBUMS_PAGE)
					}),
					{
						signal
					}
				)
		};
	});

const ARTIST_APPEARANCES_PAGE_SIZE = 20;

interface ArtistAppearancesPage {
	items: { album: AlbumView; tracks: TrackView[] }[];
	total: number;
	total_tracks: number;
	/** The cursor of the page after this one; null on the last page. */
	next: string | null;
}

// v3 lists the albums an artist appears on; the tracks they appear on come
// from the track list filtered by album and artist, one read per album. The
// artist read first turns a MusicBrainz id into the library artist's id,
// which the track filter needs.
async function fetchAppearances(
	id: string,
	after: string | null,
	signal: AbortSignal
): Promise<ArtistAppearancesPage> {
	const artist = await api.v3.GET(v3('/api/v3/library/artists/{id}', { path: { id: id } }), {
		signal
	});
	if (!artist) return { items: [], total: 0, total_tracks: 0, next: null };
	const artistId = artist.id;
	const page = await api.v3.GET(
		v3('/api/v3/library/artists/{id}/appearances', {
			path: { id: artistId },
			query: cursorQuery({ limit: ARTIST_APPEARANCES_PAGE_SIZE, after })
		}),
		{ signal }
	);
	const items = await Promise.all(
		page.items.map(async (album) => {
			const tracks = await api.v3.GET(
				v3('/api/v3/library/tracks', {
					query: tracksQuery(
						{
							limit: 200,
							sort: 'title',
							order: 'asc',
							albumId: album.id,
							artistId
						},
						null
					)
				}),
				{ signal }
			);
			return { album, tracks: tracks.items };
		})
	);
	return {
		items,
		total: page.total,
		total_tracks: items.reduce((sum, item) => sum + item.tracks.length, 0),
		next: page.next ?? null
	};
}

export const getLibraryArtistAppearancesQuery = (getArtistId: Getter<string>) =>
	createInfiniteQuery(() => {
		const artistId = getArtistId();
		return {
			enabled: !!artistId,
			meta: PERSIST,
			queryKey: LibraryQueryKeyFactory.catalog.artistAppearances(userId(), artistId, {
				limit: ARTIST_APPEARANCES_PAGE_SIZE
			}),
			initialPageParam: null as string | null,
			queryFn: ({ pageParam, signal }) => fetchAppearances(artistId, pageParam, signal),
			getNextPageParam: (lastPage: ArtistAppearancesPage) => lastPage.next ?? undefined
		};
	});

// schedule route is admin-gated; pass `enabled` to keep it off for non-admins
export const getLibraryScanScheduleQuery = (enabled: () => boolean = () => true) =>
	createQuery(() => ({
		enabled: enabled(),
		queryKey: LibraryQueryKeyFactory.scanSchedule(),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/settings/library/schedule'), { signal })
	}));

// What the library holds for one album, by MusicBrainz id or local id, with
// each held track's quality tier against the upgrade cutoff.
export const getLibraryAlbumStatusQueryOptions = (mbid: string) =>
	queryOptions({
		queryKey: LibraryQueryKeyFactory.album(authStore.user?.id, mbid),
		queryFn: ({ signal }): Promise<LibraryAlbumStatus> =>
			api.v3.GET(v3('/api/v3/library/albums/{id}/status', { path: { id: mbid } }), {
				signal
			})
	});

export const getLibraryAlbumStatusQuery = (getMbid: Getter<string>) =>
	createQuery(() => getLibraryAlbumStatusQueryOptions(getMbid()));

interface LibrarySearchResults {
	albums: AlbumView[];
	artists: ArtistView[];
	tracks: TrackView[];
}

const LIBRARY_SEARCH_LIMIT = 6;

// fans out to album/artist/track endpoints in parallel since there's no combined endpoint; keepPreviousData avoids flashing empty mid-flight
export const getLibrarySearchQuery = (getTerm: Getter<string>) =>
	createQuery(() => {
		const term = getTerm().trim();
		return {
			enabled: term.length >= 2,
			placeholderData: keepPreviousData,
			queryKey: LibraryQueryKeyFactory.catalog.search(userId(), term),
			queryFn: async ({ signal }): Promise<LibrarySearchResults> => {
				const page = { limit: LIBRARY_SEARCH_LIMIT, q: term } as const;
				const [albums, artists, tracks] = await Promise.all([
					api.v3.GET(
						v3('/api/v3/library/albums', {
							query: albumsQuery({ ...page, sort: 'date_added', order: 'desc' }, null)
						}),
						{
							signal
						}
					),
					api.v3.GET(
						v3('/api/v3/library/artists', {
							query: artistsQuery({ ...page, sort: 'name', order: 'asc' }, null)
						}),
						{
							signal
						}
					),
					api.v3.GET(
						v3('/api/v3/library/tracks', {
							query: tracksQuery({ ...page, sort: 'date_added', order: 'desc' }, null)
						}),
						{
							signal
						}
					)
				]);
				return {
					albums: albums.items,
					artists: artists.items,
					tracks: tracks.items
				};
			}
		};
	});

export type AlbumSearchResult = {
	albums: Album[];
	/** MusicBrainz health: a failed or timed-out search answers only the library's own albums, with this status. */
	status: SearchRemoteStatus;
};

// MusicBrainz album search, used to match dropped files to a release group.
// Only rows with a real release-group MBID are offered.
export const getAlbumSearchQuery = (getTerm: Getter<string>) =>
	createQuery(() => {
		const term = getTerm().trim();
		return {
			enabled: term.length >= 2,
			queryKey: LibraryQueryKeyFactory.catalog.albumSearch(userId(), term),
			queryFn: async ({ signal }): Promise<AlbumSearchResult> => {
				const data = await api.v3.GET(
					v3('/api/v3/search/{bucket}', {
						path: { bucket: 'albums' },
						query: { q: term.trim(), limit: 20, offset: 0 }
					}),
					{
						signal
					}
				);
				return { albums: toMusicBrainzAlbums(data.results), status: data.status };
			}
		};
	});

export type ResolveTracksItem = NonNullable<
	V3Body<'/api/v3/library/resolve-tracks', 'post'>['items']
>[number];

/** The playable copy of each listed track, where the library or a source has one. */
export const getResolvedTracksQuery = (getItems: Getter<ResolveTracksItem[]>) =>
	createQuery(() => {
		const items = getItems();
		return {
			enabled: items.length > 0,
			queryKey: LibraryQueryKeyFactory.catalog.resolvedTracks(authStore.user?.id, items),
			queryFn: ({ signal }: { signal: AbortSignal }) =>
				api.v3.POST(v3('/api/v3/library/resolve-tracks'), { items }, { signal })
		};
	});
