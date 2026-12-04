import { page } from 'vitest/browser';
import { expect, it } from 'vitest';
import { QueryClient } from '@tanstack/svelte-query';
import type { components } from '$lib/api/v3/openapi';
import { SectionPrefsQueryKeyFactory } from '$lib/queries/featureKeys';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import Home from './+page.svelte';

type Prefs = components['schemas']['SectionPrefsResponse'];

const EMPTY_HOME = {
	sections: [],
	service_prompts: [],
	genre_artwork: {},
	genre_artwork_schema_version: '',
	refreshing: false
};

const LOADING = () => new Promise<never>(() => {});

const CARDS = [
	'your_music_card',
	'import_card',
	'now_playing_card',
	'discover_preview_card',
	'year_in_review_card'
];

const pref = (key: string, enabled: boolean, available = true) => ({
	key,
	title: key,
	description: '',
	zone: CARDS.includes(key) ? 'Home cards' : 'Your library',
	available,
	turned_off: false,
	enabled
});

/** Home's switches: the cards as given, a shelf off and a section that cannot show. */
const homePrefs = (cardsOn: boolean): Prefs => ({
	pages: {
		home: [
			...CARDS.map((key) => pref(key, cardsOn)),
			pref('recently_added', false),
			pref('listenbrainz_weekly', true, false)
		]
	}
});

it('leaves the Customise link when all Home content is turned off', async () => {
	const api = fakeApi({
		'GET /api/v3/me/section-prefs': homePrefs(false),
		'GET /api/v3/home': EMPTY_HOME,
		'GET /api/v3/library/stats': LOADING
	});
	await renderWithQuery(Home, {});

	await expect.poll(() => api.calls('GET /api/v3/me/section-prefs').length).toBe(1);
	await expect.element(page.getByRole('link', { name: 'Customise' })).toBeVisible();
	await expect
		.element(page.getByText('Discover music, explore your library', { exact: false }))
		.not.toBeInTheDocument();
	await expect.element(page.getByRole('heading', { name: 'Your Music' })).not.toBeInTheDocument();
});

it('shows the cards while the switches are still loading', async () => {
	fakeApi({
		'GET /api/v3/me/section-prefs': LOADING,
		'GET /api/v3/home': EMPTY_HOME,
		'GET /api/v3/library/stats': LOADING
	});
	await renderWithQuery(Home, {});

	await expect.element(page.getByRole('heading', { name: 'Your Music' })).toBeVisible();
});

it('does not call the library empty when only the shelves are off', async () => {
	fakeApi({
		'GET /api/v3/me/section-prefs': homePrefs(true),
		'GET /api/v3/home': EMPTY_HOME,
		'GET /api/v3/library/stats': LOADING
	});
	// the switches are known from the start, as when the browser kept them
	const client = new QueryClient({
		defaultOptions: { queries: { retry: false, refetchOnWindowFocus: false } }
	});
	client.setQueryData(SectionPrefsQueryKeyFactory.prefs(authStore.user?.id), homePrefs(true));
	await renderWithQuery(Home, {}, { client });

	await expect.element(page.getByRole('heading', { name: 'Your Music' })).toBeVisible();
	await expect.element(page.getByText('Updated', { exact: false })).toBeVisible();
	expect(page.getByRole('heading', { name: /Welcome to/ }).query()).toBeNull();
});
