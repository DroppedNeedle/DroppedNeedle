import { page, userEvent } from 'vitest/browser';
import { expect, it, onTestFinished, vi } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';

vi.mock('$app/state', async () => ({ page: (await import('$lib/test/page.svelte')).testPage }));
vi.mock('$app/navigation', async () => ({
	goto: (await import('$lib/test/page.svelte')).testGoto
}));

import ArtistsPage from './+page.svelte';
import { testPage } from '$lib/test/page.svelte';

const artists: RouteData<'GET /api/v3/library/artists'> = {
	items: [
		{
			id: 'artist-1',
			name: 'First Artist',
			artist_mbid: null,
			identity_state: 'local_only',
			album_count: 4,
			track_count: 17,
			led_track_count: 17,
			appearance_album_count: 0,
			appearance_track_count: 0,
			date_added: 1_700_000_000,
			art_missing: true,
			favorite: false,
			disambiguation: null
		}
	],
	total: 1,
	album_artist_total: 1,
	contributor_total: 0,
	next: null,
	play_stats: { 'artist-1': { play_count: 27, last_played: 1_725_000_000 } }
};

const date = (seconds: number) =>
	new Intl.DateTimeFormat(undefined, { dateStyle: 'medium' }).format(seconds * 1000);

async function screen(width: number, height: number): Promise<void> {
	const [before, beforeHeight] = [window.innerWidth, window.innerHeight];
	await page.viewport(width, height);
	onTestFinished(() => page.viewport(before, beforeHeight));
}

it('shows server plays beside my plays for admins without refetching on toggle and strips it for non-admins', async () => {
	await screen(1280, 800);
	const endpoint = 'GET /api/v3/library/artists' as const;
	// Non-admin opening a shared admin URL strips both column and sort without sending admin params.
	authStore.setUser(
		toAuthUser({
			id: 'artist-user',
			display_name: 'Listener',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'listener',
			username_display: 'Listener'
		})
	);
	onTestFinished(() => {
		authStore.clear();
		localStorage.clear();
	});
	// Nor does an admin's order kept on a shared browser.
	localStorage.setItem(
		'library.filters.artist-user.artist-sort',
		JSON.stringify({ sort: 'server_plays', order: 'desc' })
	);
	testPage.url = new URL(
		'http://localhost/library/artists?layout=list&columns=plays,serverPlays&sort=server_plays'
	);
	const userApi = fakeApi({
		[endpoint]: artists,
		'GET /api/v3/library/artists/letters': { letters: [{ key: 'F', position: 0, count: 1 }] }
	});
	const userView = await renderWithQuery(ArtistsPage, {});
	const userTable = page.getByRole('table', { name: 'Album artists' });
	await expect.element(userTable.getByRole('cell', { name: '27', exact: true })).toBeVisible();
	await expect
		.element(userTable.getByRole('columnheader', { name: 'Server plays' }))
		.not.toBeInTheDocument();
	expect(userApi.calls(endpoint).every((c) => !c.query.has('include_server_plays'))).toBe(true);
	expect(userApi.calls(endpoint).every((c) => c.query.get('sort') !== 'server_plays')).toBe(true);
	userView.unmount();

	// Admin sees Server plays in canonical menu/table order, toggles it without refetching, and sorts by it.
	authStore.setUser(
		toAuthUser({
			id: 'artist-admin',
			display_name: 'Admin',
			role: 'admin',
			email: null,
			avatar_url: null,
			username: 'admin',
			username_display: 'Admin'
		})
	);
	// The admin's list opens on the order they last chose.
	localStorage.setItem(
		'library.filters.artist-admin.artist-sort',
		JSON.stringify({ sort: 'album_count', order: 'desc' })
	);
	testPage.url = new URL(
		'http://localhost/library/artists?layout=list&columns=plays,serverPlays,lastPlayed'
	);
	const api = fakeApi({
		[endpoint]: { ...artists, server_plays: { 'artist-1': 145 } },
		'GET /api/v3/library/artists/letters': { letters: [{ key: 'F', position: 0, count: 1 }] }
	});
	await renderWithQuery(ArtistsPage, {});
	const table = page.getByRole('table', { name: 'Album artists' });
	await expect.element(table.getByRole('cell', { name: '27', exact: true })).toBeVisible();
	await expect.element(table.getByRole('cell', { name: '145', exact: true })).toBeVisible();
	await expect
		.element(page.getByRole('combobox', { name: 'Sort artists' }))
		.toHaveValue('album_count:desc');
	expect(
		new Set(api.calls(endpoint).map((c) => `${c.query.get('sort')}:${c.query.get('order')}`))
	).toEqual(new Set(['album_count:desc']));

	// Columns menu order matches rendered table column order (Server plays before Last played).
	await expect.element(table.getByRole('columnheader').nth(1)).toHaveTextContent('My plays');
	await expect.element(table.getByRole('columnheader').nth(2)).toHaveTextContent('Server plays');
	await expect.element(table.getByRole('columnheader').nth(3)).toHaveTextContent('Last played');

	const beforeQueries = api.calls(endpoint).map((c) => c.query.toString());
	const beforeLast = beforeQueries.at(-1);
	await page.getByRole('button', { name: 'Columns' }).click();
	const checkboxes = page.getByRole('checkbox');
	await expect.element(checkboxes.nth(3)).toHaveAccessibleName('My plays');
	await expect.element(checkboxes.nth(4)).toHaveAccessibleName('Server plays');
	await expect.element(checkboxes.nth(5)).toHaveAccessibleName('Last played');

	// Toggling Server plays off and back on must not change the query or refetch.
	await page.getByRole('checkbox', { name: 'Server plays', exact: true }).click();
	await expect
		.element(table.getByRole('columnheader', { name: 'Server plays' }))
		.not.toBeInTheDocument();
	await page.getByRole('checkbox', { name: 'Server plays', exact: true }).click();
	await userEvent.keyboard('{Escape}');
	await expect.element(table.getByRole('cell', { name: '145', exact: true })).toBeVisible();
	expect(
		new Set(
			api
				.calls(endpoint)
				.map((c) => c.query.toString())
				.slice(beforeQueries.length - 1)
		)
	).toEqual(new Set([beforeLast]));

	await table.getByRole('button', { name: 'Server plays' }).click();
	await expect.poll(() => api.calls(endpoint).at(-1)?.query.get('sort')).toBe('server_plays');
	expect(api.calls(endpoint).at(-1)?.query.get('include_server_plays')).toBe('true');
	expect(
		JSON.parse(localStorage.getItem('library.filters.artist-admin.artist-sort') ?? '{}')
	).toEqual({ sort: 'server_plays', order: 'desc' });
});

