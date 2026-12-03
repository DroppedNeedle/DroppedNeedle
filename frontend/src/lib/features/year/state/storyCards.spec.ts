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
	songs: 0,
	month_artists: [],
	top_genres: [],
	genres: 0,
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
		const artist = (n: number) => ({
			id: `r${n}`,
			mbid: null,
			name: `A${n}`,
			plays: 9,
			listened_ms: 60_000,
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
			top_artists: [artist(1), artist(2), artist(3)],
			top_albums: [album(1), album(2), album(3)],
			new_artists: { count: 2, artists: [artist(2), artist(3)], first: null },
			top_genres: ['Shoegaze', 'Dream pop', 'Ambient'].map((name) => ({ name, plays: 9 })),
			genres: 3,
			month_artists: [artist(1), null, artist(2), ...Array(9).fill(null)]
		};
		const cards = storyCards(review, [6, 4, 2, 5]);
		expect(cards.map((card) => card.key)).toEqual([
			'intro',
			'minutes',
			'top-artist',
			'top-artists',
			'top-album',
			'top-albums',
			'top-genres',
			'new-artists',
			'by-month',
			'summary'
		]);
		expect(cards.find((card) => card.key === 'minutes')?.headline).toBe('180 minutes');
		expect(cards.map((card) => card.tone)).toEqual([6, 6, 6, 6, 6, 6, 4, 2, 6, 6]);
		const months = cards.find((card) => card.key === 'by-month')?.months ?? [];
		expect(months.map((m) => [m.label, m.top, m.tone])).toEqual([
			['JAN', true, 6],
			['MAR', false, 2]
		]);
		const ticket = cards.at(-1)?.ticket;
		expect(ticket?.lists.map((list) => list.label)).toEqual([
			'Top artists',
			'Top albums',
			'Top genres'
		]);
	});
});
