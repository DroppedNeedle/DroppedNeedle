import { remoteQuery } from '$lib/queries/remotes/params';
import { v3 } from '$lib/api/v3/endpoint';
import { createInfiniteQuery, createQuery } from '@tanstack/svelte-query';
import type { Getter } from 'runed';

import { api } from '$lib/api/client';
import { ApiError } from '$lib/api/errors';
import { authStore } from '$lib/stores/authStore.svelte';

import {
	type RemoteAlbumParams,
	type RemoteArtistParams,
	type RemoteMixParams,
	type RemotePageParams,
	type RemoteRandomParams,
	type RemoteTrackParams
} from '$lib/queries/remotes/params';
import { queryClient } from '$lib/queries/QueryClient';
import { readNow } from '$lib/queries/readNow';
import { RemoteQueryKeyFactory } from './RemoteQueryKeyFactory';
import type { RemoteAlbumPage, RemoteFolders, RemoteSource, RemoteTrack } from './types';
import { PERSIST, type CacheMeta } from '$lib/queries/persistedCache';
import { STALE_LIVE } from '$lib/queries/staleTime';
import { applyEffects, remoteSourceChanged } from '$lib/queries/effects';

type Source = Getter<RemoteSource>;
type Enabled = Getter<boolean>;

const userId = () => authStore.user?.id;
const authed = (getEnabled: Enabled) => getEnabled() && !!userId();

// Each call site passes its own load closure so the typed client infers
// the response from that call's registry URL; reads shared with the screens
// are called directly.
function query<T>(
	build: () => {
		key: readonly unknown[];
		load: (signal: AbortSignal) => Promise<T>;
		getEnabled: Enabled;
		extraGate?: boolean;
		meta?: CacheMeta;
		staleTime?: number;
	}
) {
	return createQuery(() => {
		const { key, load, getEnabled, extraGate = true, meta, staleTime } = build();
		return {
			queryKey: key,
			meta,
			...(staleTime !== undefined ? { staleTime } : {}),
			queryFn: ({ signal }: { signal: AbortSignal }) => load(signal),
			enabled: authed(getEnabled) && extraGate
		};
	});
}

export const getRemoteHubQuery = (getSource: Source, getEnabled: Enabled = () => true) =>
	query(() => ({
		meta: PERSIST,
		key: RemoteQueryKeyFactory.hub(userId(), getSource()),
		load: (signal: AbortSignal) =>
			api.v3.GET(v3('/api/v3/remotes/{source}/hub', { path: { source: getSource() } }), { signal }),
		getEnabled
	}));

export const getRemoteConnectionQuery = (getSource: Source, getEnabled: Enabled = () => true) =>
	query(() => ({
		key: RemoteQueryKeyFactory.connection(userId(), getSource()),
		load: (signal: AbortSignal) =>
			api.v3.GET(v3('/api/v3/remotes/{source}/connection', { path: { source: getSource() } }), {
				signal
			}),
		getEnabled
	}));

// The same status with the caller's own link tried on the server, for
// Profile's row alone: it waits on the media server, so the row draws from
// the plain status first.
export const getRemoteCheckedConnectionQuery = (getSource: Source, getEnabled: Enabled) =>
	query(() => ({
		key: RemoteQueryKeyFactory.checkedConnection(userId(), getSource()),
		load: (signal: AbortSignal) =>
			api.v3.GET(
				v3('/api/v3/remotes/{source}/connection', {
					path: { source: getSource() },
					query: { check: true }
				}),
				{ signal }
			),
		getEnabled
	}));

export const getRemoteArtistIndexQuery = (getSource: Source, getEnabled: Enabled = () => true) =>
	query(() => ({
		meta: PERSIST,
		key: RemoteQueryKeyFactory.artistIndex(userId(), getSource()),
		load: (signal: AbortSignal) =>
			api.v3.GET(v3('/api/v3/remotes/{source}/artists/index', { path: { source: getSource() } }), {
				signal
			}),
		getEnabled
	}));