it('sorts the whole list from a heading and shows or hides columns', async () => {
	await screen(1280, 800);
	testPage.url = new URL('http://localhost/library/artists?layout=list');
	const api = fakeApi({
		'GET /api/v3/library/artists': artists,
		'GET /api/v3/library/artists/letters': { letters: [{ key: 'F', position: 0, count: 1 }] }
	});
	await renderWithQuery(ArtistsPage, {});

	const list = page.getByRole('table', { name: 'Album artists' });
	const sortMenu = page.getByRole('combobox', { name: 'Sort artists' });
	await expect.element(list.getByRole('link', { name: 'First Artist' })).toBeVisible();
	await expect.element(sortMenu).toHaveValue('name:asc');
	expect(api.calls('GET /api/v3/library/artists').at(-1)?.query.get('include_play_stats')).toBe(
		'true'
	);
	await expect.element(list.getByRole('cell', { name: '27', exact: true })).toBeVisible();

	// A count sorts most first, and its second press reverses it.
	await list.getByRole('button', { name: 'Releases' }).click();
	await expect
		.poll(() => api.calls('GET /api/v3/library/artists').at(-1)?.query.get('sort'))
		.toBe('album_count');
	await expect
		.element(list.getByRole('columnheader', { name: 'Releases' }))
		.toHaveAttribute('aria-sort', 'descending');
	await expect.element(sortMenu).toHaveValue('album_count:desc');
	await list.getByRole('button', { name: 'Releases' }).click();
	await expect.element(sortMenu).toHaveValue('album_count:asc');
	await expect
		.poll(() => api.calls('GET /api/v3/library/artists').at(-1)?.query.get('order'))
		.toBe('asc');

	// Ticking columns keeps the list's query as it was, so the list stays put.
	const shown = () => api.calls('GET /api/v3/library/artists').map((call) => call.query.toString());
	const before = shown().at(-1);
	await page.getByRole('button', { name: 'Columns' }).click();
	await page.getByRole('checkbox', { name: 'Releases' }).click();
	await expect
		.element(list.getByRole('columnheader', { name: 'Releases' }))
		.not.toBeInTheDocument();
	expect(testPage.url.searchParams.get('columns')).toBe('added,plays');
	await page.getByRole('checkbox', { name: 'Last played', exact: true }).click();
	await page.getByRole('checkbox', { name: 'My plays', exact: true }).click();
	await expect
		.element(list.getByRole('cell', { name: date(1_725_000_000), exact: true }))
		.toBeVisible();
	await expect
		.element(list.getByRole('columnheader', { name: 'My plays' }))
		.not.toBeInTheDocument();
	await page.getByRole('checkbox', { name: 'Tracks', exact: true }).click();
	// Columns keep their place, whatever order they were ticked in.
	await expect.element(list.getByRole('columnheader').nth(1)).toHaveTextContent('Tracks');
	await expect.element(list.getByRole('cell', { name: '17', exact: true })).toBeVisible();
	// With no play column left, then one back.
	await page.getByRole('checkbox', { name: 'Last played', exact: true }).click();
	await expect
		.element(list.getByRole('columnheader', { name: 'Last played' }))
		.not.toBeInTheDocument();
	await page.getByRole('checkbox', { name: 'My plays', exact: true }).click();
	await userEvent.keyboard('{Escape}');
	await expect.element(list.getByRole('cell', { name: '27', exact: true })).toBeVisible();
	expect(new Set(shown().slice(shown().indexOf(before ?? '')))).toEqual(new Set([before]));

	await list.getByRole('button', { name: 'My plays' }).click();
	await expect
		.poll(() => {
			const query = api.calls('GET /api/v3/library/artists').at(-1)?.query;
			return [query?.get('sort'), query?.get('include_play_stats')];
		})
		.toEqual(['my_plays', 'true']);
	await page.getByRole('button', { name: 'Show artist grid' }).click();
	await expect.element(sortMenu).toHaveValue('my_plays:desc');
	expect(api.calls('GET /api/v3/library/artists').at(-1)?.query.has('include_play_stats')).toBe(
		false
	);
});

