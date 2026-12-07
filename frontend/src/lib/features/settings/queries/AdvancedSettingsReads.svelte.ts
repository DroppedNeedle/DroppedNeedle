import { v3 } from '$lib/api/v3/endpoint';
// App-wide reads of the advanced settings section. Only an admin may read the
// section; everyone else, and anyone before the first answer, gets the defaults.
import { createQuery, queryOptions } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import type { components } from '$lib/api/v3/openapi';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { SettingsQueryKeyFactory } from './SettingsQueryKeyFactory';

type AdvancedSettings = components['schemas']['AdvancedSettings'];

let directRemoteImagesEnabled = $state(true);

const advancedSettingsQueryOptions = () =>
	queryOptions({
		queryKey: SettingsQueryKeyFactory.advanced(authStore.user?.id),
		queryFn: ({ signal }): Promise<AdvancedSettings> =>
			api.v3.GET(v3('/api/v3/settings/advanced'), { signal }),
		enabled: authStore.isAdmin
	});

/** Loads the section for an admin; the app shell holds one for the session. */
export const loadAdvancedSettings = () =>
	createQuery(advancedSettingsQueryOptions, () => queryClient);

/** Updates the shared direct-remote-images flag from the app shell's query. */
export function setDirectRemoteImagesEnabled(enabled: boolean): void {
	directRemoteImagesEnabled = enabled;
}

/** Whether images may load straight from their outside host. Read by every image without per-image observers. */
export const directRemoteImages = {
	get current() {
		return directRemoteImagesEnabled;
	}
};
