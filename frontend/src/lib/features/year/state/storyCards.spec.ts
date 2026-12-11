import { describe, expect, it } from 'vitest';
import type { YearReview } from '../queries/year.svelte';
import { storyCards } from './storyCards';

const base: YearReview = {
	year: 2026,
	zone: 'UTC',
	state: 'complete',
	first_day: '2026-01-01',
	last_day: '2026-12-31',
	plays: 50,
	plays_without_length: 0,
	listened_ms: 3 * 3_600_000,
	artists: 6,
	days_played: 9,
	months: [],
	songs: 24,
	month_artists: [],
	top_genres: [],
	genres: 0,
	has_imported_listens: false,
	listens_enabled: false,
	includes_listens: false,
	top_albums: [],
	top_artists: [],
	top_songs: [],
	new_artists: null
};

describe('storyCards', () => {
	it('gives a year under the minimum no story', () => {
		expect(storyCards({ ...base, state: 'too_few_plays' })).toEqual([]);
	});

	it('leaves out the parts the page would leave out, and ends on the summary', () => {
		const keys = storyCards(base).map((card) => card.key);
		expect(keys).toEqual(['intro', 'minutes', 'summary']);
	});

	it("follows each No. 1 with its top five, shows genres and months, in the year's colours", () => {
		const release = '12345678-1234-4234-8234-123456789012';
		const artist = (n: number, listened_ms = 60_000) => ({
			id: `r${n}`,
			mbid: null,
			name: `A${n}`,
			plays: 10 - n,
			listened_ms,
			art_missing: true
		});
		const album = (n: number) => ({
			id: `a${n}`,
			name: `Album ${n}`,
			artist_name: 'A1',
			plays: 9,
			release_group_mbid: null,
			cover_available: false,
			art_missing: true
		});
		const review = {
			...base,
			top_artists: [artist(1), artist(2), artist(3, 0)],
			top_songs: [
				{
					id: null,
					copy: 'not_in_library' as const,
					name: 'Song 1',
					artist_name: 'A1',
					album_id: null,
					album_name: null,
					plays: 9,
					release_group_mbid: null,
					release_mbid: release,
					cover_available: false,
					art_missing: false
				},
				{
					id: null,
					copy: 'not_in_library' as const,
					name: 'Song 2',
					artist_name: 'A1',
					album_id: null,
					album_name: null,
					plays: 9,
					release_group_mbid: null,
					release_mbid: 'not-a-uuid',
					cover_available: false,
					art_missing: false
				},
				{
					id: 's3',
					copy: 'plays' as const,
					name: 'Song 3',
					artist_name: 'A1',
					album_id: null,
					album_name: null,
					plays: 9,
					release_group_mbid: null,
					cover_available: false,
					art_missing: true
				}
			],
			top_albums: [album(1), album(2), album(3)],
			new_artists: {
				count: 2,
				artists: [artist(2), artist(3)],
				first: { artist: artist(2), date: '2026-01-01' }
			},
			top_genres: ['Shoegaze', 'Dream pop', 'Ambient'].map((name) => ({ name, plays: 9 })),
			genres: 3,
			month_artists: [artist(1), null, artist(2, 0), ...Array(9).fill(null)]
		};
		const cards = storyCards(review, [6, 4, 2, 5]);
		expect(cards.map((card) => card.key)).toEqual([
			'intro',
			'minutes',
			'top-artist',
			'top-artists',
			'top-song',
			'top-songs',
			'top-album',
			'top-albums',
			'top-genres',
			'new-artists',
			'by-month',
			'summary'
		]);
		expect(cards.find((card) => card.key === 'top-artists')?.kicker).toBe('Most played');
		expect(cards.find((card) => card.key === 'top-song')?.art?.path).toBe(
			`/api/v3/covers/release/${release}?size=500`
		);
		expect(cards.find((card) => card.key === 'top-songs')?.kicker).toBe('On repeat');
		expect(cards.find((card) => card.key === 'top-songs')?.list?.[1]?.art?.path).toBeNull();
		expect(cards.find((card) => card.key === 'top-albums')?.kicker).toBe('Most spun');
		expect(cards.find((card) => card.key === 'new-artists')?.line).toBe(
			'The first was A2, on 1 Jan.'
		);
		expect(cards.find((card) => card.key === 'summary')?.kicker).toBe('Your year');
		const mins = cards.find((card) => card.key === 'minutes');
		expect(mins?.headline).toBe('180 minutes');
		expect(mins?.line).toContain('About 3 hours.');
		expect(cards.find((card) => card.key === 'top-artist')?.dark).toBe(true);
		expect(cards.find((card) => card.key === 'top-artist')?.line).toBe('1 min · 9 plays');
		// Artist 3 has 0 listened_ms, so "0 min" is omitted cleanly.
		expect(cards.find((card) => card.key === 'top-artists')?.list?.[2]?.sub).toBe('7 plays');
		expect(cards.find((card) => card.key === 'top-genres')?.dark).toBe(true);
		expect(cards.map((card) => card.tone)).toEqual([6, 6, 6, 4, 2, 5, 6, 4, 6, 2, 6, 6]);
		const months = cards.find((card) => card.key === 'by-month')?.months ?? [];
		expect(months.map((m) => [m.label, m.top, m.tone, m.minutes])).toEqual([
			['JAN', true, 6, 1],
			['MAR', false, 2, null]
		]);
		const ticket = cards.at(-1)?.ticket;
		expect(ticket?.lists.map((list) => list.label)).toEqual([
			'Top artists',
			'Top songs',
			'Top albums',
			'Top genres'
		]);
		expect(ticket?.stats.some((s) => s.label === 'Songs')).toBe(true);
		expect(ticket?.stats.some((s) => s.label === 'Days')).toBe(false);
	});

	it('keeps New to you on the ticket when genres are under MIN_LIST and omits 0 New to you', () => {
		const artist = (n: number) => ({
			id: `r${n}`,
			mbid: null,
			name: `A${n}`,
			plays: 5,
			listened_ms: 60_000,
			art_missing: true
		});
		const withFewGenres = storyCards({
			...base,
			top_genres: [{ name: 'Shoegaze', plays: 10 }],
			genres: 1,
			new_artists: { count: 3, artists: [artist(1), artist(2), artist(3)], first: null }
		});
		expect(withFewGenres.at(-1)?.ticket?.lists.map((l) => l.label)).toEqual(['New to you']);

		const withZeroNew = storyCards({
			...base,
			new_artists: { count: 0, artists: [], first: null }
		});
		const stats = withZeroNew.at(-1)?.ticket?.stats ?? [];
		expect(stats.some((s) => s.label === 'New to you')).toBe(false);
	});

	it('builds the playlist card with real playlist covers and omits in-app copy on the share line', () => {
		const cards = storyCards(base, [6, 4], [], {
			id: 'pl-2026',
			name: 'Needle Drop 2026',
			songs: 64,
			coverUrls: ['/covers/a', '/covers/b'],
			customCoverUrl: null
		});
		const playlist = cards.find((card) => card.key === 'playlist');
		expect(playlist).toMatchObject({
			kicker: 'Your playlist · 2026',
			headline: 'Needle Drop 2026',
			dark: true,
			line: 'Your 64 most played songs this year. In Playlists and your apps.',
			shareLine: 'Your 64 most played songs this year.'
		});
		expect(playlist?.playlist?.coverUrls).toEqual(['/covers/a', '/covers/b']);
	});

	it('labels hours and minutes as library-only and hides month minutes when listens count', () => {
		const artist = (n: number, plays: number, listened_ms: number) => ({
			id: `r${n}`,
			mbid: null,
			name: `A${n}`,
			plays,
			listened_ms,
			art_missing: true
		});
		const cards = storyCards({
			...base,
			has_imported_listens: true,
			listens_enabled: true,
			includes_listens: true,
			top_artists: [artist(1, 20, 600_000), artist(2, 10, 120_000)],
			month_artists: [artist(1, 20, 600_000), artist(2, 10, 60_000), ...Array(10).fill(null)]
		});
		const mins = cards.find((card) => card.key === 'minutes');
		expect(mins?.kicker).toBe('Library listening');
		expect(mins?.headline).toBe('180 library minutes');
		expect(mins?.line).toContain('About 3 library hours.');
		const months = cards.find((card) => card.key === 'by-month')?.months ?? [];
		expect(months.map((m) => m.minutes)).toEqual([null, null]);
		const ticket = cards.at(-1)?.ticket;
		expect(ticket?.listens).toBe(true);
		expect(ticket?.stats[0]?.label).toBe('Library min');
	});

	it('drops the minutes card and ticket minutes stat at 0 min, but keeps sub-hour minutes', () => {
		const zero = storyCards({ ...base, listened_ms: 0 });
		expect(zero.map((card) => card.key)).toEqual(['intro', 'summary']);
		expect(zero.at(-1)?.ticket?.stats.some((s) => /min/i.test(s.label))).toBe(false);

		const forty = storyCards({ ...base, listened_ms: 40 * 60_000 });
		const mins = forty.find((card) => card.key === 'minutes');
		expect(mins?.headline).toBe('40 minutes');
		expect(mins?.line).not.toContain('hour');
		expect(forty.at(-1)?.ticket?.stats[0]).toMatchObject({ label: 'Minutes', value: '40' });
	});
});
