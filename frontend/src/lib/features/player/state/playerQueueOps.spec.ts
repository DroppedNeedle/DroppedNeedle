import { describe, it, expect } from 'vitest';
import type { QueueItem } from '$lib/features/player/playback/types';
import {
	queueHasAlbums,
	computeNextAlbumIndex,
	computePreviousAlbumIndex,
	nextStep,
	previousStep,
	upcomingIndexes
} from './playerQueueOps';

// Minimal queue items - the album helpers only read `albumId`.
const q = (albumId: string): QueueItem => ({ albumId }) as QueueItem;
const build = (...albumIds: string[]): QueueItem[] => albumIds.map(q);

describe('queueHasAlbums', () => {
	it('is true only when two consecutive tracks share an albumId', () => {
		const cases: [string, QueueItem[], boolean][] = [
			['an empty queue', [], false],
			['a single track', build('a'), false],
			['unrelated singles', build('a', 'b', 'c'), false],
			['tracks with no albumId', build('', '', ''), false],
			['two of one album in a row', build('a', 'a', 'b'), true]
		];
		for (const [what, queue, expected] of cases) {
			expect(queueHasAlbums(queue), what).toBe(expected);
		}
	});
});

describe('computeNextAlbumIndex', () => {
	it('jumps to the next album block, with no-albumId tracks as solo blocks', () => {
		const albums = build('a', 'a', 'b', 'b');
		const cases: [QueueItem[], number, number | null][] = [
			// Out of range.
			[build('a', 'a'), 5, null],
			[albums, 0, 2],
			[albums, 1, 2],
			// On the last album.
			[albums, 2, null],
			[albums, 3, null],
			[build('', ''), 0, 1]
		];
		for (const [queue, index, expected] of cases) {
			expect(computeNextAlbumIndex(queue, index), `${index}`).toBe(expected);
		}
	});
});

describe('computePreviousAlbumIndex', () => {
	it('restarts the album mid-way, else goes to the one before, and stops at the start', () => {
		const albums = build('a', 'a', 'b', 'b');
		const cases: [QueueItem[], number, number | null][] = [
			[build('a', 'a', 'a', 'b'), 2, 0],
			[albums, 2, 0],
			[albums, 3, 2],
			[albums, 0, null]
		];
		for (const [queue, index, expected] of cases) {
			expect(computePreviousAlbumIndex(queue, index), `${index}`).toBe(expected);
		}
	});
});

describe('a repeating queue', () => {
	const inOrder = [0, 1, 2];

	it('goes round from the end to the start, in order and on a fresh shuffle', () => {
		expect(nextStep(2, 3, false, [], null)).toBeNull();
		expect(nextStep(2, 3, false, [], inOrder)).toEqual({ index: 0, lap: inOrder });
		expect(nextStep(1, 3, false, [], inOrder)).toEqual({ index: 2, lap: null });
		// One track plays again.
		expect(nextStep(0, 1, false, [], [0])).toEqual({ index: 0, lap: [0] });

		const shuffled = [2, 0, 1];
		const nextLap = [0, 1, 2];
		expect(nextStep(1, 3, true, shuffled, null)).toBeNull();
		expect(nextStep(1, 3, true, shuffled, nextLap)).toEqual({ index: 0, lap: nextLap });
	});

	it('goes back from the start to the end of the lap', () => {
		expect(previousStep(0, 3, false, [], false)).toBeNull();
		expect(previousStep(0, 3, false, [], true)?.index).toBe(2);
		expect(previousStep(2, 3, true, [2, 0, 1], true)?.index).toBe(1);
	});

	it('counts every other track once as upcoming', () => {
		expect(upcomingIndexes(3, 1, false, [], null)).toEqual([2]);
		expect(upcomingIndexes(3, 1, false, [], inOrder)).toEqual([2, 0]);
		expect(upcomingIndexes(3, 0, true, [2, 0, 1], [1, 2, 0])).toEqual([1, 2]);
	});

	it('looks at most one lap ahead, so a rating floor nothing passes stops', () => {
		expect(nextStep(1, 3, false, [], inOrder, () => false)).toBeNull();
		expect(previousStep(1, 3, false, [], true, () => false)).toBeNull();
		expect(nextStep(2, 3, false, [], inOrder, (index) => index === 1)).toEqual({
			index: 1,
			lap: inOrder
		});
	});
});