export const getRemoteFavoritesQuery = (getSource: Source, getEnabled: Enabled = () => true) =>
	query(() => ({
		meta: PERSIST,
		key: RemoteQueryKeyFactory.favorites(userId(), getSource()),
		load: (signal: AbortSignal) =>
			api.v3.GET(v3('/api/v3/remotes/{source}/favorites', { path: { source: getSource() } }), {
				signal
			}),
		getEnabled
	}));

export const getRemoteHistoryQuery = (
	getSource: Source,
	getParams: Getter<RemotePageParams> = () => ({}),
	getEnabled: Enabled = () => true
) =>
	query(() => ({
		key: RemoteQueryKeyFactory.history(userId(), getSource(), getParams()),
		load: (signal: AbortSignal) =>
			api.v3.GET(
				v3('/api/v3/remotes/{source}/history', {
					path: { source: getSource() },
					query: remoteQuery(getParams())
				}),
				{ signal }
			),
		getEnabled
	}));

export const getRemoteStatsQuery = (getSource: Source, getEnabled: Enabled = () => true) =>
	query(() => ({
		key: RemoteQueryKeyFactory.stats(userId(), getSource()),
		load: (signal: AbortSignal) =>
			api.v3.GET(v3('/api/v3/remotes/{source}/stats', { path: { source: getSource() } }), {
				signal
			}),
		getEnabled
	}));

export const getRemoteInfoArtistQuery = (
	getSource: Source,
	getId: Getter<string>,
	getEnabled: Enabled = () => true
) =>
	query(() => ({
		meta: PERSIST,
		key: RemoteQueryKeyFactory.infoArtist(userId(), getSource(), getId()),
		load: (signal: AbortSignal) =>
			api.v3.GET(
				v3('/api/v3/remotes/{source}/info/artists/{id}', {
					path: { source: getSource(), id: getId() }
				}),
				{ signal }
			),
		getEnabled,
		extraGate: getId().length > 0
	}));

export const getRemoteMixQuery = (
	getSource: Source,
	getId: Getter<string>,
	getParams: Getter<RemoteMixParams> = () => ({}),
	getEnabled: Enabled = () => true
) =>
	query(() => ({
		key: RemoteQueryKeyFactory.mix(userId(), getSource(), getId(), getParams()),
		load: (signal: AbortSignal) =>
			api.v3.GET(
				v3('/api/v3/remotes/{source}/mix/{id}', {
					path: { source: getSource(), id: getId() },
					query: remoteQuery(getParams())
				}),
				{ signal }
			),
		getEnabled,
		extraGate: getId().length > 0
	}));

export const getRemoteSimilarQuery = (
	getSource: Source,
	getId: Getter<string>,
	getParams: Getter<RemotePageParams> = () => ({}),
	getEnabled: Enabled = () => true
) =>
	query(() => ({
		key: RemoteQueryKeyFactory.similar(userId(), getSource(), getId(), getParams()),
		load: (signal: AbortSignal) =>
			api.v3.GET(
				v3('/api/v3/remotes/{source}/similar/{id}', {
					path: { source: getSource(), id: getId() },
					query: remoteQuery(getParams())
				}),
				{ signal }
			),
		getEnabled,
		extraGate: getId().length > 0
	}));

export const getRemoteTopQuery = (
	getSource: Source,
	getArtist: Getter<string>,
	getLimit: Getter<number | undefined> = () => undefined,
	getEnabled: Enabled = () => true
) =>
	query(() => ({
		key: RemoteQueryKeyFactory.top(userId(), getSource(), getArtist(), getLimit()),
		load: (signal: AbortSignal) =>
			api.v3.GET(
				v3('/api/v3/remotes/{source}/top/{artist}', {
					path: { source: getSource(), artist: getArtist() },
					query: remoteQuery({ limit: getLimit() })
				}),
				{ signal }
			),
		getEnabled,
		extraGate: getArtist().length > 0
	}));

