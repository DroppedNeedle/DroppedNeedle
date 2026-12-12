import { page, userEvent } from 'vitest/browser';
import { beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

vi.mock('$app/state', async () => ({ page: (await import('$lib/test/page.svelte')).testPage }));
vi.mock('$app/navigation', async () => ({
	goto: (await import('$lib/test/page.svelte')).testGoto
}));

import AlbumsPage from './+page.svelte';
import { testPage } from '$lib/test/page.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';

type AlbumPage = RouteData<'GET /api/v3/library/albums'>;

const date = (seconds: number) =>
	new Intl.DateTimeFormat(undefined, { dateStyle: 'medium' }).format(seconds * 1000);

async function screen(width: number, height: number): Promise<void> {
	const [before, beforeHeight] = [window.innerWidth, window.innerHeight];
	await page.viewport(width, height);
	onTestFinished(() => page.viewport(before, beforeHeight));
}

function album(
	id: string,
	title: string,
	year: number | null,
	overrides: Partial<AlbumPage['items'][number]> = {}
): AlbumPage['items'][number] {
	return {
		id,
		title,
		artist_name: 'Aurora',
		artist_id: 'artist-1',
		release_group_mbid: null,
		release_mbid: null,
		artist_mbid: null,
		identity_state: 'local_only',
		guess_contradicted: false,
		track_count: 10,
		total_duration_seconds: 2400,
		total_size_bytes: 1048576,
		format: 'flac',
		year,
		is_compilation: false,
		cover_available: false,
		art_missing: true,
		favorite: false,
		date_added: 1,
		contribution_id: null,
		contribution_state: null,
		...overrides
	};
}

beforeEach(async () => {
	await screen(1280, 800);
	localStorage.clear();
	testPage.url = new URL('http://localhost/library/albums');
	authStore.setUser(
		toAuthUser({
			id: 'user-1',
			display_name: 'Someone',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'someone',
			username_display: 'Someone'
		})
	);
});

describe('library albums page', () => {
	it('shows and sorts server-wide plays for admins, labels phone rows, and strips admin params for non-admins', async () => {
		// Non-admin opening a shared admin link (and with an admin sort stored) strips column and sort.
		localStorage.setItem(
			'library.filters.user-1.album-sort',
			JSON.stringify({ sort: 'server_plays' })
		);
		testPage.url = new URL(
			'http://localhost/library/albums?layout=list&columns=artist,serverPlays&sort=server_plays'
		);
		const userApi = fakeApi({
			'GET /api/v3/library/albums': {
				items: [album('a1', 'First Light', 2024)],
				total: 1,
				next: null
			},
			'GET /api/v3/library/albums/formats': { items: [] }
		});
		const userView = await renderWithQuery(AlbumsPage, {});
		const userList = page.getByRole('table', { name: 'All albums' });
		await expect.element(userList.getByText('First Light')).toBeVisible();
		await expect
			.element(userList.getByRole('columnheader', { name: 'Server plays' }))
			.not.toBeInTheDocument();
		expect(
			userApi.calls('GET /api/v3/library/albums').every((c) => !c.query.has('include_server_plays'))
		).toBe(true);
		expect(
			userApi
				.calls('GET /api/v3/library/albums')
				.every((c) => c.query.get('sort') !== 'server_plays')
		).toBe(true);
		userView.unmount();

		// Admin desktop: no 0 flash when server_plays is absent, canonical order, Most played above Least played, no refetch on toggle.
		await screen(1280, 800);
		authStore.setUser({ ...authStore.user!, id: 'admin-1', role: 'admin' });
		testPage.url = new URL('http://localhost/library/albums?layout=list&columns=added,serverPlays');
		let withPlays = false;
		const api = fakeApi({
			'GET /api/v3/library/albums': () => ({
				items: [album('a1', 'First Light', 2024)],
				total: 1,
				next: null,
				...(withPlays ? { server_plays: { a1: 123 } } : {})
			}),
			'GET /api/v3/library/albums/formats': { items: [] },
			'GET /api/v3/library/albums/letters': { letters: [] }
		});
		const adminView = await renderWithQuery(AlbumsPage, {});
		const list = page.getByRole('table', { name: 'All albums' });
		await expect.element(list.getByRole('columnheader', { name: 'Server plays' })).toBeVisible();
		await expect.element(list.getByText('First Light')).toBeVisible();
		// When server_plays is not yet present on the page, never render a fabricated 0.
		expect(list.getByRole('cell', { name: '0', exact: true }).elements()).toHaveLength(0);

		withPlays = true;
		await adminView.client.invalidateQueries();
		await expect.element(list.getByRole('cell', { name: '123', exact: true })).toBeVisible();
		expect(api.calls('GET /api/v3/library/albums').at(-1)?.query.get('include_server_plays')).toBe(
			'true'
		);

		// Dropdown lists Most played on server above Least played on server.
		const select = page.getByRole('combobox', { name: 'Sort albums' });
		const optionLabels = [...select.element().querySelectorAll('option')].map((o) =>
			o.textContent?.trim()
		);
		const mostIdx = optionLabels.indexOf('Most played on server');
		const leastIdx = optionLabels.indexOf('Least played on server');
		expect(mostIdx).toBeGreaterThan(-1);
		expect(leastIdx).toBe(mostIdx + 1);

		// Canonical order in Columns menu matches table header order (Date added before Server plays).
		await expect.element(list.getByRole('columnheader').nth(1)).toHaveTextContent('Date added');
		await expect.element(list.getByRole('columnheader').nth(2)).toHaveTextContent('Server plays');
		const beforeQueries = api.calls('GET /api/v3/library/albums').map((c) => c.query.toString());
		const beforeLast = beforeQueries.at(-1);
		await page.getByRole('button', { name: 'Columns' }).click();
		const checkboxes = page.getByRole('checkbox');
		await expect.element(checkboxes.nth(4)).toHaveAccessibleName('Date added');
		await expect.element(checkboxes.nth(5)).toHaveAccessibleName('Server plays');
		await page.getByRole('checkbox', { name: 'Server plays', exact: true }).click();
		await expect
			.element(list.getByRole('columnheader', { name: 'Server plays' }))
			.not.toBeInTheDocument();
		await page.getByRole('checkbox', { name: 'Server plays', exact: true }).click();
		await userEvent.keyboard('{Escape}');
		await expect.element(list.getByRole('cell', { name: '123', exact: true })).toBeVisible();
		expect(
			new Set(
				api
					.calls('GET /api/v3/library/albums')
					.map((c) => c.query.toString())
					.slice(beforeQueries.length - 1)
			)
		).toEqual(new Set([beforeLast]));

		await list.getByRole('button', { name: 'Server plays' }).click();
		await expect.poll(() => testPage.url.searchParams.get('sort')).toBe('server_plays');
		await expect
			.poll(() => api.calls('GET /api/v3/library/albums').at(-1)?.query.get('sort'))
			.toBe('server_plays');
		expect(api.calls('GET /api/v3/library/albums').at(-1)?.query.get('order')).toBe('desc');

		// Switching to phone width shows explicit "Server plays 123" label (never bare number).
		await screen(390, 844);
		await expect
			.element(list.getByRole('cell', { name: 'Server plays 123', exact: true }))
			.toBeVisible();
		expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(window.innerWidth);
		adminView.unmount();
	});

	it('keeps artist and sorting available in the compact album list', async () => {
		await screen(390, 844);
		testPage.url = new URL('http://localhost/library/albums?layout=list');
		fakeApi({
			'GET /api/v3/library/albums': {
				items: [
					album('a1', 'First Light', 2024, { date_added: 1_700_000_000 }),
					album('a2', 'Untimed', null, { date_added: null })
				],
				total: 2,
				next: null
			},
			'GET /api/v3/library/albums/formats': { items: [] }
		});
		await renderWithQuery(AlbumsPage, {});
		const list = page.getByRole('table', { name: 'All albums' });
		await expect
			.element(list.getByRole('link', { name: 'First Light', exact: true }))
			.toBeVisible();
		await expect
			.element(list.getByRole('cell', { name: 'Aurora', exact: true }).first())
			.toBeVisible();
		await expect
			.element(list.getByRole('cell', { name: `Added ${date(1_700_000_000)}`, exact: true }))
			.toBeVisible();
		await expect
			.element(list.getByRole('row').first())
			.toHaveTextContent(`Aurora · 2024 · FLAC · 10 tracks · Added ${date(1_700_000_000)}`);
		await expect
			.element(list.getByRole('row').nth(1))
			.toHaveTextContent('Aurora · FLAC · 10 tracks');
		await expect.element(list.getByRole('row').nth(1)).not.toHaveTextContent('Unknown');
		await expect.element(list).not.toHaveTextContent('—');
		await expect.element(page.getByRole('combobox', { name: 'Sort albums' })).toBeVisible();
		expect(page.getByRole('columnheader', { name: 'Album' }).elements()).toHaveLength(0);
		expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(window.innerWidth);
	});

	it('applies smart rules to the album list and its letter index', async () => {
		testPage.url.searchParams.set('sort', 'title');
		const api = fakeApi({
			'GET /api/v3/library/albums': { items: [], total: 0, next: null },
			'GET /api/v3/library/albums/formats': { items: [] },
			'GET /api/v3/library/albums/letters': { letters: [] }
		});
		await renderWithQuery(AlbumsPage, {});
		await page.getByRole('button', { name: 'All formats' }).click();
		await page.getByRole('button', { name: 'Smart filters' }).click();
		const dialog = page.getByRole('dialog', { name: 'Smart filters' });
		await dialog.getByRole('button', { name: 'Add rule' }).click();
		await userEvent.selectOptions(dialog.getByRole('combobox', { name: 'Field' }), 'year');
		await userEvent.fill(dialog.getByRole('spinbutton', { name: 'Release year' }), '2000');
		await dialog.getByRole('button', { name: 'Apply' }).click();

		const rules = JSON.stringify({
			match: 'all',
			rules: [{ field: 'year', op: 'is', value: 2000 }]
		});
		await expect.poll(() => testPage.url.searchParams.get('rules')).toBe(rules);
		await expect
			.poll(() => api.calls('GET /api/v3/library/albums').at(-1)?.query.get('rules'))
			.toBe(rules);
		await expect
			.poll(() => api.calls('GET /api/v3/library/albums/letters').at(-1)?.query.get('rules'))
			.toBe(rules);
	});

	it('lists the sort options and switches to release date newest and oldest', async () => {
		const api = fakeApi({
			'GET /api/v3/library/albums': {
				items: [album('a1', 'First Light', 2024)],
				total: 1,
				next: null
			},
			'GET /api/v3/library/albums/formats': { items: [{ format: 'flac', album_count: 1 }] },
			'GET /api/v3/library/albums/letters': { letters: [] }
		});
		await renderWithQuery(AlbumsPage, {});

		await expect.element(page.getByText('First Light')).toBeVisible();
		const select = page.getByRole('combobox', { name: 'Sort albums' });
		const labels = [...select.element().querySelectorAll('option')].map((opt) =>
			opt.textContent?.trim()
		);
		expect(labels).toEqual([
			'Recently added',
			'Oldest added',
			'Release date (newest)',
			'Release date (oldest)',
			'Title A-Z',
			'Title Z-A',
			'Artist A-Z',
			'Artist Z-A'
		]);
		expect(api.calls('GET /api/v3/library/albums').at(-1)?.query.get('sort')).toBe('date_added');
		expect(api.calls('GET /api/v3/library/albums').at(-1)?.query.get('order')).toBe('desc');

		await userEvent.selectOptions(select, 'release_date');
		await expect
			.poll(() => api.calls('GET /api/v3/library/albums').at(-1)?.query.get('sort'))
			.toBe('year');
		const newest = api.calls('GET /api/v3/library/albums').at(-1);
		expect(newest?.query.get('order')).toBe('desc');
		expect(newest?.query.get('offset')).toBe('0');
		expect(testPage.url.searchParams.get('sort')).toBe('release_date');
		expect(JSON.parse(localStorage.getItem('library.filters.user-1.album-sort') ?? '{}')).toEqual({
			sort: 'release_date'
		});
		expect(api.calls('GET /api/v3/library/albums/letters')).toHaveLength(0);

		await userEvent.selectOptions(select, 'release_date_asc');
		await expect
			.poll(() => api.calls('GET /api/v3/library/albums').at(-1)?.query.get('order'))
			.toBe('asc');
		const oldest = api.calls('GET /api/v3/library/albums').at(-1);
		expect(oldest?.query.get('sort')).toBe('year');
		expect(oldest?.query.get('offset')).toBe('0');
		expect(testPage.url.searchParams.get('sort')).toBe('release_date_asc');
		expect(JSON.parse(localStorage.getItem('library.filters.user-1.album-sort') ?? '{}')).toEqual({
			sort: 'release_date_asc'
		});
		expect(api.calls('GET /api/v3/library/albums/letters')).toHaveLength(0);
	});

	it('sorts the album table through its headings and keeps the grid sort in sync', async () => {
		const api = fakeApi({
			'GET /api/v3/library/albums': {
				items: [album('a1', 'First Light', null, { date_added: 1_700_000_000 })],
				total: 1,
				next: null
			},
			'GET /api/v3/library/albums/formats': { items: [] },
			'GET /api/v3/library/albums/letters': { letters: [] }
		});
		await renderWithQuery(AlbumsPage, {});
		await userEvent.click(page.getByRole('button', { name: 'Show album list' }));
		const list = page.getByRole('table', { name: 'All albums' });
		const sortMenu = page.getByRole('combobox', { name: 'Sort albums' });
		await expect.element(list).toBeVisible();
		await expect.element(sortMenu).toBeVisible();
		await expect.element(sortMenu).toHaveValue('recent');
		await expect.element(list).not.toHaveTextContent('—');
		await expect.element(list.getByRole('cell', { name: 'Unknown', exact: true })).toBeVisible();
		await expect
			.element(list.getByRole('cell', { name: date(1_700_000_000), exact: true }))
			.toBeVisible();

		await userEvent.click(page.getByRole('button', { name: 'Album', exact: true }));
		await expect
			.element(page.getByRole('columnheader', { name: 'Album' }))
			.toHaveAttribute('aria-sort', 'ascending');
		await expect.element(sortMenu).toHaveValue('title');
		await userEvent.click(page.getByRole('button', { name: 'Album', exact: true }));
		await expect
			.poll(() => api.calls('GET /api/v3/library/albums').at(-1)?.query.get('order'))
			.toBe('desc');
		expect(api.calls('GET /api/v3/library/albums').at(-1)?.query.get('sort')).toBe('name');
		await expect.element(sortMenu).toHaveValue('title_desc');

		await page.getByRole('button', { name: 'Columns' }).click();
		await page.getByRole('checkbox', { name: 'Release year', exact: true }).click();
		await expect
			.element(list.getByRole('columnheader', { name: 'Release year' }))
			.not.toBeInTheDocument();
		expect(testPage.url.searchParams.get('columns')).toBe('artist,format,tracks,added');
		await page.getByRole('checkbox', { name: 'Release year', exact: true }).click();
		await expect.element(list.getByRole('columnheader', { name: 'Release year' })).toBeVisible();
		await userEvent.keyboard('{Escape}');

		await userEvent.click(page.getByRole('button', { name: 'Show album grid' }));
		await expect.element(sortMenu).toHaveValue('title_desc');
	});

	it('honours ?sort=release_date from the URL', async () => {
		const api = fakeApi({
			'GET /api/v3/library/albums': {
				items: [album('a1', 'First Light', 2024)],
				total: 1,
				next: null
			},
			'GET /api/v3/library/albums/formats': { items: [] }
		});
		testPage.url = new URL('http://localhost/library/albums?sort=release_date');
		await renderWithQuery(AlbumsPage, {});

		await expect.element(page.getByText('First Light')).toBeVisible();
		await expect
			.element(page.getByRole('combobox', { name: 'Sort albums' }))
			.toHaveValue('release_date');
		const sent = api.calls('GET /api/v3/library/albums').at(-1)?.query;
		expect(sent?.get('sort')).toBe('year');
		expect(sent?.get('order')).toBe('desc');
	});

	it('restores a remembered release date sort when the URL carries no sort', async () => {
		localStorage.setItem(
			'library.filters.user-1.album-sort',
			JSON.stringify({ sort: 'release_date_asc' })
		);
		const api = fakeApi({
			'GET /api/v3/library/albums': {
				items: [album('a1', 'First Light', 2024)],
				total: 1,
				next: null
			},
			'GET /api/v3/library/albums/formats': { items: [] }
		});
		await renderWithQuery(AlbumsPage, {});

		await expect.element(page.getByText('First Light')).toBeVisible();
		await expect
			.element(page.getByRole('combobox', { name: 'Sort albums' }))
			.toHaveValue('release_date_asc');
		const sent = api.calls('GET /api/v3/library/albums').at(-1)?.query;
		expect(sent?.get('sort')).toBe('year');
		expect(sent?.get('order')).toBe('asc');
	});

	it('moves Favourites only into Filters, keeps the All Albums header, and resets filters in one update', async () => {
		const api = fakeApi({
			'GET /api/v3/library/albums': {
				items: [album('a1', 'First Light', 2024)],
				total: 1,
				next: null
			},
			'GET /api/v3/library/albums/formats': { items: [{ format: 'flac', album_count: 1 }] }
		});
		await renderWithQuery(AlbumsPage, {});

		await expect.element(page.getByText('First Light')).toBeVisible();
		expect(page.getByRole('button', { name: 'Favourites' }).elements()).toHaveLength(0);

		await page.getByRole('button', { name: /All formats/ }).click();
		await page.getByRole('checkbox', { name: 'Favourites only' }).click();

		await expect.poll(() => testPage.url.searchParams.get('favorites')).toBe('1');
		await expect.element(page.getByRole('heading', { name: 'All Albums' })).toBeVisible();
		await expect
			.element(page.getByRole('combobox', { name: 'Sort albums' }))
			.toHaveValue('hearted');
		expect(api.calls('GET /api/v3/library/albums').at(-1)?.query.get('favorites')).toBe('true');

		await page.getByRole('button', { name: 'Reset' }).click();
		await expect.poll(() => testPage.url.searchParams.get('favorites')).toBeNull();
		expect(testPage.url.searchParams.get('sort')).toBeNull();
		await expect.element(page.getByRole('combobox', { name: 'Sort albums' })).toHaveValue('recent');
	});

	it('filters the album list and letter index, then clears missing tracks and format together', async () => {
		testPage.url = new URL('http://localhost/library/albums?sort=title&formats=flac');
		const feed = { items: [], total: 0, next: null };
		const api = fakeApi({
			'GET /api/v3/library/albums': feed,
			'GET /api/v3/library/albums/letters': { letters: [] },
			'GET /api/v3/library/albums/formats': { items: [{ format: 'flac', album_count: 4 }] }
		});
		await renderWithQuery(AlbumsPage, {});
		await page.getByRole('button', { name: /FLAC/ }).click();
		await page.getByRole('checkbox', { name: 'Missing tracks' }).click();

		await expect
			.poll(() => api.calls('GET /api/v3/library/albums').at(-1)?.query.get('missing_tracks'))
			.toBe('true');
		await expect
			.poll(() =>
				api.calls('GET /api/v3/library/albums/letters').at(-1)?.query.get('missing_tracks')
			)
			.toBe('true');
		expect(testPage.url.searchParams.get('formats')).toBe('flac');

		await page.getByRole('button', { name: 'Reset' }).click();
		expect(testPage.url.searchParams.get('missing_tracks')).toBeNull();
		expect(testPage.url.searchParams.get('formats')).toBeNull();
		expect(testPage.url.searchParams.get('sort')).toBe('title');
	});
});
