import { v3 } from '$lib/api/v3/endpoint';
import { api } from '$lib/api/client';
import { createQuery } from '@tanstack/svelte-query';
import { authStore } from '$lib/stores/authStore.svelte';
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

// The release log: the last `days` days of releases from followed artists
// (`window = 'recent'`), or strictly future releases soonest-first
// (`window = 'upcoming'`). Owned albums are flagged (or hidden when
// includeOwned is false).
export const getRecentReleasesQuery = (
	getDays: Getter<number>,
	getLimit: Getter<number>,
	getIncludeOwned: Getter<boolean> = () => true,
	getWindow: Getter<'recent' | 'upcoming'> = () => 'recent'
) =>
	createQuery(() => {
		const window = getWindow();
		const days = window === 'upcoming' ? 30 : getDays();
		return {
			queryKey: FollowQueryKeyFactory.recentReleases(
				authStore.user?.id,
				days,
				getLimit(),
				getIncludeOwned(),
				window
			),
			queryFn: async ({ signal }): Promise<NewReleasesResponse> => {
				const data = await api.v3.GET(
					v3('/api/v3/following/new-releases/recent', {
						query: {
							...(window === 'upcoming' ? { window } : { days }),
							limit: getLimit(),
							include_owned: getIncludeOwned()
						}
					}),
					{ signal }
				);
				return { items: data.items.map(toNewRelease), total: data.total };
			}
		};
	});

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

export {
	getUnseenConcertsCountQuery,
	getUnseenNewReleasesCountQuery
} from './FollowBadgeQueries.svelte';