it('shows each artist as a name over a line of its columns on a phone', async () => {
	await screen(390, 844);
	testPage.url = new URL(
		'http://localhost/library/artists?layout=list&columns=releases,added,plays'
	);
	fakeApi({
		'GET /api/v3/library/artists': artists,
		'GET /api/v3/library/artists/letters': { letters: [{ key: 'F', position: 0, count: 1 }] }
	});
	await renderWithQuery(ArtistsPage, {});

	const list = page.getByRole('table', { name: 'Album artists' });
	await expect.element(list.getByRole('link', { name: 'First Artist' })).toBeVisible();
	for (const text of ['4 releases', `Added ${date(1_700_000_000)}`, '27 plays']) {
		await expect.element(list.getByRole('cell', { name: text, exact: true })).toBeVisible();
	}
	await expect
		.element(list.getByRole('row').first())
		.toHaveTextContent(`4 releases · Added ${date(1_700_000_000)} · 27 plays`);
	await expect.element(list.getByRole('columnheader').first()).not.toBeInTheDocument();
	await expect.element(page.getByRole('combobox', { name: 'Sort artists' })).toBeVisible();
	expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(window.innerWidth);
});

it('shows the favourites in the order they were favourited, in the table too', async () => {
	await screen(1280, 800);
	testPage.url = new URL('http://localhost/library/artists?favorites=1&layout=list');
	const api = fakeApi({
		'GET /api/v3/library/artists': artists,
		'GET /api/v3/library/artists/letters': { letters: [] }
	});
	await renderWithQuery(ArtistsPage, {});

	const list = page.getByRole('table', { name: 'Album artists' });
	await expect.element(list.getByRole('link', { name: 'First Artist' })).toBeVisible();
	await expect
		.element(page.getByRole('combobox', { name: 'Sort artists' }))
		.toHaveValue('hearted:asc');
	expect(api.calls('GET /api/v3/library/artists').at(-1)?.query.has('sort')).toBe(false);
});