export const getRemoteRandomQuery = (
	getSource: Source,
	getParams: Getter<RemoteRandomParams> = () => ({}),
	getEnabled: Enabled = () => true
) =>
	query(() => ({
		key: RemoteQueryKeyFactory.random(userId(), getSource(), getParams()),
		load: (signal: AbortSignal) =>
			api.v3.GET(
				v3('/api/v3/remotes/{source}/random', {
					path: { source: getSource() },
					query: remoteQuery(getParams())
				}),
				{ signal }
			),
		getEnabled
	}));

export const getRemoteDiscoveryQuery = (
	getSource: Source,
	getCount: Getter<number | undefined> = () => undefined,
	getEnabled: Enabled = () => true
) =>
	query(() => ({
		key: RemoteQueryKeyFactory.discovery(userId(), getSource(), getCount()),
		load: (signal: AbortSignal) =>
			api.v3.GET(
				v3('/api/v3/remotes/{source}/discovery', {
					path: { source: getSource() },
					query: remoteQuery({ count: getCount() })
				}),
				{ signal }
			),
		getEnabled
	}));

export const getRemoteFoldersQuery = (getEnabled: Enabled = () => true) =>
	query(() => ({
		key: RemoteQueryKeyFactory.folders(userId()),
		load: (signal: AbortSignal) => api.v3.GET(v3('/api/v3/remotes/navidrome/folders'), { signal }),
		getEnabled
	}));

export const getRemoteRecentQuery = (getSource: Source, getEnabled: Enabled = () => true) =>
	query(() => ({
		key: RemoteQueryKeyFactory.recent(userId(), getSource()),
		load: (signal: AbortSignal) =>
			api.v3.GET(
				v3('/api/v3/remotes/{source}/recent', {
					path: { source: getSource() },
					query: remoteQuery({})
				}),
				{ signal }
			),
		getEnabled
	}));

export const getRemoteGenresQuery = (getSource: Source, getEnabled: Enabled = () => true) =>
	query(() => ({
		meta: PERSIST,
		key: RemoteQueryKeyFactory.genres(userId(), getSource()),
		load: (signal: AbortSignal) =>
			api.v3.GET(v3('/api/v3/remotes/{source}/genres', { path: { source: getSource() } }), {
				signal
			}),
		getEnabled
	}));

export const getRemoteMoodsQuery = (getSource: Source, getEnabled: Enabled = () => true) =>
	query(() => ({
		meta: PERSIST,
		key: RemoteQueryKeyFactory.moods(userId(), getSource()),
		load: (signal: AbortSignal) =>
			api.v3.GET(v3('/api/v3/remotes/{source}/moods', { path: { source: getSource() } }), {
				signal
			}),
		getEnabled
	}));

export const getRemoteFiltersQuery = (getSource: Source, getEnabled: Enabled = () => true) =>
	query(() => ({
		key: RemoteQueryKeyFactory.filters(userId(), getSource()),
		load: (signal: AbortSignal) =>
			api.v3.GET(v3('/api/v3/remotes/{source}/filters', { path: { source: getSource() } }), {
				signal
			}),
		getEnabled
	}));

export const getRemoteAnalyticsQuery = (getSource: Source, getEnabled: Enabled = () => true) =>
	query(() => ({
		key: RemoteQueryKeyFactory.analytics(userId(), getSource()),
		load: (signal: AbortSignal) =>
			api.v3.GET(v3('/api/v3/remotes/{source}/analytics', { path: { source: getSource() } }), {
				signal
			}),
		getEnabled
	}));

/** One page of a server's artists. */
export const getRemoteArtistsQuery = (
	getSource: Source,
	getParams: Getter<RemoteArtistParams>,
	getEnabled: Enabled = () => true
) =>
	query(() => ({
		meta: PERSIST,
		key: RemoteQueryKeyFactory.artists(userId(), getSource(), getParams()),
		load: (signal: AbortSignal) =>
			api.v3.GET(
				v3('/api/v3/remotes/{source}/artists', {
					path: { source: getSource() },
					query: remoteQuery(getParams())
				}),
				{ signal }
			),
		getEnabled
	}));

