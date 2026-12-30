import { page, userEvent } from 'vitest/browser';
import { beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { queryClient } from '$lib/queries/QueryClient';

vi.mock('$app/state', async () => ({ page: (await import('$lib/test/page.svelte')).testPage }));
vi.mock('$app/navigation', async () => ({
	goto: (await import('$lib/test/page.svelte')).testGoto
}));

import TracksPage from './+page.svelte';
import { makeTrack, signInAs, type LibraryTrack } from '$lib/test/fixtures';
import { testGoto, testPage } from '$lib/test/page.svelte';
import { authStore } from '$lib/stores/authStore.svelte';

type TrackPage = RouteData<'GET /api/v3/library/tracks'>;

function track(id: string, title: string, artist: string): LibraryTrack {
	return makeTrack({
		id,
		title,
		album_id: `album-${id}`,
		album_title: `Album ${id}`,
		artist_id: null,
		artist_name: artist,
		album_artist_id: null,
		album_artist_name: artist,
		year: null,
		duration_seconds: 200,
		art_missing: false
	});
}

// The track list's format counts come from the library totals.
const stats: RouteData<'GET /api/v3/library/stats'> = {
	total_albums: 1,
	total_artists: 1,
	total_tracks: 1,
	total_size_bytes: 1,
	format_breakdown: { FLAC: 1 },
	lossless_tracks: 1,
	your_plays: 0,
	favorite_albums: 0,
	favorite_artists: 0,
	favorite_tracks: 0,
	check_count: 0,
	guess_count: 0,
	local_only_count: 0,
	looks_wrong_count: 0,
	review_count: 0,
	not_found_count: 0
};

const date = (seconds: number) =>
	new Intl.DateTimeFormat(undefined, { dateStyle: 'medium' }).format(seconds * 1000);

async function screen(width: number, height: number): Promise<void> {
	const [before, beforeHeight] = [window.innerWidth, window.innerHeight];
	await page.viewport(width, height);
	onTestFinished(() => page.viewport(before, beforeHeight));
}

beforeEach(async () => {
	await page.viewport(1280, 800);
	queryClient.clear();
	localStorage.clear();
	testPage.url = new URL('http://localhost/library/tracks');
	signInAs('user');
});

describe('library tracks page', () => {
	it('shows and sorts server-wide plays for an administrator with phone labels and canonical order', async () => {
		await screen(1280, 800);
		authStore.setUser({ ...authStore.user!, role: 'admin' });
		testPage.url = new URL('http://localhost/library/tracks?columns=plays,serverPlays,lastPlayed');
		const api = fakeApi({
			'GET /api/v3/library/tracks': {
				items: [track('t1', 'First Song', 'Aurora')],
				total: 1,
				next: null,
				play_stats: { t1: { play_count: 7, last_played: null } },
				server_plays: { t1: 123 }
			},
			'GET /api/v3/library/tracks/letters': { letters: [] },
			'GET /api/v3/library/stats': stats
		});
		await renderWithQuery(TracksPage, {});
		const list = page.getByRole('table', { name: 'All tracks' });
		await expect.element(list.getByRole('cell', { name: '7', exact: true })).toBeVisible();
		await expect.element(list.getByRole('cell', { name: '123', exact: true })).toBeVisible();
		expect(api.calls('GET /api/v3/library/tracks').at(-1)?.query.get('include_server_plays')).toBe(
			'true'
		);

		// Dropdown lists Most played on server above Least played on server.
		const select = page.getByRole('combobox', { name: 'Sort tracks' });
		const optionLabels = [...select.element().querySelectorAll('option')].map((o) =>
			o.textContent?.trim()
		);
		const mostIdx = optionLabels.indexOf('Most played on server');
		const leastIdx = optionLabels.indexOf('Least played on server');
		expect(mostIdx).toBeGreaterThan(-1);
		expect(leastIdx).toBe(mostIdx + 1);

		// Canonical order in Columns menu matches table header order (My plays, Server plays, Last played).
		await expect.element(list.getByRole('columnheader').nth(1)).toHaveTextContent('My plays');
		await expect.element(list.getByRole('columnheader').nth(2)).toHaveTextContent('Server plays');
		await expect.element(list.getByRole('columnheader').nth(3)).toHaveTextContent('Last played');
		const beforeQueries = api.calls('GET /api/v3/library/tracks').map((c) => c.query.toString());
		const beforeLast = beforeQueries.at(-1);
		await page.getByRole('button', { name: 'Columns' }).click();
		const checkboxes = page.getByRole('checkbox');
		await expect.element(checkboxes.nth(8)).toHaveAccessibleName('My plays');
		await expect.element(checkboxes.nth(9)).toHaveAccessibleName('Server plays');
		await expect.element(checkboxes.nth(10)).toHaveAccessibleName('Last played');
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
					.calls('GET /api/v3/library/tracks')
					.map((c) => c.query.toString())
					.slice(beforeQueries.length - 1)
			)
		).toEqual(new Set([beforeLast]));

		await list.getByRole('button', { name: 'Server plays' }).click();
		await expect.poll(() => testPage.url.searchParams.get('sort')).toBe('server-plays-desc');
		await expect
			.poll(() => api.calls('GET /api/v3/library/tracks').at(-1)?.query.get('sort'))
			.toBe('server_plays');
		expect(api.calls('GET /api/v3/library/tracks').at(-1)?.query.get('order')).toBe('desc');

		// Phone layout labels Server plays explicitly (never a bare number).
		await screen(390, 844);
		const play = page.getByRole('button', { name: 'Play First Song' });
		await expect.element(play).toHaveTextContent('7 plays · Server plays 123 · Never played');
		expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(window.innerWidth);
	});

	it('ignores server-wide columns and ordering in a regular listener link', async () => {
		// An admin's kept order on a shared browser is not the listener's either.
		localStorage.setItem(
			'library.filters.user-1.track-sort',
			JSON.stringify({ sort: 'server-plays-desc' })
		);
		testPage.url = new URL(
			'http://localhost/library/tracks?columns=serverPlays,plays&sort=server-plays-desc'
		);
		const api = fakeApi({
			'GET /api/v3/library/tracks': {
				items: [track('t1', 'First Song', 'Aurora')],
				total: 1,
				next: null,
				play_stats: { t1: { play_count: 7, last_played: null } }
			},
			'GET /api/v3/library/stats': stats
		});
		await renderWithQuery(TracksPage, {});
		await expect.element(page.getByText('7', { exact: true })).toBeVisible();
		await expect
			.element(page.getByRole('columnheader', { name: 'Server plays' }))
			.not.toBeInTheDocument();
		const query = api.calls('GET /api/v3/library/tracks').at(-1)?.query;
		expect(query?.get('sort')).toBe('date_added');
		expect(query?.get('include_server_plays')).toBeNull();
		expect(query?.get('include_play_stats')).toBe('true');
	});

	it('keeps track context, sorting and actions in a compact list', async () => {
		await screen(390, 844);
		testPage.url = new URL(
			'http://localhost/library/tracks?columns=artist,album,format,duration,position,rating,plays,lastPlayed,added'
		);
		fakeApi({
			'GET /api/v3/library/tracks': {
				items: [
					{
						...track('t1', 'First Song', 'Aurora'),
						disc_number: 2,
						track_number: 3,
						date_added: 1_700_000_000
					}
				],
				total: 1,
				next: null,
				play_stats: { t1: { play_count: 12, last_played: 1_725_000_000 } }
			},
			'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: { t1: 4 } },
			'GET /api/v3/library/stats': stats
		});
		await renderWithQuery(TracksPage, {});
		await expect.element(page.getByText('Aurora · Album t1')).toBeVisible();
		await expect.element(page.getByRole('combobox', { name: 'Sort tracks' })).toBeVisible();
		const play = page.getByRole('button', { name: 'Play First Song' });
		await expect.element(play).toBeVisible();
		await expect
			.element(play)
			.toHaveTextContent(
				`FLAC · 3:20 · Disc 2, track 3 · 12 plays · Played ${date(1_725_000_000)} · Added ${date(1_700_000_000)}`
			);
		await expect
			.element(page.getByRole('group', { name: 'First Song: 4 of 5 stars' }))
			.toBeVisible();
		expect(play.element().textContent).not.toContain('—');
		const cell = play.element().parentElement;
		expect(cell?.nextElementSibling?.getBoundingClientRect().right).toBeLessThanOrEqual(
			window.innerWidth
		);
		expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(window.innerWidth);
	});

	it('toggles columns, loads play stats and ratings, sorts descending and remembers columns', async () => {
		await screen(1280, 800);
		const api = fakeApi({
			'GET /api/v3/library/tracks': ({ query }): TrackPage => ({
				items: [
					{
						...track('t1', 'First Song', 'Aurora'),
						disc_number: 2,
						track_number: 3,
						date_added: 1_700_000_000
					},
					{
						...track('t2', 'Second Song', 'Boreal'),
						disc_number: 1,
						track_number: 2,
						date_added: null
					}
				],
				total: 2,
				next: null,
				...(query.get('include_play_stats') === 'true'
					? {
							play_stats: {
								t1: { play_count: 12, last_played: 1_725_000_000 },
								t2: { play_count: 0, last_played: null }
							}
						}
					: {})
			}),
			'GET /api/v3/library/tracks/letters': { letters: [{ key: 'A', position: 0, count: 2 }] },
			'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: { t1: 4 } },
			'GET /api/v3/library/stats': stats
		});
		await renderWithQuery(TracksPage, {});

		const list = page.getByRole('table', { name: 'All tracks' });
		const sortMenu = page.getByRole('combobox', { name: 'Sort tracks' });
		await expect.element(list.getByText('First Song')).toBeVisible();
		await expect.element(sortMenu).toBeVisible();
		await expect.element(sortMenu).toHaveValue('recent');
		expect(api.calls('GET /api/v3/library/tracks').at(-1)?.query.has('include_play_stats')).toBe(
			false
		);
		expect(api.calls('POST /api/v3/ratings/lookup')).toHaveLength(0);

		await page.getByRole('button', { name: 'Columns' }).click();
		await page.getByRole('checkbox', { name: 'Disc / track', exact: true }).click();
		await page.getByRole('checkbox', { name: 'My rating', exact: true }).click();
		await page.getByRole('checkbox', { name: 'My plays', exact: true }).click();
		await page.getByRole('checkbox', { name: 'Last played', exact: true }).click();
		await userEvent.keyboard('{Escape}');

		await expect
			.poll(() => api.calls('GET /api/v3/library/tracks').at(-1)?.query.get('include_play_stats'))
			.toBe('true');
		await expect.poll(() => api.calls('POST /api/v3/ratings/lookup').length).toBeGreaterThan(0);

		await expect.element(list.getByRole('cell', { name: '2 / 3', exact: true })).toBeVisible();
		await expect
			.element(list.getByRole('group', { name: 'First Song: 4 of 5 stars' }))
			.toBeVisible();
		await expect.element(list.getByRole('group', { name: 'Second Song: not rated' })).toBeVisible();
		await expect.element(list.getByRole('cell', { name: '12', exact: true })).toBeVisible();
		await expect
			.element(list.getByRole('cell', { name: date(1_725_000_000), exact: true }))
			.toBeVisible();
		await expect.element(list.getByRole('cell', { name: 'Never', exact: true })).toBeVisible();
		await expect.element(list.getByRole('cell', { name: 'Unknown', exact: true })).toBeVisible();
		expect(list.element().textContent).not.toContain('—');

		// Clicking a heading sorts ascending, and a second click reverses to descending.
		await list.getByRole('button', { name: 'Artist', exact: true }).click();
		await expect
			.element(list.getByRole('columnheader', { name: 'Artist' }))
			.toHaveAttribute('aria-sort', 'ascending');
		await expect.element(sortMenu).toHaveValue('artist');
		await expect
			.poll(() => api.calls('GET /api/v3/library/tracks/letters').at(-1)?.query.get('sort'))
			.toBe('artist');
		expect(
			api.calls('GET /api/v3/library/tracks/letters').at(-1)?.query.has('include_play_stats')
		).toBe(false);

		await list.getByRole('button', { name: 'Artist', exact: true }).click();
		await expect
			.element(list.getByRole('columnheader', { name: 'Artist' }))
			.toHaveAttribute('aria-sort', 'descending');
		await expect.element(sortMenu).toHaveValue('artist-desc');
		await expect
			.poll(() => api.calls('GET /api/v3/library/tracks').at(-1)?.query.get('order'))
			.toBe('desc');

		expect(JSON.parse(localStorage.getItem('library.filters.user-1.tracks') ?? '{}')).toEqual({
			columns: 'artist,album,format,duration,position,rating,plays,lastPlayed,added'
		});
		expect(JSON.parse(localStorage.getItem('library.filters.user-1.track-sort') ?? '{}')).toEqual({
			sort: 'artist-desc'
		});
	});

	it('sorts by artist, reading the list from its first position', async () => {
		const api = fakeApi({
			'GET /api/v3/library/tracks': {
				items: [track('t1', 'First Song', 'Aurora')],
				total: 1,
				next: null
			},
			'GET /api/v3/library/tracks/letters': { letters: [{ key: 'A', position: 0, count: 1 }] },
			'GET /api/v3/library/stats': stats
		});
		await renderWithQuery(TracksPage, {});

		await expect.element(page.getByText('First Song')).toBeVisible();
		await userEvent.click(page.getByRole('button', { name: 'Artist', exact: true }));
		await expect
			.poll(() => api.calls('GET /api/v3/library/tracks').at(-1)?.query.get('sort'))
			.toBe('artist');
		const sorted = api.calls('GET /api/v3/library/tracks').at(-1);
		expect(sorted?.query.get('order')).toBe('asc');
		expect(sorted?.query.get('offset')).toBe('0');
		expect(sorted?.query.has('after')).toBe(false);
		await expect
			.poll(() => api.calls('GET /api/v3/library/tracks/letters').at(-1)?.query.get('sort'))
			.toBe('artist');
	});

	it('draws 50,000 tracks as one list, mounting only the rows near the screen', async () => {
		fakeApi({
			'GET /api/v3/library/tracks': ({ query }): TrackPage => {
				const offset = Number(query.get('offset') ?? 0);
				const count = Math.max(0, Math.min(Number(query.get('limit')), 50000 - offset));
				return {
					items: Array.from({ length: count }, (_, i) =>
						track(`t${offset + i}`, `Track ${offset + i}`, 'Aurora')
					),
					total: 50000,
					next: null
				};
			},
			'GET /api/v3/library/stats': stats
		});
		await renderWithQuery(TracksPage, {});
		const list = page.getByRole('table', { name: 'All tracks' });
		await expect.element(list).toHaveAttribute('aria-rowcount', '50001');

		const box = list.element().parentElement as HTMLElement;
		window.scrollTo(0, box.getBoundingClientRect().top + window.scrollY + box.offsetHeight * 0.6);
		// The rows there load and paint on a later frame.
		await expect
			.poll(() => document.querySelector('[aria-label="Play Track 30000"]'), {
				timeout: 5000,
				interval: 100
			})
			.not.toBeNull();

		const rows = [...list.element().querySelectorAll('[role="row"]')];
		// Two screens of rows: the one in view and half a screen either side.
		expect(rows.length).toBeLessThanOrEqual(Math.ceil((window.innerHeight * 2) / 64) + 2);
		expect(list.element().querySelectorAll('*').length).toBeLessThan(5000);
		const onScreen = rows.filter((row) => {
			const rect = row.getBoundingClientRect();
			return rect.top >= 0 && rect.bottom <= window.innerHeight;
		});
		expect(onScreen.length).toBeGreaterThan(0);
		for (const row of onScreen) {
			const position = Number(row.getAttribute('aria-rowindex')) - 2;
			expect(Math.abs(position - 30000)).toBeLessThan(window.innerHeight / 32);
			expect(row.textContent).toContain(`Track ${position}`);
		}
		window.scrollTo(0, 0);
	});

	it('plays from the pressed row by its position in the list', async () => {
		const api = fakeApi({
			'GET /api/v3/library/tracks': ({ query }): TrackPage => {
				const offset = Number(query.get('offset') ?? 0);
				return {
					items: Array.from({ length: 3 }, (_, i) =>
						track(`t${offset + i}`, `Track ${offset + i}`, 'Aurora')
					),
					total: 3,
					next: null
				};
			},
			'GET /api/v3/library/tracks/{id}/loudness': apiError(404, 'NOT_FOUND', 'No loudness'),
			'GET /api/v3/library/stats': stats
		});
		await renderWithQuery(TracksPage, {});

		await page.getByRole('button', { name: 'Play Track 2' }).click();
		await expect
			.poll(() =>
				api.calls('GET /api/v3/library/tracks').some((call) => call.query.get('offset') === '2')
			)
			.toBe(true);
		const started = api
			.calls('GET /api/v3/library/tracks')
			.find((call) => call.query.get('offset') === '2');
		expect(started?.query.get('limit')).toBe('500');

		// On the server view, a restricted person's songs off their library don't play.
		authStore.setUser({ ...authStore.user!, adds_need_approval: true, library_mode: 'own' });
		api.use({
			'GET /api/v3/library/tracks': {
				items: [{ ...track('s1', 'Server Song', 'Aurora'), place: 'on_server' }],
				total: 1,
				next: null
			}
		});
		await page.getByRole('radio', { name: 'On the server' }).click();
		await expect.element(page.getByRole('button', { name: 'Play Server Song' })).toBeDisabled();
		expect(page.getByRole('button', { name: 'Play all tracks' }).elements()).toHaveLength(0);

		// Its menu asks for the song alone.
		api.use({ 'POST /api/v3/me/library/tracks': { tracks: [{ id: 's1', place: 'waiting' }] } });
		await page.getByLabelText('More actions').click();
		await page.getByRole('menuitem', { name: 'Ask to add' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/me/library/tracks').map((call) => call.body))
			.toEqual([{ track_ids: ['s1'] }]);
	});

	it('sorts by album, A to Z', async () => {
		const api = fakeApi({
			'GET /api/v3/library/tracks': {
				items: [track('t1', 'First Song', 'Aurora')],
				total: 1,
				next: null
			},
			'GET /api/v3/library/tracks/letters': { letters: [] },
			'GET /api/v3/library/stats': stats
		});
		await renderWithQuery(TracksPage, {});

		await expect.element(page.getByText('First Song')).toBeVisible();
		await userEvent.click(page.getByRole('button', { name: 'Album', exact: true }));
		await expect
			.poll(() => api.calls('GET /api/v3/library/tracks').at(-1)?.query.get('sort'))
			.toBe('album');
		expect(api.calls('GET /api/v3/library/tracks').at(-1)?.query.get('order')).toBe('asc');
	});

	it('sends the format and rating filters and the kept sort, and keeps them for the next visit', async () => {
		localStorage.setItem('library.filters.user-1.track-sort', JSON.stringify({ sort: 'title' }));
		const api = fakeApi({
			'GET /api/v3/library/tracks': (): TrackPage => ({
				items: [track('t1', 'First Song', 'Aurora')],
				total: 1,
				next: null
			}),
			'GET /api/v3/library/tracks/letters': { letters: [] },
			'GET /api/v3/library/stats': stats
		});
		testPage.url = new URL(
			'http://localhost/library/tracks?formats=flac&format_mode=without&rating=4&rating_mode=at_most'
		);
		await renderWithQuery(TracksPage, {});

		await expect.element(page.getByText('First Song')).toBeVisible();
		const sent = api.calls('GET /api/v3/library/tracks').at(-1)?.query;
		expect(sent?.get('formats')).toBe('flac');
		expect(sent?.get('format_mode')).toBe('without');
		expect(sent?.get('rating')).toBe('4');
		expect(sent?.get('rating_mode')).toBe('at_most');
		expect([sent?.get('sort'), sent?.get('order')]).toEqual(['title', 'asc']);
		await expect.element(page.getByRole('combobox', { name: 'Sort tracks' })).toHaveValue('title');
		expect(JSON.parse(localStorage.getItem('library.filters.user-1.tracks') ?? '{}')).toEqual({
			formats: 'flac',
			format_mode: 'without',
			rating: '4',
			rating_mode: 'at_most'
		});
	});

	it('builds and applies smart rules across tracks, letters, shuffle, dirty-close, and phone layout', async () => {
		await screen(1280, 800);
		testPage.url = new URL('http://localhost/library/tracks?sort=title');
		const api = fakeApi({
			'GET /api/v3/library/tracks': ({ query }): TrackPage => {
				const hasRules = query.has('rule_group');
				return {
					items: hasRules
						? [track('t2', 'Filtered Cut', 'Aurora')]
						: [track('t1', 'All Song', 'Aurora'), track('t2', 'Filtered Cut', 'Aurora')],
					total: hasRules ? 1 : 2,
					next: null
				};
			},
			'GET /api/v3/library/tracks/letters': { letters: [{ key: 'F', position: 0, count: 1 }] },
			'GET /api/v3/library/genres': {
				items: [
					{ name: 'Indie rock', track_count: 42, album_count: 4 },
					{ name: 'Holiday', track_count: 14, album_count: 2 }
				]
			},
			'GET /api/v3/library/tracks/{id}/loudness': apiError(404, 'NOT_FOUND', 'No loudness'),
			'GET /api/v3/library/stats': stats
		});
		await renderWithQuery(TracksPage, {});

		await expect.element(page.getByText('All Song')).toBeVisible();
		await page.getByRole('button', { name: 'Smart filters' }).click();

		const sheet = page.getByRole('dialog', { name: 'Smart filters' });
		await expect.element(sheet).toBeVisible();
		// Live match count updates via debounced GET /api/v3/library/tracks?limit=1&rule_group=...
		// without carrying the page's sort/order/seed params.
		await expect.element(sheet.getByText('1 track matches')).toBeVisible();
		const countCall = api
			.calls('GET /api/v3/library/tracks')
			.find((call) => call.query.get('limit') === '1' && call.query.has('rule_group'));
		expect(countCall?.query.get('sort')).toBeNull();
		expect(countCall?.query.get('order')).toBeNull();
		expect(countCall?.query.get('seed')).toBeNull();

		// Dirty-close guard: editing a rule and clicking Cancel asks before discarding.
		await sheet.getByRole('combobox', { name: 'Rule 1 star rating' }).selectOptions('5');
		await sheet.getByRole('button', { name: 'Cancel' }).click();
		const confirm = page.getByRole('dialog', { name: 'Discard unsaved filter changes?' });
		await expect.element(confirm).toBeVisible();
		await confirm.getByRole('button', { name: 'Keep editing' }).click();
		await expect.element(sheet).toBeVisible();

		// Add a second rule: incomplete Genre rule reveals inline validation error on Apply.
		await sheet.getByRole('button', { name: 'Add rule' }).click();
		await sheet.getByRole('combobox', { name: 'Rule 2 field' }).selectOptions('genre');
		await sheet.getByRole('combobox', { name: 'Rule 2 genre operator' }).selectOptions('is_not');
		await expect.element(sheet.getByText('Includes untagged tracks.')).toBeVisible();
		await sheet.getByRole('button', { name: 'Apply' }).click();
		await expect.element(sheet.getByRole('alert')).toHaveTextContent('Choose a genre.');
		await expect.element(sheet).toBeVisible();
		await sheet.getByRole('textbox', { name: 'Search genres' }).fill('hol');
		await sheet.getByRole('button', { name: /Holiday/ }).click();

		// Add a third rule: Track year between, checking invalid reversed range alert before fixing.
		await sheet.getByRole('button', { name: 'Add rule' }).click();
		await sheet.getByRole('combobox', { name: 'Rule 3 field' }).selectOptions('year');
		await sheet.getByRole('combobox', { name: 'Rule 3 year operator' }).selectOptions('between');
		await sheet.getByRole('spinbutton', { name: 'Rule 3 start year' }).fill('2005');
		await sheet.getByRole('spinbutton', { name: 'Rule 3 end year' }).fill('1999');
		await sheet.getByRole('button', { name: 'Apply' }).click();
		await expect
			.element(sheet.getByRole('alert'))
			.toHaveTextContent('Start year must be 1999 or earlier.');
		await sheet.getByRole('spinbutton', { name: 'Rule 3 start year' }).fill('1990');

		// Add a fourth rule: My plays (`at_least` rejects 0, then `between` 1-5).
		await sheet.getByRole('button', { name: 'Add rule' }).click();
		await sheet.getByRole('combobox', { name: 'Rule 4 field' }).selectOptions('play_count');
		await sheet.getByRole('spinbutton', { name: 'Rule 4 play count' }).fill('0');
		await sheet.getByRole('button', { name: 'Apply' }).click();
		await expect
			.element(sheet.getByRole('alert'))
			.toHaveTextContent('Enter a play count of at least 1.');
		await sheet
			.getByRole('combobox', { name: 'Rule 4 play count operator' })
			.selectOptions('between');
		await sheet.getByRole('spinbutton', { name: 'Rule 4 minimum plays' }).fill('1');
		await sheet.getByRole('spinbutton', { name: 'Rule 4 maximum plays' }).fill('5');

		// Add a fifth rule: Last played (`not_in_last` shows never-played cue; `never` hides days).
		await sheet.getByRole('button', { name: 'Add rule' }).click();
		await sheet.getByRole('combobox', { name: 'Rule 5 field' }).selectOptions('last_played');
		await expect.element(sheet.getByText('Includes never-played tracks.')).toBeVisible();
		await sheet
			.getByRole('combobox', { name: 'Rule 5 last played operator' })
			.selectOptions('never');
		await expect
			.element(sheet.getByRole('spinbutton', { name: 'Rule 5 days' }))
			.not.toBeInTheDocument();
		await expect.element(sheet.getByText('Includes never-played tracks.')).not.toBeInTheDocument();
		await sheet
			.getByRole('combobox', { name: 'Rule 5 last played operator' })
			.selectOptions('not_in_last');
		await expect.element(sheet.getByText('Includes never-played tracks.')).toBeVisible();
		await sheet.getByRole('spinbutton', { name: 'Rule 5 days' }).fill('90');

		await sheet.getByRole('button', { name: 'Apply' }).click();
		await expect.element(sheet).not.toBeInTheDocument();

		const expectedRuleGroup = JSON.stringify({
			match: 'all',
			rules: [
				{ field: 'rating', op: 'at_least', value: 5 },
				{ field: 'genre', op: 'is_not', value: 'Holiday' },
				{ field: 'year', op: 'between', min: 1990, max: 1999 },
				{ field: 'play_count', op: 'between', min: 1, max: 5 },
				{ field: 'last_played', op: 'not_in_last', days: 90 }
			]
		});
		await expect.poll(() => testPage.url.searchParams.get('rules')).toBe(expectedRuleGroup);
		await expect
			.element(page.getByRole('button', { name: 'Smart filters, 5 active' }))
			.toBeVisible();
		await expect.element(page.getByText('Match all')).toBeVisible();
		await expect.element(page.getByText('5+ stars')).toBeVisible();
		await expect.element(page.getByText('Genre is not Holiday')).toBeVisible();
		await expect.element(page.getByText('Track year 1990-1999')).toBeVisible();
		await expect.element(page.getByText('Played 1-5 times')).toBeVisible();
		await expect.element(page.getByText('Not played in 90 days')).toBeVisible();

		await expect
			.poll(() => api.calls('GET /api/v3/library/tracks').at(-1)?.query.get('rule_group'))
			.toBe(expectedRuleGroup);
		await expect
			.poll(() => api.calls('GET /api/v3/library/tracks/letters').at(-1)?.query.get('rule_group'))
			.toBe(expectedRuleGroup);

		// Shuffle sends the active rule_group too.
		await page.getByRole('button', { name: 'Shuffle all tracks' }).click();
		await expect
			.poll(() =>
				api
					.calls('GET /api/v3/library/tracks')
					.some(
						(call) =>
							call.query.get('sort') === 'random' &&
							call.query.get('rule_group') === expectedRuleGroup
					)
			)
			.toBe(true);

		// Phone 390px hides the expanded strip (relying on the Rules toolbar badge) with zero horizontal overflow.
		await screen(390, 844);
		await expect.element(page.getByLabelText('Active smart filters')).not.toBeInTheDocument();
		await expect
			.element(page.getByRole('button', { name: 'Smart filters, 5 active' }))
			.toBeVisible();
		expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(window.innerWidth);
		await screen(1280, 900);

		// Removing pills narrows then clears ?rules= and unmounts the strip.
		await page.getByRole('button', { name: 'Remove Not played in 90 days' }).click();
		await page.getByRole('button', { name: 'Remove Played 1-5 times' }).click();
		await page.getByRole('button', { name: 'Remove Track year 1990-1999' }).click();
		await page.getByRole('button', { name: 'Remove Genre is not Holiday' }).click();
		await expect
			.poll(() => testPage.url.searchParams.get('rules'))
			.toBe(
				JSON.stringify({ match: 'all', rules: [{ field: 'rating', op: 'at_least', value: 5 }] })
			);
		await page.getByRole('button', { name: 'Remove 5+ stars' }).click();
		await expect.poll(() => testPage.url.searchParams.get('rules')).toBeNull();
		await expect.element(page.getByText('Match all')).not.toBeInTheDocument();
	});

	it('keeps bookmarked ?rules= URLs free of remembered localStorage filters and ignores malformed ?rules=', async () => {
		localStorage.setItem(
			'library.filters.user-1.tracks',
			JSON.stringify({ formats: 'mp3', rating: '3' })
		);
		const bookmarked = JSON.stringify({
			match: 'all',
			rules: [{ field: 'artist', op: 'is', artist_id: 'a-retired' }]
		});
		testPage.url = new URL(
			`http://localhost/library/tracks?rules=${encodeURIComponent(bookmarked)}`
		);
		const api = fakeApi({
			'GET /api/v3/library/tracks': {
				items: [track('t1', 'First Song', 'Aurora')],
				total: 1,
				next: null
			},
			'GET /api/v3/library/artists/{id}': {
				id: 'a-live',
				name: 'Aurora',
				artist_mbid: null,
				identity_state: 'local_only',
				album_count: 1,
				track_count: 1,
				led_track_count: 1,
				appearance_album_count: 0,
				appearance_track_count: 0,
				date_added: 1,
				disambiguation: null,
				favorite: false,
				art_missing: true
			},
			'GET /api/v3/library/stats': stats
		});
		const view = await renderWithQuery(TracksPage, {});

		const strip = page.getByLabelText('Active smart filters');
		await expect.element(strip.getByText('Artist is Aurora')).toBeVisible();
		expect(strip.element().querySelector('img')).toBeNull();
		expect(testPage.url.searchParams.get('formats')).toBeNull();
		expect(testPage.url.searchParams.get('rating')).toBeNull();
		const lastTrackCall = api.calls('GET /api/v3/library/tracks').at(-1);
		expect(lastTrackCall?.query.get('rule_group')).toBe(bookmarked);
		expect(lastTrackCall?.query.get('formats')).toBeNull();
		expect(lastTrackCall?.query.get('rating')).toBeNull();

		view.unmount();

		// Malformed ?rules= is ignored silently without throwing or looping navigation.
		queryClient.clear();
		localStorage.clear();
		testPage.url = new URL('http://localhost/library/tracks?rules=%7Bbroken');
		const apiBad = fakeApi({
			'GET /api/v3/library/tracks': {
				items: [track('t1', 'First Song', 'Aurora')],
				total: 1,
				next: null
			},
			'GET /api/v3/library/stats': stats
		});
		await renderWithQuery(TracksPage, {});
		await expect.element(page.getByText('First Song')).toBeVisible();
		expect(testPage.url.searchParams.get('rules')).toBe('{broken');
		expect(apiBad.calls('GET /api/v3/library/tracks').at(-1)?.query.get('rule_group')).toBeNull();
		await expect.element(page.getByText('Match all')).not.toBeInTheDocument();
	});

	it('saves active smart rules as a smart playlist, auto-seeding Favourite Tracks and warning on unsaved toolbar filters', async () => {
		await screen(1280, 800);
		const rulesAll = JSON.stringify({
			match: 'all',
			rules: [{ field: 'rating', op: 'at_least', value: 4 }]
		});
		testPage.url = new URL(
			`http://localhost/library/tracks?favorites=1&formats=flac&rules=${encodeURIComponent(rulesAll)}`
		);
		const api = fakeApi({
			'GET /api/v3/library/tracks': {
				items: [track('t1', 'Starred Cut', 'Aurora')],
				total: 1,
				next: null
			},
			'GET /api/v3/library/stats': stats,
			'POST /api/v3/smart-playlists': ({ body }) => {
				const payload = body as {
					name: string;
					rule_group: RouteData<'GET /api/v3/smart-playlists'>[number]['rule_group'];
					sort: RouteData<'GET /api/v3/smart-playlists'>[number]['sort'];
					order: RouteData<'GET /api/v3/smart-playlists'>[number]['order'];
					limit?: number | null;
				};
				return {
					id: 'saved-fav-cut',
					name: payload.name,
					revision: 1,
					rule_group: payload.rule_group,
					sort: payload.sort,
					order: payload.order,
					limit: payload.limit ?? null,
					track_count: 1,
					cover_urls: [],
					artist_names: {}
				};
			}
		});
		const view = await renderWithQuery(TracksPage, {});

		await page.getByRole('button', { name: 'Save as smart playlist' }).click();
		const dialog = page.getByRole('dialog', { name: 'New smart playlist' });
		await expect.element(dialog).toBeVisible();
		// Toolbar format filter triggers amber notice; favorites=1 auto-prepends Favourite rule.
		await expect
			.element(
				dialog.getByText(
					'Search, format, and toolbar filters are not saved - only the rules below are saved.'
				)
			)
			.toBeVisible();
		await expect.element(dialog.getByText('2 / 16 rules')).toBeVisible();
		await dialog.getByRole('textbox', { name: 'Playlist name' }).fill('Fav 4+');
		await dialog.getByRole('button', { name: 'Create playlist' }).click();

		await expect.poll(() => testGoto.mock.calls.at(-1)?.[0]).toBe('/playlists/smart/saved-fav-cut');
		expect(api.calls('POST /api/v3/smart-playlists')[0]?.body).toEqual({
			name: 'Fav 4+',
			rule_group: {
				match: 'all',
				rules: [
					{ field: 'favorite', value: true },
					{ field: 'rating', op: 'at_least', value: 4 }
				]
			},
			sort: 'title',
			order: 'asc',
			limit: null,
			idempotency_key: expect.any(String)
		});

		view.unmount();

		// When match === 'any' with favorites=1, Favourite cannot be auto-prepended; warn instead.
		queryClient.clear();
		const rulesAny = JSON.stringify({
			match: 'any',
			rules: [{ field: 'rating', op: 'at_least', value: 4 }]
		});
		testPage.url = new URL(
			`http://localhost/library/tracks?favorites=1&rules=${encodeURIComponent(rulesAny)}`
		);
		fakeApi({
			'GET /api/v3/library/tracks': {
				items: [track('t1', 'Starred Cut', 'Aurora')],
				total: 1,
				next: null
			},
			'GET /api/v3/library/stats': stats
		});
		await renderWithQuery(TracksPage, {});
		await page.getByRole('button', { name: 'Save as smart playlist' }).click();
		await expect
			.element(
				dialog.getByText(
					'Favourites filter could not be added automatically - only the rules below are saved.'
				)
			)
			.toBeVisible();
		await expect.element(dialog.getByText('1 / 16 rules')).toBeVisible();
	});
});