it('builds and applies artist smart filters with rating/favourite fields only, scope tab totals, letters, phone layout, and skipRestoreWhen', async () => {
	await screen(1280, 800);
	authStore.setUser(
		toAuthUser({
			id: 'artist-rules-user',
			display_name: 'Listener',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'listener',
			username_display: 'Listener'
		})
	);
	onTestFinished(() => {
		authStore.clear();
		localStorage.clear();
	});
	testPage.url = new URL('http://localhost/library/artists');
	const api = fakeApi({
		'GET /api/v3/library/artists': ({ query }): RouteData<'GET /api/v3/library/artists'> => {
			const hasRules = query.has('rule_group');
			return {
				...artists,
				total: hasRules ? 1 : 5,
				album_artist_total: hasRules ? 1 : 5,
				contributor_total: hasRules ? 2 : 9
			};
		},
		'GET /api/v3/library/artists/letters': { letters: [{ key: 'F', position: 0, count: 1 }] }
	});
	const view = await renderWithQuery(ArtistsPage, {});

	await expect.element(page.getByText('First Artist')).toBeVisible();
	await page.getByRole('button', { name: 'Smart filters' }).click();

	const sheet = page.getByRole('dialog', { name: 'Smart filters' });
	await expect.element(sheet).toBeVisible();
	// Only My rating and Favourite are available for Artists.
	const fieldSelect = sheet.getByRole('combobox', { name: 'Rule 1 field' });
	const fieldLabels = [...fieldSelect.element().querySelectorAll('option')].map((o) =>
		o.textContent?.trim()
	);
	expect(fieldLabels).toEqual(['My rating', 'Favourite']);

	await expect.element(sheet.getByText('1 artist matches')).toBeVisible();
	const countCall = api
		.calls('GET /api/v3/library/artists')
		.find((call) => call.query.get('limit') === '1' && call.query.has('rule_group'));
	expect(countCall?.query.get('sort')).toBeNull();
	expect(countCall?.query.get('include_play_stats')).toBeNull();

	await sheet.getByRole('button', { name: 'Add rule' }).click();
	await sheet.getByRole('combobox', { name: 'Rule 2 field' }).selectOptions('favorite');
	await sheet.getByRole('button', { name: 'Apply' }).click();
	await expect.element(sheet).not.toBeInTheDocument();

	const expectedRuleGroup = JSON.stringify({
		match: 'all',
		rules: [
			{ field: 'rating', op: 'at_least', value: 4 },
			{ field: 'favorite', value: true }
		]
	});
	await expect.poll(() => testPage.url.searchParams.get('rules')).toBe(expectedRuleGroup);
	await expect.element(page.getByRole('button', { name: 'Smart filters, 2 active' })).toBeVisible();
	const strip = page.getByLabelText('Active smart filters');
	await expect.element(strip.getByText('4+ stars')).toBeVisible();
	await expect.element(strip.getByText('Favourite')).toBeVisible();
	await expect
		.poll(() => api.calls('GET /api/v3/library/artists').at(-1)?.query.get('rule_group'))
		.toBe(expectedRuleGroup);
	await expect
		.poll(() => api.calls('GET /api/v3/library/artists/letters').at(-1)?.query.get('rule_group'))
		.toBe(expectedRuleGroup);
	// Scope tab counts reflect filtered totals.
	await expect.element(page.getByRole('tab', { name: /Album artists/ })).toHaveTextContent('1');
	await expect.element(page.getByRole('tab', { name: /Contributors/ })).toHaveTextContent('2');

	// 390px phone hides the expanded strip (relying on the Rules toolbar badge) with zero horizontal overflow.
	await screen(390, 844);
	await expect.element(strip).not.toBeInTheDocument();
	await expect.element(page.getByRole('button', { name: 'Smart filters, 2 active' })).toBeVisible();
	expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(window.innerWidth);
	await screen(1280, 900);
	view.unmount();

	// Bookmarked ?rules= URL skips remembered localStorage filters and rejects disallowed fields like genre.
	localStorage.setItem(
		'library.filters.artist-rules-user.artists',
		JSON.stringify({ min_tracks: '5', rating: '3' })
	);
	testPage.url = new URL(
		`http://localhost/library/artists?rules=${encodeURIComponent(expectedRuleGroup)}`
	);
	const apiBookmarked = fakeApi({
		'GET /api/v3/library/artists': artists,
		'GET /api/v3/library/artists/letters': { letters: [{ key: 'F', position: 0, count: 1 }] }
	});
	const bookmarkedView = await renderWithQuery(ArtistsPage, {});
	await expect
		.element(page.getByLabelText('Active smart filters').getByText('4+ stars'))
		.toBeVisible();
	expect(testPage.url.searchParams.get('min_tracks')).toBeNull();
	expect(testPage.url.searchParams.get('rating')).toBeNull();
	expect(apiBookmarked.calls('GET /api/v3/library/artists').at(-1)?.query.get('rule_group')).toBe(
		expectedRuleGroup
	);
	bookmarkedView.unmount();

	// Disallowed field (`genre`) in ?rules= is ignored silently on Artists.
	const badArtistRules = JSON.stringify({
		match: 'all',
		rules: [{ field: 'genre', op: 'is', value: 'Rock' }]
	});
	testPage.url = new URL(
		`http://localhost/library/artists?rules=${encodeURIComponent(badArtistRules)}`
	);
	const apiBad = fakeApi({
		'GET /api/v3/library/artists': artists,
		'GET /api/v3/library/artists/letters': { letters: [{ key: 'F', position: 0, count: 1 }] }
	});
	await renderWithQuery(ArtistsPage, {});
	await expect.element(page.getByText('First Artist')).toBeVisible();
	expect(apiBad.calls('GET /api/v3/library/artists').at(-1)?.query.get('rule_group')).toBeNull();
	await expect.element(page.getByLabelText('Active smart filters')).not.toBeInTheDocument();
});