/** One page of a server's tracks. */
export const getRemoteTracksQuery = (
	getSource: Source,
	getParams: Getter<RemoteTrackParams>,
	getEnabled: Enabled = () => true
) =>
	query(() => ({
		meta: PERSIST,
		key: RemoteQueryKeyFactory.tracks(userId(), getSource(), getParams()),
		load: (signal: AbortSignal) =>
			api.v3.GET(
				v3('/api/v3/remotes/{source}/tracks', {
					path: { source: getSource() },
					query: remoteQuery(getParams())
				}),
				{ signal }
			),
		getEnabled
	}));

const REMOTE_ALBUMS_PAGE_SIZE = 48;

/**
 * A server's albums a page at a time. A search answers in one page from the
 * server's search, which takes no sort or filter.
 */
export const getRemoteAlbumsInfiniteQuery = (
	getSource: Source,
	getParams: Getter<RemoteAlbumParams>,
	getSearch: Getter<string>
) =>
	createInfiniteQuery(() => {
		const source = getSource();
		const params = getParams();
		const search = getSearch().trim();
		return {
			meta: PERSIST,
			queryKey: RemoteQueryKeyFactory.albums(userId(), source, params, search),
			initialPageParam: 0,
			queryFn: async ({
				pageParam,
				signal
			}: {
				pageParam: number;
				signal: AbortSignal;
			}): Promise<RemoteAlbumPage> => {
				if (search) {
					const found = await api.v3.GET(
						v3('/api/v3/remotes/{source}/search', {
							path: { source },
							query: remoteQuery({ q: search })
						}),
						{
							signal
						}
					);
					return { items: found.albums, total: found.albums.length, limit: 0, offset: 0 };
				}
				return api.v3.GET(
					v3('/api/v3/remotes/{source}/albums', {
						path: { source },
						query: remoteQuery({ ...params, limit: REMOTE_ALBUMS_PAGE_SIZE, offset: pageParam })
					}),
					{ signal }
				);
			},
			getNextPageParam: (last: RemoteAlbumPage, pages: RemoteAlbumPage[]) => {
				const loaded = pages.reduce((n, page) => n + page.items.length, 0);
				return last.items.length > 0 && loaded < last.total ? loaded : undefined;
			},
			enabled: !!userId()
		};
	});

/** One album's tracks, read fresh on mount and cancelled on close or album switch. */
export const getRemoteAlbumTracksQuery = (
	getSource: Source,
	getId: Getter<string>,
	getEnabled: Enabled = () => true
) =>
	query(() => ({
		staleTime: STALE_LIVE,
		key: RemoteQueryKeyFactory.albumTracks(userId(), getSource(), getId()),
		load: (signal: AbortSignal) =>
			api.v3.GET(
				v3('/api/v3/remotes/{source}/albums/{id}/tracks', {
					path: { source: getSource(), id: getId() }
				}),
				{ signal }
			),
		getEnabled,
		extraGate: getId().length > 0
	}));

/** An album's tracks, for playing or queueing it from a list. */
export const fetchRemoteAlbumTracks = (source: RemoteSource, id: string) =>
	queryClient.fetchQuery({
		queryKey: RemoteQueryKeyFactory.albumTracks(userId(), source, id),
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/remotes/{source}/albums/{id}/tracks', { path: { source, id } }), {
				signal
			})
	});

/** A further page of tracks, for playing a whole list in the background. */
export const fetchRemoteTracksPage = (
	source: RemoteSource,
	params: RemoteTrackParams,
	signal: AbortSignal
) =>
	queryClient.fetchQuery({
		queryKey: RemoteQueryKeyFactory.tracks(userId(), source, params),
		queryFn: ({ signal: querySignal }) =>
			api.v3.GET(
				v3('/api/v3/remotes/{source}/tracks', { path: { source }, query: remoteQuery(params) }),
				{ signal: AbortSignal.any([signal, querySignal]) }
			)
	});

