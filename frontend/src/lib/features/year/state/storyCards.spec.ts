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

	it("follows each No. 1 with its top five, and prints plain cards in the year's colours", () => {
		const artist = (n: number) => ({
			id: `r${n}`,
			mbid: null,
			name: `A${n}`,
			plays: 9,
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
			new_artists: { count: 2, artists: [artist(2), artist(3)], first: null }
		};
		const cards = storyCards(review, [6, 4, 2, 5]);
		expect(cards.map((card) => card.key)).toEqual([
			'intro',
			'minutes',
			'top-artist',
			'top-artists',
			'top-album',
			'top-albums',
			'new-artists',
			'summary'
		]);
		expect(cards.find((card) => card.key === 'minutes')?.headline).toBe('180 minutes');
		expect(cards.map((card) => card.tone)).toEqual([6, 6, 6, 6, 6, 6, 4, 6]);
	});
});
