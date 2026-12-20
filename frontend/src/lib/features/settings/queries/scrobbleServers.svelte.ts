// Admin CRUD queries for ListenBrainz-compatible scrobble servers.
import { createQuery } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { createAppMutation, scrobbleServersChanged } from '$lib/queries/effects';
import { ScrobblePreferencesQueryKeyFactory } from '$lib/queries/featureKeys';

type Schemas = components['schemas'];
export type ScrobbleServerView = Schemas['ScrobbleServerView'];
export type ScrobbleServerInput = Schemas['ScrobbleServerInput'];
export type ScrobbleServerSaved = Schemas['ScrobbleServerSaved'];
export type ServerCheck = Schemas['ServerCheck'];

const serverEndpoint = (id: string) => v3('/api/v3/admin/scrobble-servers/{id}', { path: { id } });

/** List every admin-configured scrobble server. */
export const getAdminScrobbleServersQuery = (getEnabled: () => boolean = () => true) =>
	createQuery(() => ({
		queryKey: ScrobblePreferencesQueryKeyFactory.adminServers(),
		enabled: getEnabled(),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/admin/scrobble-servers'), { signal })
	}));

export const createCreateScrobbleServerMutation = () =>
	createAppMutation(() => ({
		mutationFn: (body: ScrobbleServerInput) =>
			api.v3.POST(v3('/api/v3/admin/scrobble-servers'), body),
		effects: () => [scrobbleServersChanged()]
	}));

export const createUpdateScrobbleServerMutation = () =>
	createAppMutation(() => ({
		mutationFn: ({ id, body }: { id: string; body: ScrobbleServerInput }) =>
			api.v3.PUT(serverEndpoint(id), body),
		effects: () => [scrobbleServersChanged()]
	}));

export const createDeleteScrobbleServerMutation = () =>
	createAppMutation(() => ({
		mutationFn: (id: string) => api.v3.DELETE(serverEndpoint(id)),
		effects: () => [scrobbleServersChanged()]
	}));
