import { v3 } from '$lib/api/v3/endpoint';
import { STALE_SLOW } from '$lib/queries/staleTime';
import { createInfiniteQuery, createQuery, queryOptions } from '@tanstack/svelte-query';
import type { Getter } from 'runed';
import { ArtistQueryKeyFactory } from './ArtistQueryKeyFactory';
import { api } from '$lib/api/client';
import type { components } from '$lib/api/v3/openapi';
import type { ArtistReleases, ReleaseGroup } from '$lib/features/album/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { applyEffects, artistChanged } from '$lib/queries/effects';
import { readNow } from '$lib/queries/readNow';
import { toArtistInfoBasic, toArtistReleases } from '$lib/features/album/queries/catalogAdapters';
import { PERSIST_PROVIDER, PROVIDER } from '$lib/queries/persistedCache';
import { mergeArtistReleasePages } from './artistReleasePages';

type ListenSource = components['schemas']['ListenSource'];

const getBasicArtistQueryOptions = (userId: string | undefined, artistId: string) =>
	queryOptions({
		staleTime: STALE_SLOW,
		meta: PERSIST_PROVIDER,
		queryKey: ArtistQueryKeyFactory.basic(userId, artistId),
		queryFn: async ({ signal }) => {
			return toArtistInfoBasic(
				await api.v3.GET(v3('/api/v3/artists/{artist_mbid}', { path: { artist_mbid: artistId } }), {
					signal
				})
			);
		}
	});

export const getBasicArtistQuery = (
	getArtistId: Getter<string>,
	getEnabled: Getter<boolean> = () => true
) =>
	createQuery(() => {
		const artistId = getArtistId();
		return {
			...getBasicArtistQueryOptions(authStore.user?.id, artistId),
			enabled: getEnabled() && Boolean(artistId)
		};
	});

const getExtendedArtistQueryOptions = (artistId: string) =>
	queryOptions({
		staleTime: STALE_SLOW,
		meta: PERSIST_PROVIDER,
		queryKey: ArtistQueryKeyFactory.extended(artistId),
		queryFn: ({ signal }) =>
			api.v3.GET(
				v3('/api/v3/artists/{artist_mbid}/extended', { path: { artist_mbid: artistId } }),
				{ signal }
			)
	});

export const getExtendedArtistQuery = (getArtistId: Getter<string>) =>
	createQuery(() => getExtendedArtistQueryOptions(getArtistId()));

export const getSimilarArtistsQuery = (
	getParams: Getter<{ artistId: string; source?: ListenSource; enabled?: boolean }>
) =>
	createQuery(() => {
		const { artistId, source = 'listenbrainz', enabled = true } = getParams();
		return {
			enabled,
			staleTime: STALE_SLOW,
			meta: PERSIST_PROVIDER,
			queryKey: ArtistQueryKeyFactory.similarArtists(authStore.user?.id, artistId, source),
			queryFn: ({ signal }) =>
				api.v3.GET(
					v3('/api/v3/artists/{artist_mbid}/similar', {
						path: { artist_mbid: artistId },
						query: { count: 15, source }
					}),
					{
						signal
					}
				)
		};
	});

export const getArtistTopAlbumsQuery = (
	getParams: Getter<{ artistId: string; source?: ListenSource; enabled?: boolean }>
) =>
	createQuery(() => {
		const { artistId, source = 'listenbrainz', enabled = true } = getParams();
		return {
			enabled,
			staleTime: STALE_SLOW,
			meta: PERSIST_PROVIDER,
			queryKey: ArtistQueryKeyFactory.topAlbums(authStore.user?.id, artistId, source),
			queryFn: ({ signal }) =>
				api.v3.GET(
					v3('/api/v3/artists/{artist_mbid}/top-albums', {
						path: { artist_mbid: artistId },
						query: { count: 10, source }
					}),
					{
						signal
					}
				)
		};
	});

export const getArtistTopSongsQuery = (
	getParams: Getter<{ artistId: string; source?: ListenSource; enabled?: boolean }>
) =>
	createQuery(() => {
		const { artistId, source = 'listenbrainz', enabled = true } = getParams();
		return {
			enabled,
			staleTime: STALE_SLOW,
			meta: PERSIST_PROVIDER,
			queryKey: ArtistQueryKeyFactory.topSongs(authStore.user?.id, artistId, source),
			queryFn: ({ signal }) =>
				api.v3.GET(
					v3('/api/v3/artists/{artist_mbid}/top-songs', {
						path: { artist_mbid: artistId },
						query: { count: 10, source }
					}),
					{
						signal
					}
				)
		};
	});

