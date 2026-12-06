import { page } from 'vitest/browser';
import { beforeEach, expect, it, vi } from 'vitest';
import { toAuthUser } from '$lib/features/auth/queries/types';
import type { ResolvedBoardItem } from '$lib/features/home/queries/layouts.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { testPage } from '$lib/test/page.svelte';

vi.mock('$app/state', async () => ({ page: (await import('$lib/test/page.svelte')).testPage }));
vi.mock('$app/navigation', async () => {
	const { testGoto, testPage } = await import('$lib/test/page.svelte');
	return {
		goto: testGoto,
		replaceState: (url: URL | string) => {
			testPage.url = new URL(String(url), testPage.url);
		},
		beforeNavigate: () => undefined
	};
});

import Home from './+page.svelte';

type Layout = RouteData<'GET /api/v3/me/layouts/{page}'>;

const EMPTY_HOME = {
	sections: [],
	service_prompts: [],
	genre_artwork: {},
	genre_artwork_schema_version: '',
	refreshing: false
};

const LOADING = () => new Promise<never>(() => {});

const yourMusic: ResolvedBoardItem = {
	kind: 'builtin',
	id: 'bi_your_music_card',
	widget: 'your_music_card',
	width: 'three_quarter',
	rows: null,
	available: true,
	unavailable_reason: null
};

const quickLinks: ResolvedBoardItem = {
	kind: 'custom',
	id: 'c_links',
	width: 'full',
	rows: null,
	config: { widget: 'shortcuts', targets: ['library', 'playlists'], title: 'Quick links' },
	available: true,
	unavailable_reason: null
};

function layout(items: ResolvedBoardItem[], extra: Partial<Layout> = {}): Layout {
	return {
		page: 'home',
		mode: 'allow',
		code_cards_policy: 'admins_only',
		can_author_code_cards: false,
		csp_enforced: true,
		source: 'own',
		edit_targets: ['own'],
		has_personal_layout: true,
		revision: 1,
		shared_revision: 0,
		updated_at: null,
		builtins: [],
		document: { version: 1, show_year_in_review: false, hidden: [], items },
		...extra
	};
}

function routes(answer: Layout) {
	return fakeApi({
		'GET /api/v3/me/layouts/{page}': answer,
		'GET /api/v3/me/layouts/{page}/inherited': { page: 'home', document: answer.document },
		'GET /api/v3/home': EMPTY_HOME,
		'GET /api/v3/library/stats': LOADING,
		'GET /api/v3/library/activity': LOADING,
		'GET /api/v3/me/year-in-review': LOADING,
		'GET /api/v3/plugins/card-routes': { routes: [] },
		'GET /api/v3/custom-cards/feeds': { feeds: [] },
		'POST /api/v3/discover/activity': LOADING
	});
}

// Each test is its own person, so no saved board carries over from another.
let person = 0;

beforeEach(() => {
	testPage.url = new URL('http://localhost/');
	person += 1;
	authStore.setUser(
		toAuthUser({
			id: `home-visibility-${person}`,
			display_name: 'Ada',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'ada',
			username_display: 'ada'
		})
	);
});

it('shows only what the layout holds, and reads no year ticket it turns off', async () => {
	const api = routes(layout([quickLinks]));
	await renderWithQuery(Home, {});

	await expect.element(page.getByRole('heading', { name: 'Quick links' })).toBeVisible();
	await expect.element(page.getByRole('link', { name: 'Playlists' })).toBeVisible();
	expect(page.getByRole('heading', { name: 'Your Music' }).query()).toBeNull();
	expect(api.calls('GET /api/v3/me/year-in-review')).toHaveLength(0);
});

it('shows the lock line and no Customise while the admin sets the layout', async () => {
	routes(layout([yourMusic], { mode: 'force', source: 'house', edit_targets: [] }));
	await renderWithQuery(Home, {});

	await expect.element(page.getByText('Layout set by your admin')).toBeVisible();
	await expect.element(page.getByRole('heading', { name: 'Your Music' })).toBeVisible();
	expect(page.getByRole('button', { name: 'Customise' }).query()).toBeNull();
});

it('offers an admin their own Home or the house layout under House default', async () => {
	routes(layout([yourMusic], { mode: 'house_default', edit_targets: ['own', 'house'] }));
	await renderWithQuery(Home, {});

	await page.getByText('Customise').click();
	await expect.element(page.getByRole('menuitem', { name: 'My Home' })).toBeVisible();
	await expect.element(page.getByRole('menuitem', { name: 'House layout' })).toBeVisible();
});

it('does not call the library empty when the layout shows no shelves', async () => {
	routes(layout([yourMusic]));
	await renderWithQuery(Home, {});

	await expect.element(page.getByRole('heading', { name: 'Your Music' })).toBeVisible();
	await expect.element(page.getByText('Updated', { exact: false })).toBeVisible();
	expect(page.getByRole('heading', { name: /Welcome to/ }).query()).toBeNull();
});

it('opens arranging from an old link to the Home settings', async () => {
	routes(layout([yourMusic]));
	testPage.url = new URL('http://localhost/?customise=1');
	await renderWithQuery(Home, {});

	await expect.element(page.getByText('Arranging Home')).toBeVisible();
	expect(testPage.url.searchParams.get('customise')).toBe('1');
});

it('drops the arranging link quietly while the admin sets the layout', async () => {
	routes(layout([yourMusic], { mode: 'force', source: 'house', edit_targets: [] }));
	testPage.url = new URL('http://localhost/?customise=1');
	await renderWithQuery(Home, {});

	await expect.element(page.getByText('Layout set by your admin')).toBeVisible();
	await expect.poll(() => testPage.url.searchParams.has('customise')).toBe(false);
	expect(page.getByText('Arranging Home').query()).toBeNull();
});
