import { v3 } from '$lib/api/v3/endpoint';
import { createQuery } from '@tanstack/svelte-query';

import { api } from '$lib/api/client';
import type { V3Body } from '$lib/api/v3/client';
import type { components } from '$lib/api/v3/openapi';
import { apiKeysChanged, createAppMutation } from '$lib/queries/effects';
import { SettingsQueryKeyFactory } from '$lib/features/settings/queries/SettingsQueryKeyFactory';

export type ApiKeySummary = components['schemas']['ApiKeySummary'];
export type ApiKeyScope = components['schemas']['ApiKeyScope'];
export type ApiKeyExpiry = components['schemas']['ApiKeyExpiry'];
export type CreateApiKeyResponse = components['schemas']['CreateApiKeyResponse'];
type CreateApiKeyBody = V3Body<'/api/v3/admin/api-keys', 'post'>;

const refreshApiKeys = () => [apiKeysChanged()];

/** Every unrevoked admin API key, newest first. */
export const getApiKeysQuery = () =>
	createQuery(() => ({
		queryKey: SettingsQueryKeyFactory.apiKeys(),
		queryFn: ({ signal }: { signal: AbortSignal }) =>
			api.v3.GET(v3('/api/v3/admin/api-keys'), { signal })
	}));

/** Creates a scoped admin API key; the raw token returns once. */
export const createApiKeyMutation = () =>
	createAppMutation(() => ({
		mutationFn: (body: CreateApiKeyBody) => api.v3.POST(v3('/api/v3/admin/api-keys'), body),
		effects: refreshApiKeys
	}));

/** Revokes an admin API key immediately. */
export const createRevokeApiKeyMutation = () =>
	createAppMutation(() => ({
		mutationFn: (keyId: string) =>
			api.v3.DELETE(v3('/api/v3/admin/api-keys/{id}', { path: { id: keyId } })),
		effects: refreshApiKeys
	}));
