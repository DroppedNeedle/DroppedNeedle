import { ListenBrainzQueryKeyFactory } from '$lib/queries/featureKeys';

import { v3 } from '$lib/api/v3/endpoint';
import { api } from '$lib/api/client';
import { authStore } from '$lib/stores/authStore.svelte';
import { createQuery } from '@tanstack/svelte-query';
import {
	createAppMutation,
	listenBrainzPlaylistsChanged,
	playlistsChanged
} from '$lib/queries/effects';

/** The caller's own ListenBrainz playlists, each with what it was imported to. */
export const getListenBrainzPlaylistsQuery = () =>
	createQuery(() => ({
		refetchOnWindowFocus: false,
		queryKey: ListenBrainzQueryKeyFactory.playlists(authStore.user?.id),
		queryFn: ({ signal }: { signal: AbortSignal }) =>
			api.v3.GET(v3('/api/v3/acquire/listenbrainz/playlists'), { signal }),
		retry: false
	}));

/** Imports one ListenBrainz playlist; one imported before answers its playlist. */
export const createImportListenBrainzPlaylistMutation = () =>
	createAppMutation(() => ({
		mutationFn: (id: string) =>
			api.v3.POST(v3('/api/v3/acquire/listenbrainz/playlists/{id}/import', { path: { id } })),
		effects: () => [
			playlistsChanged(authStore.user?.id),
			listenBrainzPlaylistsChanged(authStore.user?.id)
		]
	}));