// Every release group of the discography the library holds, whatever its
// type: the library part of the page files owned albums by it. Not
// persisted, so a newly held album gets its type on the next visit.
export const getArtistOwnedReleasesQuery = (getArtistId: Getter<string>) =>
	createQuery(() => {
		const artistId = getArtistId();
		return {
			meta: PROVIDER,
			enabled: !!artistId,
			queryKey: ArtistQueryKeyFactory.ownedReleases(authStore.user?.id, artistId),
			queryFn: ({ signal }) =>
				api.v3.GET(
					v3('/api/v3/artists/{artist_mbid}/owned-releases', { path: { artist_mbid: artistId } }),
					{ signal }
				)
		};
	});

const BATCH_SIZE = 50;

// While the backend walker completes a large catalog, page 1 arrives partial
// (warming=true, source_total_count=null). Poll page 0 until any response reports
// warming false/absent, then stop. Payloads without the flag never poll.
const WARMING_POLL_INTERVAL_MS = 2_000;
const MAX_WARMING_POLLS = 30;

export const getArtistReleasesInfiniteQuery = (getArtistId: Getter<string>) =>
	createInfiniteQuery(() => {
		// Per-query-instance budget (not module scope): a new mount or
		// artist key restarts the count; caps a stuck-warming backend at
		// ~60 s of polling per mount.
		let warmingPolls = 0;
		let lastKey: string | null = null;
		return {
			staleTime: STALE_SLOW,
			meta: PERSIST_PROVIDER,
			queryKey: ArtistQueryKeyFactory.releases(authStore.user?.id, getArtistId()),
			initialPageParam: 0,
			queryFn: async ({ pageParam = 0, signal }) => {
				const response = toArtistReleases(
					await api.v3.GET(
						v3('/api/v3/artists/{artist_mbid}/releases', {
							path: { artist_mbid: getArtistId() },
							query: { offset: pageParam, limit: BATCH_SIZE }
						}),
						{
							signal
						}
					)
				);
				return response;
			},
			getNextPageParam: (lastPage) => {
				if (!lastPage.has_more) {
					return undefined;
				}
				if (lastPage.next_offset != null) {
					return lastPage.next_offset;
				}
				return undefined;
			},
			refetchInterval: (query: { state: { data?: { pages?: Array<{ warming?: boolean }> } } }) => {
				const artistId = getArtistId();
				if (artistId !== lastKey) {
					lastKey = artistId;
					warmingPolls = 0;
				}
				if (query.state.data?.pages?.[0]?.warming === true) {
					warmingPolls += 1;
					return warmingPolls > MAX_WARMING_POLLS ? false : WARMING_POLL_INTERVAL_MS;
				}
				warmingPolls = 0;
				return false;
			}
		};
	});

/** Reads one artist's header again. */
export const refreshArtist = (artistId: string) =>
	applyEffects(artistChanged(authStore.user?.id, artistId));

type ArtistReleasesInfiniteQuery = ReturnType<typeof getArtistReleasesInfiniteQuery>;

export const updateArtistReleaseInCache = (
	artistId: string,
	updatedData: Partial<ReleaseGroup> & Pick<ReleaseGroup, 'id'>
) => {
	const queryKey = ArtistQueryKeyFactory.releases(authStore.user?.id, artistId);
	return setQueryDataWithPersister(queryKey, (prevData: ArtistReleasesInfiniteQuery['data']) => {
		if (!prevData) return prevData;
		const updatedPages = prevData.pages.map((page) => {
			const updateRelease = (originalRelease: ReleaseGroup) => {
				if (originalRelease.id === updatedData.id) {
					return { ...originalRelease, ...updatedData };
				}
				return originalRelease;
			};

			return {
				...page,
				albums: page.albums.map(updateRelease),
				singles: page.singles.map(updateRelease),
				eps: page.eps.map(updateRelease)
			};
		});
		return { ...prevData, pages: updatedPages };
	});
};

const DISCOGRAPHY_PAGE_LIMIT = 200;
const DISCOGRAPHY_MAX_PAGES = 50;

/** An artist's full discography, paginated in 200-item slices for bulk download. */
export const fetchArtistDiscography = (artistMbid: string) =>
	readNow(
		[...ArtistQueryKeyFactory.releases(authStore.user?.id, artistMbid), 'all'],
		async (signal) => {
			const pages: ArtistReleases[] = [];
			let offset = 0;
			for (let pageIndex = 0; pageIndex < DISCOGRAPHY_MAX_PAGES; pageIndex += 1) {
				if (signal?.aborted) break;
				const page = toArtistReleases(
					await api.v3.GET(
						v3('/api/v3/artists/{artist_mbid}/releases', {
							path: { artist_mbid: artistMbid },
							query: { offset, limit: DISCOGRAPHY_PAGE_LIMIT }
						}),
						{ signal }
					)
				);
				pages.push(page);
				if (!page.has_more || page.next_offset == null || page.next_offset <= offset) {
					break;
				}
				offset = page.next_offset;
			}
			const merged = mergeArtistReleasePages(pages);
			return {
				...merged,
				warming: pages[0]?.warming ?? false,
				source_total_count: pages[0]?.source_total_count ?? null
			};
		}
	);
