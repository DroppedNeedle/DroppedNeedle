import '../../../app.css';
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
		place: 'yours',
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

	it('builds and applies album smart filters across release year, genre, artist, letters, phone layout, and bookmarked URLs', async () => {
		await screen(1280, 800);
		testPage.url = new URL('http://localhost/library/albums?sort=title');
		const api = fakeApi({
			'GET /api/v3/library/albums': ({ query }): AlbumPage => {
				const hasRules = query.has('rule_group');
				return {
					items: hasRules
						? [album('a2', 'Filtered LP', 1997)]
						: [album('a1', 'All LP', 2024), album('a2', 'Filtered LP', 1997)],
					total: hasRules ? 1 : 2,
					next: null
				};
			},
			'GET /api/v3/library/albums/letters': { letters: [{ key: 'F', position: 0, count: 1 }] },
			'GET /api/v3/library/albums/formats': { items: [] },
			'GET /api/v3/library/genres': {
				items: [
					{ name: 'Holiday', track_count: 14, album_count: 2 },
					{ name: 'Single Track Only', track_count: 5, album_count: 0 }
				]
			},
			'GET /api/v3/library/artists': {
				items: [
					{
						id: 'artist-1',
						name: 'Aurora',
						artist_mbid: null,
						identity_state: 'local_only',
						album_count: 3,
						track_count: 10,
						led_track_count: 10,
						appearance_album_count: 0,
						appearance_track_count: 0,
						date_added: 1,
						art_missing: true,
						favorite: false,
						disambiguation: null
					}
				],
				total: 1,
				album_artist_total: 1,
				contributor_total: 0,
				next: null
			}
		});
		const view = await renderWithQuery(AlbumsPage, {});

		await expect.element(page.getByText('All LP')).toBeVisible();
		await page.getByRole('button', { name: 'Smart filters' }).click();

		const sheet = page.getByRole('dialog', { name: 'Smart filters' });
		await expect.element(sheet).toBeVisible();
		await expect.element(sheet.getByText('1 album matches')).toBeVisible();
		const countCall = api
			.calls('GET /api/v3/library/albums')
			.find((call) => call.query.get('limit') === '1' && call.query.has('rule_group'));
		expect(countCall?.query.get('sort')).toBeNull();
		expect(countCall?.query.get('order')).toBeNull();

		// Rule 1: Release year between 1990 and 1999.
		await sheet.getByRole('combobox', { name: 'Rule 1 field' }).selectOptions('year');
		await sheet.getByRole('combobox', { name: 'Rule 1 year operator' }).selectOptions('between');
		await sheet.getByRole('spinbutton', { name: 'Rule 1 start year' }).fill('1990');
		await sheet.getByRole('spinbutton', { name: 'Rule 1 end year' }).fill('1999');

		// Rule 2: Genre is not Holiday (cue says untagged albums).
		await sheet.getByRole('button', { name: 'Add rule' }).click();
		await sheet.getByRole('combobox', { name: 'Rule 2 field' }).selectOptions('genre');
		await sheet.getByRole('combobox', { name: 'Rule 2 genre operator' }).selectOptions('is_not');
		await expect.element(sheet.getByText('Includes untagged albums.')).toBeVisible();
		await sheet.getByRole('textbox', { name: 'Search genres' }).fill('hol');
		await expect
			.element(sheet.getByRole('button', { name: /Holiday/ }))
			.toHaveTextContent('2 albums');
		await sheet.getByRole('button', { name: /Holiday/ }).click();

		// Rule 3: Artist is Aurora.
		await sheet.getByRole('button', { name: 'Add rule' }).click();
		await sheet.getByRole('combobox', { name: 'Rule 3 field' }).selectOptions('artist');
		await sheet.getByRole('textbox', { name: 'Search artists' }).fill('Aur');
		await sheet.getByRole('button', { name: /Aurora/ }).click();

		await sheet.getByRole('button', { name: 'Apply' }).click();
		await expect.element(sheet).not.toBeInTheDocument();

		const expectedRuleGroup = JSON.stringify({
			match: 'all',
			rules: [
				{ field: 'year', op: 'between', min: 1990, max: 1999 },
				{ field: 'genre', op: 'is_not', value: 'Holiday' },
				{ field: 'artist', op: 'is', artist_id: 'artist-1' }
			]
		});
		await expect.poll(() => testPage.url.searchParams.get('rules')).toBe(expectedRuleGroup);
		await expect
			.element(page.getByRole('button', { name: 'Smart filters, 3 active' }))
			.toBeVisible();
		const strip = page.getByLabelText('Active smart filters');
		await expect.element(strip.getByText('Release year 1990-1999')).toBeVisible();
		await expect.element(strip.getByText('Genre is not Holiday')).toBeVisible();
		await expect.element(strip.getByText('Artist is Aurora')).toBeVisible();
		expect(strip.getByRole('button', { name: 'Save as smart playlist' }).elements()).toHaveLength(
			0
		);
		await expect
			.poll(() => api.calls('GET /api/v3/library/albums').at(-1)?.query.get('rule_group'))
			.toBe(expectedRuleGroup);
		await expect
			.poll(() => api.calls('GET /api/v3/library/albums/letters').at(-1)?.query.get('rule_group'))
			.toBe(expectedRuleGroup);

		// 390px phone hides the expanded strip (relying on the Rules toolbar badge) with zero horizontal overflow.
		await screen(390, 844);
		await expect.element(strip).not.toBeInTheDocument();
		await expect
			.element(page.getByRole('button', { name: 'Smart filters, 3 active' }))
			.toBeVisible();
		expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(window.innerWidth);
		await screen(1280, 900);

		view.unmount();

		// Bookmarked ?rules= URL skips remembered localStorage filters and hydrates retired artist names cleanly.
		localStorage.setItem(
			'library.filters.user-1.albums',
			JSON.stringify({ formats: 'mp3', rating: '3' })
		);
		const bookmarked = JSON.stringify({
			match: 'all',
			rules: [{ field: 'artist', op: 'is', artist_id: 'artist-old' }]
		});
		testPage.url = new URL(
			`http://localhost/library/albums?rules=${encodeURIComponent(bookmarked)}`
		);
		const apiBookmarked = fakeApi({
			'GET /api/v3/library/albums': {
				items: [album('a2', 'Filtered LP', 1997)],
				total: 1,
				next: null
			},
			'GET /api/v3/library/albums/formats': { items: [] },
			'GET /api/v3/library/artists/{id}': {
				id: 'artist-1',
				name: 'Aurora',
				artist_mbid: null,
				identity_state: 'local_only',
				album_count: 3,
				track_count: 10,
				led_track_count: 10,
				appearance_album_count: 0,
				appearance_track_count: 0,
				date_added: 1,
				art_missing: true,
				favorite: false,
				disambiguation: null
			}
		});
		const bookmarkedView = await renderWithQuery(AlbumsPage, {});
		await expect
			.element(page.getByLabelText('Active smart filters').getByText('Artist is Aurora'))
			.toBeVisible();
		expect(testPage.url.searchParams.get('formats')).toBeNull();
		expect(testPage.url.searchParams.get('rating')).toBeNull();
		const lastAlbumCall = apiBookmarked.calls('GET /api/v3/library/albums').at(-1);
		expect(lastAlbumCall?.query.get('rule_group')).toBe(bookmarked);
		expect(lastAlbumCall?.query.get('formats')).toBeNull();
		bookmarkedView.unmount();

		// Malformed or track-only ?rules= (`play_count`, `last_played`) is ignored silently on albums.
		for (const raw of [
			'%7Bbroken',
			encodeURIComponent(
				JSON.stringify({ match: 'all', rules: [{ field: 'play_count', op: 'at_least', value: 1 }] })
			),
			encodeURIComponent(
				JSON.stringify({ match: 'all', rules: [{ field: 'last_played', op: 'never' }] })
			)
		]) {
			localStorage.clear();
			testPage.url = new URL(`http://localhost/library/albums?rules=${raw}`);
			const apiBad = fakeApi({
				'GET /api/v3/library/albums': {
					items: [album('a1', 'All LP', 2024)],
					total: 1,
					next: null
				},
				'GET /api/v3/library/albums/formats': { items: [] }
			});
			const badView = await renderWithQuery(AlbumsPage, {});
			await expect.element(page.getByText('All LP')).toBeVisible();
			expect(apiBad.calls('GET /api/v3/library/albums').at(-1)?.query.get('rule_group')).toBeNull();
			await expect.element(page.getByLabelText('Active smart filters')).not.toBeInTheDocument();
			badView.unmount();
		}
	});

	it("mass-selects in In nobody's library (Select all + exclude, Shift+click, List view & 390px phone)", async () => {
		await screen(1280, 900);
		authStore.setUser({ ...authStore.user!, id: 'admin-1', role: 'admin' });
		testPage.url = new URL('http://localhost/library/albums?show=nobody&formats=flac');
		const nobodyItems = [
			album('a1', 'Alpha LP', 2020, { place: 'on_server' }),
			album('a2', 'Beta LP', 2021, { place: 'on_server' }),
			album('a3', 'Gamma LP', 2022, { place: 'on_server' }),
			album('a4', 'Delta LP', 2023, { place: 'on_server' })
		];
		const api = fakeApi({
			'GET /api/v3/library/albums': {
				items: nobodyItems,
				total: 4,
				next: null
			},
			'GET /api/v3/library/albums/formats': { items: [{ format: 'flac', album_count: 4 }] },
			'GET /api/v3/admin/users/library/albums/{album_id}': {
				people: [
					{
						user_id: 'u-ada',
						display_name: 'Ada',
						library_mode: 'own',
						place: 'on_server'
					}
				]
			},
			'POST /api/v3/admin/users/library/albums': {
				added: [{ user_id: 'u-ada', album_id: 'a1', place: 'yours' }]
			},
			'POST /api/v3/admin/users/library/albums/from-view': {
				albums: 3,
				users: 1,
				added: 3
			}
		});

		const view = await renderWithQuery(AlbumsPage, {});
		await expect.element(page.getByText('Alpha LP')).toBeVisible();

		// Sticky bar is visible immediately with Select all (4) and disabled primary button.
		const bar = page.getByRole('region', { name: 'Picked albums' });
		await expect.element(bar).toBeVisible();
		await expect.element(bar.getByText('None selected')).toBeVisible();
		await expect
			.element(bar.getByRole('button', { name: "Add to someone's library" }))
			.toBeDisabled();

		// Select all, untick one exception -> Select all stays reachable, dialog sends from-view.
		await bar.getByRole('button', { name: 'Select all (4)' }).click();
		await expect.element(bar.getByText('All 4 selected')).toBeVisible();
		await page.getByRole('checkbox', { name: 'Pick Beta LP' }).click();
		await expect.element(bar.getByText('3 of 4 selected')).toBeVisible();
		await expect.element(bar.getByRole('button', { name: 'Select all (4)' })).toBeVisible();

		await bar.getByRole('button', { name: "Add to someone's library" }).click();
		const dialog = page.getByRole('dialog', { name: "Add to someone's library" });
		await expect.element(dialog.getByText('3 of 4 matching albums')).toBeVisible();
		await dialog.getByRole('checkbox', { name: /Ada/ }).click();
		await dialog.getByRole('button', { name: 'Add for 1 person' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/admin/users/library/albums/from-view').length)
			.toBe(1);
		expect(api.calls('POST /api/v3/admin/users/library/albums/from-view')[0]?.body).toEqual({
			user_ids: ['u-ada'],
			filter: { formats: 'flac' },
			exclude_ids: ['a2']
		});
		await expect.element(bar.getByText('None selected')).toBeVisible();

		// Unticking every album after Select all resets allMatching and keeps Select all reachable;
		// re-picking one album sends explicit album_ids instead of from-view with N-1 exclusions.
		await bar.getByRole('button', { name: 'Select all (4)' }).click();
		for (const title of ['Alpha LP', 'Beta LP', 'Gamma LP', 'Delta LP']) {
			await page.getByRole('checkbox', { name: `Pick ${title}` }).click();
		}
		await expect.element(bar.getByText('None selected')).toBeVisible();
		await expect.element(bar.getByRole('button', { name: 'Select all (4)' })).toBeVisible();
		await page.getByRole('checkbox', { name: 'Pick Alpha LP' }).click();
		await expect.element(bar.getByText('1 selected')).toBeVisible();
		await bar.getByRole('button', { name: "Add to someone's library" }).click();
		const singleDialog = page.getByRole('dialog', { name: "Add to someone's library" });
		await singleDialog.getByRole('checkbox', { name: /Ada/ }).click();
		await singleDialog.getByRole('button', { name: 'Add for 1 person' }).click();
		await expect.poll(() => api.calls('POST /api/v3/admin/users/library/albums').length).toBe(1);
		expect(api.calls('POST /api/v3/admin/users/library/albums')[0]?.body).toEqual({
			album_ids: ['a1'],
			user_ids: ['u-ada']
		});

		// Shift+click range selection across 4 tiles -> dialog caps summary at 3 + ", and 1 more".
		await page.getByRole('checkbox', { name: 'Pick Alpha LP' }).click();
		await expect.element(bar.getByText('1 selected')).toBeVisible();
		await userEvent.click(page.getByRole('checkbox', { name: 'Pick Delta LP' }), {
			modifiers: ['Shift']
		});
		await expect.element(bar.getByText('4 selected')).toBeVisible();
		await bar.getByRole('button', { name: "Add to someone's library" }).click();
		const manyDialog = page.getByRole('dialog', { name: "Add to someone's library" });
		await expect
			.element(manyDialog.getByText(/4 albums.*Alpha LP, Beta LP, Gamma LP, and 1 more/))
			.toBeVisible();
		await manyDialog.getByRole('button', { name: 'Cancel' }).click();
		await bar.getByRole('button', { name: 'Clear' }).click();
		await expect.element(bar.getByText('None selected')).toBeVisible();

		// List view carries checkboxes and per-album action menu on desktop and 390px phone.
		await page.getByRole('button', { name: 'Show album list' }).click();
		const list = page.getByRole('table', { name: 'All albums' });
		await expect.element(list.getByRole('checkbox', { name: 'Pick Alpha LP' })).toBeVisible();
		const alphaMenu = list.getByLabelText('Actions for Alpha LP');
		await expect.element(alphaMenu).toBeVisible();
		await alphaMenu.click();
		await expect
			.element(page.getByRole('menuitem', { name: "Add to someone's library..." }))
			.toBeVisible();
		await expect
			.element(page.getByRole('menuitem', { name: 'Remove from server...' }))
			.toBeVisible();
		await userEvent.keyboard('{Escape}');
		await list.getByRole('checkbox', { name: 'Pick Alpha LP' }).click();
		await expect.element(bar.getByText('1 selected')).toBeVisible();

		// Browser Back/Forward across views clears picked selection so it never leaks to another view.
		testPage.url = new URL('http://localhost/library/albums?show=server&layout=list');
		await expect.element(page.getByRole('button', { name: 'Select', exact: true })).toBeVisible();
		testPage.url = new URL('http://localhost/library/albums?show=nobody&layout=list');
		await expect.element(bar.getByText('None selected')).toBeVisible();

		await screen(390, 844);
		await expect.element(list.getByRole('checkbox', { name: 'Pick Alpha LP' })).toBeVisible();
		await expect.element(list.getByLabelText('Actions for Alpha LP')).toBeVisible();
		expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(window.innerWidth);
		view.unmount();
	});

	it('filters Not in my library and bulk-adds or asks in On the server view', async () => {
		await screen(1280, 900);
		testPage.url = new URL('http://localhost/library/albums?show=server');
		const serverItems = [
			album('s1', 'Yours LP', 2020, { place: 'yours' }),
			album('s2', 'Server One', 2021, { place: 'on_server' }),
			album('s3', 'Server Two', 2022, { place: 'on_server' }),
			album('s4', 'Pending LP', 2023, { place: 'waiting' })
		];
		const api = fakeApi({
			'GET /api/v3/library/albums': ({ query }) => {
				if (query.get('view') === 'not_mine') {
					const notMine = serverItems.filter((item) =>
						authStore.restricted ? item.place !== 'yours' : item.place === 'on_server'
					);
					return { items: notMine, total: notMine.length, next: null };
				}
				return { items: serverItems, total: serverItems.length, next: null };
			},
			'GET /api/v3/library/albums/formats': { items: [] },
			'POST /api/v3/me/library/albums/from-view': { added: 2, waiting: 0 }
		});

		const view = await renderWithQuery(AlbumsPage, {});
		await expect.element(page.getByText('Server One')).toBeVisible();

		// Browse tiles stay clean before Select mode; Not in my library and Select carry aria-pressed.
		const notMineBtn = page.getByRole('button', { name: /Not in my library/ });
		await expect.element(notMineBtn).toBeVisible();
		await expect.element(notMineBtn).toHaveAttribute('aria-pressed', 'false');
		const selectBtn = page.getByRole('button', { name: 'Select', exact: true });
		await expect.element(selectBtn).toBeVisible();
		await expect.element(selectBtn).toHaveAttribute('aria-pressed', 'false');
		expect(page.getByRole('checkbox', { name: 'Pick Server One' }).elements()).toHaveLength(0);

		// Toggle Not in my library filter -> URL ?not_mine=1, aria-pressed=true, and view=not_mine query.
		await notMineBtn.click();
		await expect.poll(() => testPage.url.searchParams.get('not_mine')).toBe('1');
		await expect.element(notMineBtn).toHaveAttribute('aria-pressed', 'true');
		await expect.element(page.getByText('Yours LP')).not.toBeInTheDocument();
		await expect.element(page.getByText('Server One')).toBeVisible();

		// Enter Select mode, Select all, and Add to my library -> POST /api/v3/me/library/albums/from-view.
		await selectBtn.click();
		await expect
			.element(page.getByRole('button', { name: 'Selecting', exact: true }))
			.toHaveAttribute('aria-pressed', 'true');
		await expect.element(page.getByRole('checkbox', { name: 'Pick Server One' })).toBeVisible();
		const bar = page.getByRole('region', { name: 'Selected albums' });
		await bar.getByRole('button', { name: 'Select all (2)' }).click();
		await expect.element(bar.getByText('All 2 selected')).toBeVisible();
		await bar.getByRole('button', { name: 'Add to my library' }).click();
		await expect.poll(() => api.calls('POST /api/v3/me/library/albums/from-view').length).toBe(1);
		expect(api.calls('POST /api/v3/me/library/albums/from-view')[0]?.body).toEqual({
			filter: {},
			exclude_ids: []
		});
		view.unmount();

		// Restricted user sees "Ask to add" in Select mode; waiting rows stay untickable even when view=not_mine includes them.
		authStore.setUser({
			...authStore.user!,
			library_mode: 'own',
			adds_need_approval: true
		});
		testPage.url = new URL('http://localhost/library/albums?show=server');
		const restrictedView = await renderWithQuery(AlbumsPage, {});
		await expect.element(page.getByText('Server One')).toBeVisible();
		await page.getByRole('button', { name: 'Select', exact: true }).click();
		const restrictedBar = page.getByRole('region', { name: 'Selected albums' });
		await expect.element(restrictedBar.getByRole('button', { name: 'Ask to add' })).toBeVisible();
		// Non-selectable tiles keep no checkbox while on_server tiles show checkboxes.
		await expect.element(page.getByRole('checkbox', { name: 'Pick Server One' })).toBeVisible();
		expect(page.getByRole('checkbox', { name: 'Pick Yours LP' }).elements()).toHaveLength(0);
		expect(page.getByRole('checkbox', { name: 'Pick Pending LP' }).elements()).toHaveLength(0);
		restrictedView.unmount();

		// When 0 albums are unowned (e.g. whole library with nothing removed), hide Not in my library and Select.
		authStore.setUser({
			...authStore.user!,
			library_mode: 'whole',
			adds_need_approval: false
		});
		testPage.url = new URL('http://localhost/library/albums?show=server');
		fakeApi({
			'GET /api/v3/library/albums': ({ query }) => {
				if (query.get('view') === 'not_mine') {
					return { items: [], total: 0, next: null };
				}
				return { items: [album('s1', 'Yours LP', 2020, { place: 'yours' })], total: 1, next: null };
			},
			'GET /api/v3/library/albums/formats': { items: [] }
		});
		const wholeView = await renderWithQuery(AlbumsPage, {});
		await expect.element(page.getByText('Yours LP')).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: /Not in my library/ }))
			.not.toBeInTheDocument();
		await expect
			.element(page.getByRole('button', { name: 'Select', exact: true }))
			.not.toBeInTheDocument();
		wholeView.unmount();
	});
});
