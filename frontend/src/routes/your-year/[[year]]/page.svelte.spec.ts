import { page } from 'vitest/browser';
import '../../../app.css';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fakeApi, textReply, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));

import YearPage from './+page.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { playerStore } from '$lib/features/player/state/player.svelte';

type Review = RouteData<'GET /api/v3/me/year-in-review/{year}'>;
type Years = RouteData<'GET /api/v3/me/year-in-review'>;

const albums = Array.from({ length: 10 }, (_, i) => ({
	id: `album-${i + 1}`,
	name: `Album ${i + 1}`,
	artist_name: `Artist ${i + 1}`,
	plays: 100 - i * 5,
	release_group_mbid: null,
	cover_available: false,
	art_missing: true
}));
const artists = Array.from({ length: 10 }, (_, i) => ({
	id: `artist-${i + 1}`,
	mbid: null,
	name: `Artist ${i + 1}`,
	plays: 300 - i * 10,
	listened_ms: 0,
	art_missing: true
}));
// The sixth song's file is missing and the last two are not in the library.
const songs = Array.from({ length: 10 }, (_, i) => ({
	id: i < 8 && i !== 5 ? `track-${i + 1}` : null,
	copy: i === 5 ? ('missing' as const) : i < 8 ? ('plays' as const) : ('not_in_library' as const),
	album_id: i < 8 ? `album-${i + 1}` : null,
	album_name: i < 8 ? `Album ${i + 1}` : null,
	release_group_mbid: null,
	cover_available: false,
	name: `Song ${i + 1}`,
	artist_name: `Artist ${i + 1}`,
	plays: 40 - i,
	art_missing: true
}));

function fullYear(): Review {
	return {
		year: 2025,
		zone: 'Europe/London',
		state: 'complete',
		first_day: '2025-01-01',
		last_day: '2025-12-31',
		plays: 900,
		artists: 61,
		days_played: 291,
		listened_ms: 118 * 3_600_000 + 1_000,
		plays_without_length: 0,
		songs: 0,
		month_artists: [],
		top_genres: [],
		genres: 0,
		has_imported_listens: false,
		listens_enabled: false,
		includes_listens: false,
		top_albums: albums,
		top_artists: artists,
		top_songs: songs,
		months: [10, 20, 30, 40, 50, 260, 70, 80, 90, 100, 110, 40],
		busiest_month: { month: 6, plays: 260, album: { ...albums[0], plays: 41 } },
		first_play: { played_at_ms: Date.UTC(2025, 0, 1, 0, 14), song: 'Song 1', artist: 'Artist 1' },
		busiest_day: { date: '2025-06-14', plays: 64 },
		longest_streak: { days: 23, first_day: '2025-03-01', last_day: '2025-03-23' },
		new_artists: {
			count: 19,
			artists: [artists[3], artists[4]],
			first: { artist: artists[3], date: '2025-02-03' }
		}
	};
}

const years: Years = {
	zone: 'Europe/London',
	has_imported_listens: false,
	listens_enabled: false,
	years: [
		{ year: 2026, plays: 12, state: 'too_few_plays', listened_ms: 0, includes_listens: false },
		{ year: 2025, plays: 900, state: 'complete', listened_ms: 0, includes_listens: false }
	]
};

function serve(review: Review, hasImportedListens = false) {
	let listensEnabled = review.listens_enabled;
	return fakeApi({
		'GET /api/v3/me/year-in-review': () => ({
			...years,
			has_imported_listens: hasImportedListens,
			listens_enabled: listensEnabled
		}),
		'GET /api/v3/me/year-in-review/{year}': () => ({
			...review,
			has_imported_listens: hasImportedListens,
			listens_enabled: listensEnabled,
			includes_listens: hasImportedListens && listensEnabled
		}),
		'PUT /api/v3/me/scrobble-preferences': (request) => {
			const body = request.body as { year_review_include_listens?: boolean };
			if (typeof body.year_review_include_listens === 'boolean') {
				listensEnabled = body.year_review_include_listens;
			}
			return { year_review_include_listens: listensEnabled };
		}
	});
}

async function open(year: string) {
	await renderWithQuery(YearPage, {
		params: { year },
		data: { user: null }
	});
}

async function regionNames(): Promise<string[]> {
	return (await page.getByRole('region').all()).map(
		(region) => region.element().getAttribute('aria-label') ?? ''
	);
}

