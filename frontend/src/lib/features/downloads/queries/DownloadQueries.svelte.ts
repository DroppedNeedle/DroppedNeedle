import { v3 } from '$lib/api/v3/endpoint';
import { createInfiniteQuery, createQuery, queryOptions } from '@tanstack/svelte-query';
import type { Getter } from 'runed';

import { api } from '$lib/api/client';
import { authStore } from '$lib/stores/authStore.svelte';
import type { components } from '$lib/api/v3/openapi';

import { DownloadQueryKeyFactory } from './DownloadQueryKeyFactory';
import { hasActiveTask } from './downloadStatus';
import { STALE_LIVE } from '$lib/queries/staleTime';

type DownloadListResponse = components['schemas']['DownloadListResponse'];

// `downloads.changed` refreshes every download query (see `queries/effects.ts`);
// the interval is only a safety net for a missed event.
const ACTIVITY_SAFETY_POLL_MS = 5 * 60_000;
const ALBUM_SAFETY_POLL_MS = 60_000;

// The queue summary behind the nav badge. Byte progress arrives as
// `download_progress` events.
export const getDownloadActivitySummaryQueryOptions = () =>
	queryOptions({
		staleTime: STALE_LIVE,
		enabled: !!authStore.user?.id,
		queryKey: DownloadQueryKeyFactory.activity(authStore.user?.id),
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/downloads/activity-summary'), {
				signal
			}),
		refetchInterval: ACTIVITY_SAFETY_POLL_MS,
		refetchIntervalInBackground: false,
		// SSE `downloads.changed` + reconnectEffects (when seq moves) own freshness;
		// skipping window-focus refetch avoids double-firing on tab return.
		refetchOnWindowFocus: false,
		refetchOnReconnect: 'always' as const
	});

export const getDownloadActivitySummaryQuery = () =>
	createQuery(() => getDownloadActivitySummaryQueryOptions());

const PAGE_SIZE = 100;

// The downloads page owns the bounded detailed projection. It loads on entry and is
// refreshed by `downloads.changed` rather than running a timer of its own.
// No focus-'always': the default stale window keeps same-tab returns free; beyond it
// one stale-true refetch.
export const getDownloadsQueryOptions = () => ({
	queryKey: DownloadQueryKeyFactory.tasks(authStore.user?.id),
	initialPageParam: 1,
	queryFn: ({ pageParam, signal }: { pageParam: number; signal?: AbortSignal }) =>
		api.v3.GET(
			v3('/api/v3/downloads/tasks', {
				query: {
					page: pageParam,
					page_size: PAGE_SIZE
				}
			}),
			{ signal }
		),
	getNextPageParam: (lastPage: DownloadListResponse) =>
		lastPage.items.length === lastPage.page_size ? lastPage.page + 1 : undefined
});

export const getDownloadsQuery = () => createInfiniteQuery(() => getDownloadsQueryOptions());

// album-scoped: just this release group's tasks (album + per-track). Cheap (indexed
// on release_group_mbid); the safety poll runs only while a task is in flight. Used by
// the album page for live progress.
export const getAlbumDownloadsQuery = (
	getMbid: Getter<string>,
	getEnabled: Getter<boolean> = () => true
) =>
	createQuery(() => ({
		staleTime: STALE_LIVE,
		enabled: getEnabled() && !!getMbid(),
		queryKey: DownloadQueryKeyFactory.albumTasks(authStore.user?.id, getMbid()),
		queryFn: ({ signal }) =>
			api.v3.GET(
				v3('/api/v3/downloads/tasks', {
					query: {
						release_group_mbid: getMbid() || undefined,
						page: 1,
						page_size: 100
					}
				}),
				{
					signal
				}
			),
		refetchInterval: (query: { state: { data?: DownloadListResponse | undefined } }) =>
			hasActiveTask(query.state.data?.items ?? []) ? ALBUM_SAFETY_POLL_MS : false
	}));
