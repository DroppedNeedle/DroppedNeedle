// The caller's admin-listed scrobble server roster and link mutations.
import { createQuery } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { createAppMutation, myScrobbleServersChanged } from '$lib/queries/effects';
import { ScrobblePreferencesQueryKeyFactory } from '$lib/queries/featureKeys';
import { authStore } from '$lib/stores/authStore.svelte';

type Schemas = components['schemas'];
export type MyScrobbleServer = Schemas['MyScrobbleServer'];
export type ScrobbleServerLinked = Schemas['ScrobbleServerLinked'];
export type TokenCheck = Schemas['TokenCheck'];
export type ScrobblerProblem = Schemas['ScrobblerProblem'];

const serverEndpoint = (id: string) =>
	v3('/api/v3/me/connections/scrobble-servers/{id}', { path: { id } });

export const getMyScrobbleServersQuery = () =>
	createQuery(() => ({
		queryKey: ScrobblePreferencesQueryKeyFactory.servers(authStore.user?.id),
		enabled: Boolean(authStore.user?.id),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/me/connections/scrobble-servers'), { signal })
	}));

export const createLinkScrobbleServerMutation = () =>
	createAppMutation(() => ({
		mutationFn: ({ id, user_token }: { id: string; user_token: string }) =>
			api.v3.PUT(serverEndpoint(id), { user_token }),
		effects: () => [myScrobbleServersChanged(authStore.user?.id)]
	}));

export const createToggleScrobbleServerMutation = () =>
	createAppMutation(() => ({
		mutationFn: ({ id, scrobbling }: { id: string; scrobbling: boolean }) =>
			api.v3.PATCH(serverEndpoint(id), { scrobbling }),
		effects: () => [myScrobbleServersChanged(authStore.user?.id)]
	}));

export const createUnlinkScrobbleServerMutation = () =>
	createAppMutation(() => ({
		mutationFn: (id: string) => api.v3.DELETE(serverEndpoint(id)),
		effects: () => [myScrobbleServersChanged(authStore.user?.id)]
	}));
