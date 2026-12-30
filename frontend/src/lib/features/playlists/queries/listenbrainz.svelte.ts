import { ListenBrainzQueryKeyFactory } from '$lib/queries/featureKeys';

import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { api } from '$lib/api/client';
import { authStore } from '$lib/stores/authStore.svelte';
import { createQuery, useQueryClient } from '@tanstack/svelte-query';
import { createAppMutation, playlistsChanged } from '$lib/queries/effects';
import { setQueryDataWithPersister } from '$lib/queries/QueryClient';

type ListenBrainzPlaylistsData = components['schemas']['ListenBrainzPlaylistsResponse'];

export interface ImportListenBrainzPlaylistInput {
	id: string;
	/** Refresh local playlists immediately; batch callers pass `false` and refresh once at the end. */
	refresh?: boolean;
}

/** The caller's own ListenBrainz playlists, each with what it was imported to. */
export const getListenBrainzPlaylistsQuery = () =>
	createQuery(() => ({
		staleTime: 60_000,
		gcTime: 10 * 60_000,
		refetchOnWindowFocus: false,
		queryKey: ListenBrainzQueryKeyFactory.playlists(authStore.user?.id),
		queryFn: ({ signal }: { signal: AbortSignal }) =>
			api.v3.GET(v3('/api/v3/acquire/listenbrainz/playlists'), { signal }),
		retry: false
	}));

/**
 * Imports one ListenBrainz playlist, or re-imports it in place if already imported.
 * Patches the cached ListenBrainz list's `imported_as` in place instead of refetching
 * the upstream ListenBrainz list on every import.
 */
export const createImportListenBrainzPlaylistMutation = () => {
	const queryClient = useQueryClient();
	return createAppMutation(
		() => ({
			mutationFn: ({ id }: ImportListenBrainzPlaylistInput) =>
				api.v3.POST(v3('/api/v3/acquire/listenbrainz/playlists/{id}/import', { path: { id } })),
			onSuccess: async (data, { id }) => {
				const listKey = ListenBrainzQueryKeyFactory.playlists(authStore.user?.id);
				const target = id.toLowerCase();
				await setQueryDataWithPersister<ListenBrainzPlaylistsData>(
					listKey,
					(prev) => {
						if (!prev) return prev;
						return {
							...prev,
							playlists: prev.playlists.map((item) =>
								item.id.toLowerCase() === target ? { ...item, imported_as: data.playlist_id } : item
							)
						};
					},
					undefined,
					queryClient
				);
			},
			effects: (_data, { refresh = true }) =>
				refresh ? [playlistsChanged(authStore.user?.id)] : []
		}),
		queryClient
	);
};