/**
 * Tracks of the chosen genres. A server that browses one genre at a time
 * reads only the first.
 */
export async function fetchRemoteGenreSongs(
	source: RemoteSource,
	genres: string[],
	multi: boolean,
	params: RemotePageParams,
	signal?: AbortSignal
): Promise<RemoteTrack[]> {
	const chosen = multi ? genres : genres.slice(0, 1);
	if (chosen.length === 0) return [];
	if (signal?.aborted) {
		throw new DOMException('The request was cancelled', 'AbortError');
	}
	const queryKey = RemoteQueryKeyFactory.genreSongs(userId(), source, chosen, params);
	const onAbort = () => {
		void queryClient.cancelQueries({ queryKey, exact: true });
	};
	signal?.addEventListener('abort', onAbort, { once: true });
	try {
		const page = await queryClient.fetchQuery({
			queryKey,
			queryFn: ({ signal: querySignal }) =>
				api.v3.GET(
					multi
						? v3('/api/v3/remotes/{source}/genres/songs', {
								path: { source },
								query: remoteQuery({ genres: chosen.join(','), ...params })
							})
						: v3('/api/v3/remotes/{source}/genres/songs', {
								path: { source },
								query: remoteQuery({ genre: chosen[0], ...params })
							}),
					{ signal: signal ? AbortSignal.any([signal, querySignal]) : querySignal }
				)
		});
		return page.items;
	} finally {
		signal?.removeEventListener('abort', onAbort);
	}
}

/** The error's code from the server, or `fallback` when it has none. */
export function remoteErrorCode(error: unknown, fallback: string): string {
	return error instanceof ApiError ? error.code || fallback : fallback;
}

/**
 * The Navidrome folder choice as last read, for keys that must change with
 * it; 'unresolved' until the folders have been read in this session.
 */
export function navidromeFolderScope(userId: string | null | undefined): string {
	const folders = queryClient.getQueryData<RemoteFolders>(RemoteQueryKeyFactory.folders(userId));
	return folders ? `${folders.mode}:${[...folders.folder_ids].sort().join(',')}` : 'unresolved';
}

/** Reloads everything shown for one server, for a page's refresh button. */
export const refreshRemoteSource = (source: RemoteSource) =>
	applyEffects(remoteSourceChanged(userId(), source));

/** A mix seeded from one item, for the play button that starts it. */
export const fetchRemoteMix = (source: RemoteSource, id: string, params: RemoteMixParams) =>
	readNow(RemoteQueryKeyFactory.mix(userId(), source, id, params), (signal) =>
		api.v3.GET(
			v3('/api/v3/remotes/{source}/mix/{id}', {
				path: { source, id },
				query: remoteQuery(params)
			}),
			{ signal }
		)
	);

/** An album's notes and links, for its inline info panel. */
export const getRemoteAlbumInfoQuery = (
	getSource: Source,
	getId: Getter<string>,
	getEnabled: Enabled = () => true
) =>
	query(() => ({
		meta: PERSIST,
		key: RemoteQueryKeyFactory.infoAlbum(userId(), getSource(), getId()),
		load: (signal: AbortSignal) =>
			api.v3.GET(
				v3('/api/v3/remotes/{source}/info/albums/{id}', {
					path: { source: getSource(), id: getId() }
				}),
				{ signal }
			),
		getEnabled,
		extraGate: getId().length > 0
	}));

/** One album's tracks, read fresh past the cache (e.g. Play All on an album tile). */
export const readRemoteAlbumTracks = (source: RemoteSource, id: string, signal?: AbortSignal) =>
	api.v3.GET(v3('/api/v3/remotes/{source}/albums/{id}/tracks', { path: { source, id } }), {
		signal
	});
