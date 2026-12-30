import { v3 } from '$lib/api/v3/endpoint';
import { api } from '$lib/api/client';
import { createQuery } from '@tanstack/svelte-query';
import { authStore } from '$lib/stores/authStore.svelte';
import { ConnectionsQueryKeyFactory } from './ConnectionsQueryKeyFactory';

/** The caller's Sonos Cloud enablement, link state and active session. */
export const getSonosStatusQuery = () =>
	createQuery(() => ({
		queryKey: ConnectionsQueryKeyFactory.sonos(authStore.user?.id),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/sonos/status'), { signal })
	}));
