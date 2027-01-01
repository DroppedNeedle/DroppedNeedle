import { createInfiniteQuery, createQuery } from '@tanstack/svelte-query';
import type { Getter } from 'runed';
import { SvelteSet } from 'svelte/reactivity';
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
						query: { q, limit: 100, cursor: pageParam ?? undefined }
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

function readLabelPage(id: string, cursor: string | null, signal: AbortSignal) {
	return api.v3.GET(
		v3('/api/v3/labels/{label_mbid}/releases', {
			path: { label_mbid: id },
			query: { limit: 100, cursor: cursor ?? undefined }
		}),
		{ signal }
	);
}

export const getLabelReleasesQuery = (getId: Getter<string>) =>
	createInfiniteQuery(() => {
		const id = getId();
		return {
			queryKey: LabelQueryKeyFactory.releases(authStore.user?.id, id),
			enabled: Boolean(authStore.user?.id && id),
			staleTime: STALE_DEFAULT,
			meta: PROVIDER,
			initialPageParam: null as string | null,
			queryFn: ({ pageParam, signal }) => readLabelPage(id, pageParam, signal),
			getNextPageParam: (last) => last.next_cursor
		};
	});

/** Stream a bulk preview without appending an entire label catalogue to the DOM. */
export const getLabelPreviewQuery = (
	getId: Getter<string>,
	onProgress: (seen: number, total: number | null) => void
) =>
	createQuery(() => {
		const id = getId();
		const userId = authStore.user?.id;
		return {
			queryKey: LabelQueryKeyFactory.preview(userId, id),
			enabled: false,
			retry: false,
			staleTime: 0,
			gcTime: 0,
			meta: PROVIDER,
			queryFn: async ({ signal }) => {
				const albums = new SvelteSet<string>();
				const visited = new SvelteSet<string>();
				let cursor: string | null = null;
				let seen = 0;
				do {
					signal.throwIfAborted();
					if (!userId || authStore.user?.id !== userId) throw new Error('Account changed.');
					const page = await readLabelPage(id, cursor, signal);
					for (const release of page.items) {
						if (release.place === 'on_server' && release.local_album_id)
							albums.add(release.local_album_id);
					}
					seen += page.items.length;
					onProgress(seen, page.total ?? null);
					cursor = page.next_cursor ?? null;
					if (cursor && visited.has(cursor)) throw new Error('The catalogue repeated a page.');
					if (cursor) visited.add(cursor);
				} while (cursor);
				return [...albums];
			}
		};
	});
