import { v3 } from '$lib/api/v3/endpoint';
import { api } from '$lib/api/client';
import { createQuery } from '@tanstack/svelte-query';
import { authStore } from '$lib/stores/authStore.svelte';
import { STALE_SLOW } from '$lib/queries/staleTime';
import { FollowQueryKeyFactory } from './FollowQueryKeyFactory';
import { toFollowStatus, toFollowedArtist, toNewRelease } from './FollowAdapters';
import type { NewReleasesResponse } from './types';

type Getter<T> = () => T;

export const getFollowStatusQuery = (
	getMbid: Getter<string>,
	getEnabled: Getter<boolean> = () => !!getMbid()
) =>
	createQuery(() => ({
		queryKey: FollowQueryKeyFactory.status(authStore.user?.id, getMbid()),
		queryFn: async ({ signal }) =>
			toFollowStatus(
				await api.v3.GET(
					v3('/api/v3/artists/{artist_mbid}/follow-status', { path: { artist_mbid: getMbid() } }),
					{ signal }
				)
			),
		enabled: !!getMbid() && getEnabled()
	}));

export const getFollowedArtistsQuery = () =>
	createQuery(() => ({
		queryKey: FollowQueryKeyFactory.artists(authStore.user?.id),
		queryFn: async ({ signal }) => {
			const data = await api.v3.GET(v3('/api/v3/following/artists'), { signal });
			return data.artists.map(toFollowedArtist);
		}
	}));

// The release log: the last `days` days of releases from followed artists,
// owned albums flagged (or hidden when includeOwned is false).
export const getRecentReleasesQuery = (
	getDays: Getter<number>,
	getLimit: Getter<number>,
	getIncludeOwned: Getter<boolean> = () => true
) =>
	createQuery(() => ({
		queryKey: FollowQueryKeyFactory.recentReleases(
			authStore.user?.id,
			getDays(),
			getLimit(),
			getIncludeOwned()
		),
		queryFn: async ({ signal }): Promise<NewReleasesResponse> => {
			const data = await api.v3.GET(
				v3('/api/v3/following/new-releases/recent', {
					query: { days: getDays(), limit: getLimit(), include_owned: getIncludeOwned() }
				}),
				{ signal }
			);
			return { items: data.items.map(toNewRelease), total: data.total };
		}
	}));

export const getConcertsQuery = () =>
	createQuery(() => ({
		queryKey: FollowQueryKeyFactory.concerts(authStore.user?.id),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/following/concerts'), { signal })
	}));

export const getEventCitiesQuery = () =>
	createQuery(() => ({
		queryKey: FollowQueryKeyFactory.concertCities(authStore.user?.id),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/following/concerts/cities'), { signal })
	}));

// enabled only from 2 chars (the backend's min query length); callers debounce
export const getCitySearchQuery = (getQ: Getter<string>) =>
	createQuery(() => ({
		queryKey: FollowQueryKeyFactory.citySearch(authStore.user?.id, getQ()),
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/following/concerts/city-search', { query: { q: getQ() } }), {
				signal
			}),
		enabled: getQ().trim().length >= 2
	}));

// drives the concerts half of the sidebar badge pair; SSE `concerts_new` +
// reconnectEffects + window focus keep it current without an idle poll timer
export const getUnseenConcertsCountQuery = () =>
	createQuery(() => ({
		queryKey: FollowQueryKeyFactory.concertsUnseen(authStore.user?.id),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/following/concerts/unseen-count'), { signal }),
		enabled: !!authStore.user?.id,
		staleTime: STALE_SLOW
	}));

// drives the sidebar badge; the feed only changes when the daily poller runs,
// so SSE `auto_download_enqueued` + reconnectEffects + focus refetch are enough
export const getUnseenNewReleasesCountQuery = () =>
	createQuery(() => ({
		queryKey: FollowQueryKeyFactory.newReleasesUnseen(authStore.user?.id),
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/following/new-releases/unseen-count'), { signal }),
		enabled: !!authStore.user?.id,
		staleTime: STALE_SLOW
	}));
