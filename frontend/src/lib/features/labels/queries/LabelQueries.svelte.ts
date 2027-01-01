import { createInfiniteQuery, createQuery } from '@tanstack/svelte-query';
import type { Getter } from 'runed';
import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import { authStore } from '$lib/stores/authStore.svelte';
import { PROVIDER } from '$lib/queries/persistedCache';
import { STALE_DEFAULT, STALE_SLOW } from '$lib/queries/staleTime';
import { LabelQueryKeyFactory } from './LabelQueryKeyFactory';

export const getLabelSearchQuery = (getQuery: Getter<string>) =>
	createInfiniteQuery(() => {
		const q = getQuery().trim();
		return {
			queryKey: LabelQueryKeyFactory.search(authStore.user?.id, q),
			enabled: Boolean(authStore.user?.id) && q.length >= 2 && !/^https?:/i.test(q),
			staleTime: STALE_SLOW,
			meta: PROVIDER,
			initialPageParam: null as string | null,
			queryFn: ({ pageParam, signal }) =>
				api.v3.GET(
					v3('/api/v3/labels', {
						query: { q, limit: 100, cursor: pageParam }
					}),
					{ signal }
				),
			getNextPageParam: (last) => last.next_cursor
		};
	});

export const getLabelQuery = (getId: Getter<string>) =>
	createQuery(() => {
		const id = getId();
		return {
			queryKey: LabelQueryKeyFactory.detail(authStore.user?.id, id),
			enabled: Boolean(authStore.user?.id && id),
			staleTime: STALE_SLOW,
			meta: PROVIDER,
			queryFn: ({ signal }) =>
				api.v3.GET(v3('/api/v3/labels/{label_mbid}', { path: { label_mbid: id } }), { signal })
		};
	});

export const getLabelReleasesQuery = (getId: Getter<string>) =>
	createInfiniteQuery(() => {
		const id = getId();
		return {
			queryKey: LabelQueryKeyFactory.releases(authStore.user?.id, id),
			enabled: Boolean(authStore.user?.id && id),
			staleTime: STALE_DEFAULT,
			meta: PROVIDER,
			initialPageParam: null as string | null,
			queryFn: ({ pageParam, signal }) =>
				api.v3.GET(
					v3('/api/v3/labels/{label_mbid}/releases', {
						path: { label_mbid: id },
						query: { limit: 100, cursor: pageParam }
					}),
					{ signal }
				),
			getNextPageParam: (last) => last.next_cursor
		};
	});
