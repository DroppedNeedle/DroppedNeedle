import { v3 } from '$lib/api/v3/endpoint';
import { createQuery, useQueryClient } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import type { components } from '$lib/api/v3/openapi';
import { setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { SettingsQueryKeyFactory } from './SettingsQueryKeyFactory';
import { createAppMutation, lyricsChanged } from '$lib/queries/effects';

export type LyricsSettings = components['schemas']['LyricsSettings'];
export type LyricsVerifyResult = components['schemas']['VerifyConnectionResponse'];

export const getLyricsSettingsQuery = () =>
	createQuery(() => ({
		enabled: authStore.isAdmin,
		queryKey: SettingsQueryKeyFactory.lyrics(authStore.user?.id),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/settings/lyrics'), { signal })
	}));

/** Saves online lyrics settings, then drops cached lyrics so an open panel asks again. */
export const createSaveLyricsSettingsMutation = () => {
	const client = useQueryClient();
	return createAppMutation(() => ({
		mutationFn: (body: LyricsSettings) => api.v3.PUT(v3('/api/v3/settings/lyrics'), body),
		onSuccess: (saved: LyricsSettings) =>
			setQueryDataWithPersister(
				SettingsQueryKeyFactory.lyrics(authStore.user?.id),
				saved,
				undefined,
				client
			),
		effects: () => [lyricsChanged()]
	}));
};

/** Tests the submitted LRCLIB server address (blank checks lrclib.net). */
export const createTestLyricsSettingsMutation = () =>
	createAppMutation(() => ({
		mutationFn: (body: LyricsSettings): Promise<LyricsVerifyResult> =>
			api.v3.POST(v3('/api/v3/settings/lyrics/test'), body),
		effects: () => []
	}));