beforeEach(() => {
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

describe('a year in review', () => {
	it('shows a full year section by section, with the No. 1 album and each rank and play count', async () => {
		const play = vi.spyOn(playerStore, 'playQueue').mockImplementation(() => {});
		serve(fullYear());
		await open('2025');

		const hero = page.getByRole('region', { name: 'Your year' });
		await expect.element(hero.getByRole('heading', { level: 1, name: '2025' })).toBeVisible();
		await expect.element(hero.getByText('No. 1 album')).toBeVisible();
		await expect.element(hero.getByText('Artist 1 · 100 PLAYS')).toBeVisible();
		await expect.element(hero.getByText('118', { exact: true })).toBeVisible();

		expect(await regionNames()).toEqual([
			'Your year',
			'Top albums',
			'Top artists',
			'Top songs',
			'New to you',
			'By month'
		]);

		const top = page.getByRole('region', { name: 'Top albums' });
		await expect.poll(() => top.getByRole('listitem').elements().length).toBe(9);
		await expect.element(top.getByText('02', { exact: true })).toBeVisible();
		await expect.element(top.getByText('Artist 2 · 95 PLAYS')).toBeVisible();
		await expect.element(top.getByText('55 PLAYS', { exact: true })).toBeVisible();

		await expect
			.element(page.getByRole('region', { name: 'Top artists' }).getByText('No. 2 · 290 PLAYS'))
			.toBeVisible();
		await expect.element(page.getByText('First: Artist 4, 3 FEB')).toBeVisible();
		await expect.element(page.getByText('Album 1 · 41 plays')).toBeVisible();
		// The month table is for screen readers: its caption must not print on the page.
		const monthTable = page.getByRole('table', { name: 'Plays by month' });
		await expect.element(monthTable).toBeInTheDocument();
		const hidden = monthTable.element().closest('.sr-only')?.getBoundingClientRect();
		expect(hidden?.width).toBeLessThanOrEqual(1);
		expect(hidden?.height).toBeLessThanOrEqual(1);
		await expect.element(page.getByRole('cell', { name: '1 JAN 00:14' })).toBeInTheDocument();
		await expect.element(page.getByRole('link', { name: '2026', exact: true })).toBeVisible();

		// Songs that can't play say why, and Play all queues the rest in rank order.
		const topSongs = page.getByRole('region', { name: 'Top songs' });
		await expect.poll(() => topSongs.getByText('Not in library').elements().length).toBe(2);
		await expect.element(topSongs.getByText('Missing', { exact: true })).toBeVisible();
		await topSongs.getByRole('button', { name: 'Play all' }).click();
		expect(play.mock.calls[0]?.[0].map((item) => item.trackSourceId)).toEqual(
			[1, 2, 3, 4, 5, 7, 8].map((n) => `track-${n}`)
		);
		vi.restoreAllMocks();
	});

	it('shows only the count and one card while the year has too few plays', async () => {
		serve({
			...fullYear(),
			state: 'too_few_plays',
			plays: 12,
			top_albums: [],
			top_artists: [],
			top_songs: [],
			busiest_month: null,
			first_play: null,
			busiest_day: null,
			longest_streak: null,
			new_artists: null
		});
		await open('2025');

		await expect.element(page.getByRole('heading', { name: 'Not enough plays yet' })).toBeVisible();
		await expect.element(page.getByText('12', { exact: true })).toBeVisible();
		expect(await regionNames()).toEqual(['Your year']);
		expect(page.getByRole('list').elements()).toHaveLength(0);
		expect(page.getByRole('table').elements()).toHaveLength(0);
	});

	it('leaves out a top list under three and New to you when it is unknown', async () => {
		serve({ ...fullYear(), top_artists: artists.slice(0, 2), new_artists: null });
		await open('2025');

		await expect.element(page.getByRole('region', { name: 'Top albums' })).toBeVisible();
		expect(await regionNames()).toEqual(['Your year', 'Top albums', 'Top songs', 'By month']);
		const hero = page.getByRole('region', { name: 'Your year' });
		await expect.element(hero.getByText('Artists', { exact: true })).toBeVisible();
		await expect.element(hero.getByText('New to you')).not.toBeInTheDocument();
	});

	it('saves the ListenBrainz preference and updates hero and receipt labels without jumping', async () => {
		const api = serve(fullYear(), true);
		await open('2025');

		const hero = page.getByRole('region', { name: 'Your year' });
		await expect.element(hero.getByText(/Plays made here/)).toBeVisible();
		await expect.element(hero.getByText('Hours', { exact: true })).toBeVisible();
		const toggle = hero.getByRole('checkbox', { name: 'Include my ListenBrainz listens' });
		await expect.element(toggle).not.toBeChecked();

		await toggle.click();
		await expect.element(hero.getByText(/Plays here and ListenBrainz listens/)).toBeVisible();
		await expect.element(hero.getByText('Library hours', { exact: true })).toBeVisible();
		await expect
			.element(page.getByText('plus your imported ListenBrainz listens'))
			.toBeInTheDocument();
		const puts = api.calls('PUT /api/v3/me/scrobble-preferences');
		expect(puts).toHaveLength(1);
		expect(puts[0]?.body).toEqual({
			auto_request_personal_mix: null,
			navidrome_handles_external_scrobbles: null,
			now_playing_visibility: null,
			scrobble_to_lastfm: null,
			scrobble_to_listenbrainz: null,
			timezone: null,
			year_review_include_listens: true
		});

		// Turned off again, the year returns to plays made here.
		await toggle.click();
		await expect.element(hero.getByText(/Plays made here/)).toBeVisible();
		await expect.element(hero.getByText('Hours', { exact: true })).toBeVisible();
	});

	it('resets the ListenBrainz switch visually when saving fails', async () => {
		fakeApi({
			'GET /api/v3/me/year-in-review': {
				...years,
				has_imported_listens: true,
				listens_enabled: false
			},
			'GET /api/v3/me/year-in-review/{year}': {
				...fullYear(),
				has_imported_listens: true,
				listens_enabled: false,
				includes_listens: false
			},
			'PUT /api/v3/me/scrobble-preferences': () => textReply(500, 'Server error')
		});
		await open('2025');

		const hero = page.getByRole('region', { name: 'Your year' });
		const toggle = hero.getByRole('checkbox', { name: 'Include my ListenBrainz listens' });
		await expect.element(toggle).not.toBeChecked();
		await toggle.click();
		await expect.element(toggle).not.toBeChecked();
		await expect.element(hero.getByText(/Plays made here/)).toBeVisible();
	});

	it('offers no switch to someone with no listens imported', async () => {
		serve(fullYear());
		await open('2025');
		await expect.element(page.getByRole('region', { name: 'Your year' })).toBeVisible();
		await expect
			.element(page.getByRole('checkbox', { name: 'Include my ListenBrainz listens' }))
			.not.toBeInTheDocument();
	});

	it('omits Hours from hero and receipt when listened time is under one hour', async () => {
		serve({ ...fullYear(), listened_ms: 40 * 60_000 });
		await open('2025');

		const hero = page.getByRole('region', { name: 'Your year' });
		await expect.element(hero.getByText('Plays', { exact: true })).toBeVisible();
		await expect.element(hero.getByText(/Hours/i)).not.toBeInTheDocument();
		await expect.element(page.getByText('Hours', { exact: true })).not.toBeInTheDocument();
		await expect.element(page.getByText('Library hours', { exact: true })).not.toBeInTheDocument();
	});

	it('plays top songs at the clicked playable queue index and wraps New to you artists with full-row links', async () => {
		const play = vi.spyOn(playerStore, 'playQueue').mockImplementation(() => {});
		serve({
			...fullYear(),
			new_artists: {
				count: 19,
				artists: [
					artists[3],
					{
						id: null,
						mbid: null,
						name: 'Unlinked Artist',
						plays: 12,
						listened_ms: 0,
						art_missing: true
					}
				],
				first: { artist: artists[3], date: '2025-02-03' }
			}
		});
		await open('2025');

		const topSongs = page.getByRole('region', { name: 'Top songs' });
		// Song 7 is index 6 in shown, and index 5 in the playable queue (skipping missing Song 6).
		await topSongs.getByRole('button', { name: 'Play Song 7 by Artist 7' }).click();
		expect(play).toHaveBeenCalledTimes(1);
		expect(play.mock.calls[0]?.[0].map((item) => item.trackSourceId)).toEqual(
			[1, 2, 3, 4, 5, 7, 8].map((n) => `track-${n}`)
		);
		expect(play.mock.calls[0]?.[1]).toBe(5);

		// Missing and Not in library rows are not interactive buttons.
		await expect.element(topSongs.getByRole('button', { name: /Song 6/ })).not.toBeInTheDocument();
		await expect.element(topSongs.getByRole('button', { name: /Song 9/ })).not.toBeInTheDocument();

		// New to you wraps linked artists in full-row links and leaves unlinked artists static.
		const newToYou = page.getByRole('region', { name: 'New to you' });
		const linkedRow = newToYou.getByRole('link', { name: /Artist 4/ });
		await expect.element(linkedRow).toBeVisible();
		await expect.element(linkedRow).toHaveAttribute('href', '/artist/artist-4');
		await expect.element(newToYou.getByText('Unlinked Artist')).toBeVisible();
		await expect
			.element(newToYou.getByRole('link', { name: /Unlinked Artist/ }))
			.not.toBeInTheDocument();
		vi.restoreAllMocks();
	});
});
