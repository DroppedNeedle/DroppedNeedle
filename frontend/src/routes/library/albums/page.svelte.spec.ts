import { page, userEvent } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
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

function album(id: string, title: string, year: number | null): AlbumPage['items'][number] {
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
		contribution_state: null
	};
}

beforeEach(async () => {
	await page.viewport(1280, 800);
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
	it('shows and sorts server-wide plays for an administrator', async () => {
		await page.viewport(1280, 800);
		authStore.setUser({ ...authStore.user!, role: 'admin' });
		testPage.url = new URL('http://localhost/library/albums?layout=list&columns=serverPlays');
		const api = fakeApi({
			'GET /api/v3/library/albums': {
				items: [album('a1', 'First Light', 2024)],
				total: 1,
				next: null,
				server_plays: { a1: 123 }
			},
			'GET /api/v3/library/albums/formats': { items: [] }
		});
		await renderWithQuery(AlbumsPage, {});
		await expect.element(page.getByText('123', { exact: true })).toBeVisible();
		expect(api.calls('GET /api/v3/library/albums').at(-1)?.query.get('include_server_plays')).toBe(
			'true'
		);
		await page.getByRole('button', { name: 'Server plays' }).click();
		await expect.poll(() => testPage.url.searchParams.get('sort')).toBe('plays');
		await expect
			.poll(() => api.calls('GET /api/v3/library/albums').at(-1)?.query.get('sort'))
			.toBe('server_plays');
		expect(api.calls('GET /api/v3/library/albums').at(-1)?.query.get('order')).toBe('desc');
	});
	it('keeps artist and sorting available in the compact album list', async () => {
		await page.viewport(390, 844);
		testPage.url = new URL('http://localhost/library/albums?layout=list');
		fakeApi({
			'GET /api/v3/library/albums': {
				items: [album('a1', 'First Light', 2024)],
				total: 1,
				next: null
			},
			'GET /api/v3/library/albums/formats': { items: [] }
		});
		await renderWithQuery(AlbumsPage, {});
		await expect.element(page.getByText('Aurora')).toBeVisible();
		await expect.element(page.getByRole('combobox', { name: 'Sort albums' })).toBeVisible();
		expect(page.getByRole('columnheader', { name: 'Album' }).elements()).toHaveLength(0);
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
			'Recently Added',
			'Oldest Added',
			'Release Date (Newest)',
			'Release Date (Oldest)',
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
				items: [album('a1', 'First Light', 2024)],
				total: 1,
				next: null
			},
			'GET /api/v3/library/albums/formats': { items: [] },
			'GET /api/v3/library/albums/letters': { letters: [] }
		});
		await renderWithQuery(AlbumsPage, {});
		await userEvent.click(page.getByRole('button', { name: 'Show album list' }));
		await expect.element(page.getByRole('table', { name: 'All albums' })).toBeVisible();
		expect(page.getByRole('combobox', { name: 'Sort albums' }).elements()).toHaveLength(0);
		await userEvent.click(page.getByRole('button', { name: 'Album', exact: true }));
		await expect
			.element(page.getByRole('columnheader', { name: 'Album' }))
			.toHaveAttribute('aria-sort', 'ascending');
		await userEvent.click(page.getByRole('button', { name: 'Album', exact: true }));
		await expect
			.poll(() => api.calls('GET /api/v3/library/albums').at(-1)?.query.get('order'))
			.toBe('desc');
		expect(api.calls('GET /api/v3/library/albums').at(-1)?.query.get('sort')).toBe('name');
		await userEvent.click(page.getByRole('button', { name: 'Show album grid' }));
		await expect
			.element(page.getByRole('combobox', { name: 'Sort albums' }))
			.toHaveValue('title_desc');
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
