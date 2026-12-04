import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import { authStore } from '$lib/stores/authStore.svelte';
import type { components } from '$lib/api/v3/openapi';
import { createQuery } from '@tanstack/svelte-query';
import { setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { anyDiscoverChanged, applyEffects, homeChanged } from '$lib/queries/effects';
import { SectionPrefsQueryKeyFactory } from '$lib/queries/featureKeys';
import { PERSIST } from '$lib/queries/persistedCache';

export type SectionPrefItem = components['schemas']['SectionPrefItem'];
export type SectionPrefsResponse = components['schemas']['SectionPrefsResponse'];
export type SectionPrefsUpdate = components['schemas']['SectionPrefsUpdate'];
export type SectionPage = components['schemas']['SectionPage'];

const SECTION_PREFS_ENDPOINT = () => v3('/api/v3/me/section-prefs');

// kept in the browser so Home and the sidebar paint with the person's choices
// at once, beside Home's own saved answer
export const getSectionPrefsQuery = () =>
	createQuery(() => ({
		queryKey: SectionPrefsQueryKeyFactory.prefs(authStore.user?.id),
		queryFn: ({ signal }) => api.v3.GET(SECTION_PREFS_ENDPOINT(), { signal }),
		meta: PERSIST
	}));

/** Home's cards outside its built sections, as the server lists them. */
const HOME_CARDS = [
	'your_music_card',
	'import_card',
	'now_playing_card',
	'discover_preview_card',
	'year_in_review_card'
] as const;
export type HomeCard = (typeof HOME_CARDS)[number];

export const isHomeCard = (key: string): key is HomeCard =>
	(HOME_CARDS as readonly string[]).includes(key);

/** A page's switches as one person sees them: only those who may import have the import card. */
export const switchesFor = (items: SectionPrefItem[], canImport: boolean): SectionPrefItem[] =>
	canImport ? items : items.filter((item) => item.key !== 'import_card');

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
	// the home/discover responses are filtered server-side, so their caches are stale
	// now; sidebar prefs are client-only chrome read straight from the prefs cache
	if (update.page === 'home') {
		await applyEffects(homeChanged());
	} else if (update.page === 'discover') {
		await applyEffects(anyDiscoverChanged());
	}
}
