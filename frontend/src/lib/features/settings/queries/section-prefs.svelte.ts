import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import { authStore } from '$lib/stores/authStore.svelte';
import type { components } from '$lib/api/v3/openapi';
import { createQuery } from '@tanstack/svelte-query';
import { setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { anyDiscoverChanged, applyEffects } from '$lib/queries/effects';
import { SectionPrefsQueryKeyFactory } from '$lib/queries/featureKeys';
import { PERSIST } from '$lib/queries/persistedCache';

export type SectionPrefItem = components['schemas']['SectionPrefItem'];
export type SectionPrefsResponse = components['schemas']['SectionPrefsResponse'];
export type SectionPrefsUpdate = components['schemas']['SectionPrefsUpdate'];
export type SectionPage = components['schemas']['SectionPage'];

const SECTION_PREFS_ENDPOINT = () => v3('/api/v3/me/section-prefs');

// kept in the browser so Discover and the sidebar paint with the person's
// choices at once
export const getSectionPrefsQuery = () =>
	createQuery(() => ({
		queryKey: SectionPrefsQueryKeyFactory.prefs(authStore.user?.id),
		queryFn: ({ signal }) => api.v3.GET(SECTION_PREFS_ENDPOINT(), { signal }),
		meta: PERSIST
	}));

/** Save one page's toggles; refreshes the prefs cache and invalidates the page data. */
export async function saveSectionPrefs(update: SectionPrefsUpdate): Promise<void> {
	const saved = await api.v3.PUT(SECTION_PREFS_ENDPOINT(), update);
	const userId = authStore.user?.id;
	await setQueryDataWithPersister<SectionPrefsResponse>(
		SectionPrefsQueryKeyFactory.prefs(userId),
		(prev) => ({
			pages: { ...(prev?.pages ?? {}), ...saved.pages }
		})
	);
	// the discover response is filtered server-side, so its cache is stale now;
	// sidebar prefs are client-only chrome read straight from the prefs cache
	if (update.page === 'discover') await applyEffects(anyDiscoverChanged());
}
