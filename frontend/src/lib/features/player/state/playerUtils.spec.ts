import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { QueueItem } from '$lib/features/player/playback/types';
import { stubLocalStorage } from '$lib/test/fixtures';
import { getStoredVolume, nextEntryId, stampSharedList, storeVolume } from './playerUtils';

function makeItem(id: string, entryId?: string): QueueItem {
	return {
		trackSourceId: id,
		trackName: `Track ${id}`,
		artistName: 'Artist',
		trackNumber: 1,
		albumId: 'alb-1',
		albumName: 'Album',
		coverUrl: null,
		sourceType: 'local',
		...(entryId !== undefined ? { entryId } : {})
	};
}

describe('stampSharedList', () => {
	it('reuses the exact same stamped object identity for an unstamped reference across calls', () => {
		const a = makeItem('a');
		const b = makeItem('b');

		const first = stampSharedList([a, b]);
		const second = stampSharedList([a, b]);

		expect(first[0].entryId).toBeTruthy();
		expect(first[1].entryId).toBeTruthy();
		expect(first[0].entryId).not.toBe(first[1].entryId);
		expect(second[0]).toBe(first[0]);
		expect(second[1]).toBe(first[1]);
	});

	it('assigns distinct entryIds when the same unstamped reference appears twice in one call', () => {
		const a = makeItem('a');

		const stamped = stampSharedList([a, a]);

		expect(stamped).toHaveLength(2);
		expect(stamped[0].entryId).toBeTruthy();
		expect(stamped[1].entryId).toBeTruthy();
		expect(stamped[0].entryId).not.toBe(stamped[1].entryId);
		expect(stamped[0]).not.toBe(stamped[1]);

		// Subsequent calls still preserve the first copy's cached identity.
		const again = stampSharedList([a, a]);
		expect(again[0]).toBe(stamped[0]);
		expect(again[1].entryId).not.toBe(again[0].entryId);
	});

	it('deduplicates colliding pre-stamped entryIds while preserving the first item identity', () => {
		const first = makeItem('a', 'dup-1');
		const second = makeItem('b', 'dup-1');

		const stamped = stampSharedList([first, second]);

		expect(stamped[0]).toBe(first);
		expect(stamped[0].entryId).toBe('dup-1');
		expect(stamped[1]).not.toBe(second);
		expect(stamped[1].entryId).toBeTruthy();
		expect(stamped[1].entryId).not.toBe('dup-1');
	});

	it('skips pre-stamped q-N entryIds whether they appear after or before unstamped items', () => {
		const baseAfter = Number(nextEntryId().slice(2));
		const unstampedFirst = makeItem('u-1');
		const preAfter1 = makeItem('p-1', `q-${baseAfter + 1}`);
		const preAfter2 = makeItem('p-2', `q-${baseAfter + 2}`);

		const withPreAfter = stampSharedList([unstampedFirst, preAfter1, preAfter2]);

		expect(withPreAfter[0].entryId).toBe(`q-${baseAfter + 3}`);
		expect(withPreAfter[1]).toBe(preAfter1);
		expect(withPreAfter[2]).toBe(preAfter2);
		expect(new Set(withPreAfter.map((item) => item.entryId)).size).toBe(3);

		const baseBefore = Number(nextEntryId().slice(2));
		const preBefore1 = makeItem('p-3', `q-${baseBefore + 1}`);
		const preBefore2 = makeItem('p-4', `q-${baseBefore + 2}`);
		const unstampedLast = makeItem('u-2');

		const withPreBefore = stampSharedList([preBefore1, preBefore2, unstampedLast]);

		expect(withPreBefore[0]).toBe(preBefore1);
		expect(withPreBefore[1]).toBe(preBefore2);
		expect(withPreBefore[2].entryId).toBe(`q-${baseBefore + 3}`);
		expect(new Set(withPreBefore.map((item) => item.entryId)).size).toBe(3);
	});
});

const KEY = 'droppedneedle_player_volume';

describe('the stored volume', () => {
	let storage: ReturnType<typeof stubLocalStorage>;
	beforeEach(() => {
		storage = stubLocalStorage();
	});
	afterEach(() => vi.unstubAllGlobals());

	it('comes back as it was left, silence included', () => {
		storeVolume(40);
		expect(getStoredVolume()).toBe(40);
		storeVolume(0);
		expect(getStoredVolume()).toBe(0);
		storage.setItem(KEY, '0');
		expect(getStoredVolume()).toBe(0);
	});

	it('stays within 0 and 100', () => {
		storage.setItem(KEY, '250');
		expect(getStoredVolume()).toBe(100);
		storage.setItem(KEY, '-3');
		expect(getStoredVolume()).toBe(0);
	});

	it('is the default when nothing, blank, or no finite number is stored', () => {
		expect(getStoredVolume()).toBe(75);
		storage.setItem(KEY, '');
		expect(getStoredVolume()).toBe(75);
		storage.setItem(KEY, '   ');
		expect(getStoredVolume()).toBe(75);
		storage.setItem(KEY, 'loud');
		expect(getStoredVolume()).toBe(75);
		storage.setItem(KEY, 'Infinity');
		expect(getStoredVolume()).toBe(75);
		storage.setItem(KEY, '-Infinity');
		expect(getStoredVolume()).toBe(75);
	});

	it('ignores non-finite writes and leaves storage untouched', () => {
		storeVolume(40);
		storeVolume(NaN);
		storeVolume(Infinity);
		storeVolume(-Infinity);
		expect(storage.getItem(KEY)).toBe('40');
		storage.clear();
		storeVolume(NaN);
		storeVolume(Infinity);
		expect(storage.getItem(KEY)).toBeNull();
	});
});
