import { describe, expect, it } from 'vitest';
import { popularityTiers, type RecordingCounts } from './trackPopularity';

function album(listeners: number[]): {
	ids: string[];
	counts: Record<string, RecordingCounts>;
} {
	const ids = listeners.map((_, at) => `r${at + 1}`);
	const counts = Object.fromEntries(
		listeners.map((count, at) => [ids[at], { listens: count * 5, listeners: count }])
	);
	return { ids, counts };
}

describe('popularityTiers', () => {
	// Twelve tracks, every one known to 169,000 to 284,000 listeners.
	const famous = album([
		284_000, 260_000, 251_000, 240_000, 229_000, 221_000, 210_000, 199_000, 190_000, 181_000,
		175_000, 169_000
	]);
	// One hit far above an album otherwise heard by 20,000 to 30,000.
	const breakout = album([
		30_000, 150_000, 28_000, 26_000, 25_000, 24_000, 23_000, 22_000, 21_000, 20_000
	]);

	it('marks no track widely played when the whole album is famous', () => {
		const tiers = popularityTiers(famous.ids, famous.counts, 'all');
		expect(Object.values(tiers).filter((tier) => tier === 'widely_played')).toEqual([]);
		expect(tiers).toEqual({ r1: 'album_standout', r2: 'album_standout', r3: 'album_standout' });
	});

	it('fills the flame of a breakout hit and outlines the other standouts', () => {
		expect(popularityTiers(breakout.ids, breakout.counts, 'all')).toEqual({
			r2: 'widely_played',
			r1: 'album_standout',
			r3: 'album_standout'
		});
	});

	it('shows only standouts in standouts mode and nothing when off', () => {
		expect(popularityTiers(breakout.ids, breakout.counts, 'standouts')).toEqual({
			r2: 'album_standout',
			r1: 'album_standout',
			r3: 'album_standout'
		});
		expect(popularityTiers(breakout.ids, breakout.counts, 'off')).toEqual({});
	});

	it('marks nothing widely played on a two-track single', () => {
		const single = album([150_000, 2_000]);
		expect(popularityTiers(single.ids, single.counts, 'all')).toEqual({ r1: 'album_standout' });
	});
});
