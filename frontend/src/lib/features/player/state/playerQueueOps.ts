import type { QueueItem } from '$lib/features/player/playback/types';

/**
 * A move to another track: the queue index it lands on, and, when it went
 * past the end of a repeating queue, the order of the lap it starts.
 */
export interface Step {
	index: number;
	lap: readonly number[] | null;
}

const range = (from: number, to: number): number[] =>
	Array.from({ length: Math.max(0, to - from) }, (_, i) => from + i);

/** The indexes after the current one in this lap, in play order. */
function restOfLap(
	currentIndex: number,
	queueLength: number,
	shuffleEnabled: boolean,
	shuffleOrder: number[]
): number[] {
	if (shuffleEnabled) return shuffleOrder.slice(shuffleOrder.indexOf(currentIndex) + 1);
	return range(currentIndex + 1, queueLength);
}

/**
 * The tracks Next and a track's end may land on, nearest first. `nextLap` is
 * the order the queue plays in again once it runs out, or null when it stops
 * at its end. Never more than the rest of this lap and one more.
 */
function stepsAfter(
	currentIndex: number,
	queueLength: number,
	shuffleEnabled: boolean,
	shuffleOrder: number[],
	nextLap: readonly number[] | null
): Step[] {
	if (queueLength === 0 || (queueLength === 1 && !nextLap)) return [];
	const steps: Step[] = restOfLap(currentIndex, queueLength, shuffleEnabled, shuffleOrder).map(
		(index) => ({ index, lap: null })
	);
	for (const index of nextLap ?? []) steps.push({ index, lap: nextLap });
	return steps;
}

/** The tracks Previous may land on, nearest first; a repeating queue goes round to its end. */
function stepsBefore(
	currentIndex: number,
	queueLength: number,
	shuffleEnabled: boolean,
	shuffleOrder: number[],
	repeats: boolean
): Step[] {
	if (queueLength === 0 || (queueLength === 1 && !repeats)) return [];
	const lap = shuffleEnabled ? shuffleOrder : range(0, queueLength);
	const position = shuffleEnabled ? shuffleOrder.indexOf(currentIndex) : currentIndex;
	const before = position > 0 ? lap.slice(0, Math.min(position, lap.length)).reverse() : [];
	const round = repeats ? [...lap].reverse() : [];
	return [...before, ...round].map((index) => ({ index, lap: null }));
}

const always = () => true;

/** The next track whose index `allows` keeps, or null when none is left. */
export function nextStep(
	currentIndex: number,
	queueLength: number,
	shuffleEnabled: boolean,
	shuffleOrder: number[],
	nextLap: readonly number[] | null = null,
	allows: (index: number) => boolean = always
): Step | null {
	const steps = stepsAfter(currentIndex, queueLength, shuffleEnabled, shuffleOrder, nextLap);
	return steps.find((step) => allows(step.index)) ?? null;
}

/** The previous track whose index `allows` keeps, or null when none is left. */
export function previousStep(
	currentIndex: number,
	queueLength: number,
	shuffleEnabled: boolean,
	shuffleOrder: number[],
	repeats = false,
	allows: (index: number) => boolean = always
): Step | null {
	const steps = stepsBefore(currentIndex, queueLength, shuffleEnabled, shuffleOrder, repeats);
	return steps.find((step) => allows(step.index)) ?? null;
}

/**
 * The queue indexes still to play after the current one, in play order. In
 * a repeating queue, every other track once: the rest of this lap, then
 * those the next lap plays before the current one comes round.
 */
export function upcomingIndexes(
	queueLength: number,
	currentIndex: number,
	shuffleEnabled: boolean,
	shuffleOrder: number[],
	nextLap: readonly number[] | null = null
): number[] {
	const rest =
		shuffleEnabled && !shuffleOrder.includes(currentIndex)
			? shuffleOrder.filter((index) => index !== currentIndex)
			: restOfLap(currentIndex, queueLength, shuffleEnabled, shuffleOrder);
	if (!nextLap) return rest;
	const seen = new Set(rest);
	const again = nextLap.slice(0, Math.max(0, nextLap.indexOf(currentIndex)));
	return [...rest, ...again.filter((index) => !seen.has(index))];
}

// Album tracks sit in consecutive runs sharing a non-empty albumId; no albumId means a solo block.
function albumKeyAt(queue: QueueItem[], idx: number): string {
	const id = queue[idx]?.albumId;
	return id ? `id:${id}` : `solo:${idx}`;
}

// Gates album-skip controls: only true with >=2 consecutive tracks sharing an albumId.
export function queueHasAlbums(queue: QueueItem[]): boolean {
	for (let i = 1; i < queue.length; i++) {
		const id = queue[i]?.albumId;
		if (id && id === queue[i - 1]?.albumId) return true;
	}
	return false;
}

export function computeNextAlbumIndex(queue: QueueItem[], currentIndex: number): number | null {
	if (currentIndex < 0 || currentIndex >= queue.length) return null;
	const curKey = albumKeyAt(queue, currentIndex);
	for (let i = currentIndex + 1; i < queue.length; i++) {
		if (albumKeyAt(queue, i) !== curKey) return i;
	}
	return null;
}

// Mid-album restarts the current album; at its start jumps to the previous album block.
export function computePreviousAlbumIndex(queue: QueueItem[], currentIndex: number): number | null {
	if (currentIndex < 0 || currentIndex >= queue.length) return null;
	const curKey = albumKeyAt(queue, currentIndex);
	let startOfCurrent = currentIndex;
	while (startOfCurrent > 0 && albumKeyAt(queue, startOfCurrent - 1) === curKey) startOfCurrent--;
	if (currentIndex > startOfCurrent) return startOfCurrent;
	if (startOfCurrent === 0) return null;
	const prevKey = albumKeyAt(queue, startOfCurrent - 1);
	let startOfPrev = startOfCurrent - 1;
	while (startOfPrev > 0 && albumKeyAt(queue, startOfPrev - 1) === prevKey) startOfPrev--;
	return startOfPrev;
}

export function performCleanup(
	queue: QueueItem[],
	currentIndex: number,
	shuffleEnabled: boolean,
	shuffleOrder: number[],
	maxHistory: number
): { newQueue: QueueItem[]; newIndex: number; newShuffleOrder: number[] } {
	if (queue.length <= 1)
		return { newQueue: queue, newIndex: currentIndex, newShuffleOrder: shuffleOrder };

	let playedIndices: number[];
	if (shuffleEnabled) {
		const currentShufflePos = shuffleOrder.indexOf(currentIndex);
		if (currentShufflePos <= 0)
			return { newQueue: queue, newIndex: currentIndex, newShuffleOrder: shuffleOrder };
		playedIndices = shuffleOrder.slice(0, currentShufflePos);
	} else {
		if (currentIndex <= 0)
			return { newQueue: queue, newIndex: currentIndex, newShuffleOrder: shuffleOrder };
		playedIndices = Array.from({ length: currentIndex }, (_, i) => i);
	}

	const toRemove = new Set<number>();
	for (const idx of playedIndices) {
		if (queue[idx]?.queueOrigin === 'manual') toRemove.add(idx);
	}

	const remainingPlayed = playedIndices.filter((idx) => !toRemove.has(idx));
	const excess = remainingPlayed.length - maxHistory;
	if (excess > 0) {
		for (let i = 0; i < excess; i++) toRemove.add(remainingPlayed[i]);
	}

	if (toRemove.size === 0)
		return { newQueue: queue, newIndex: currentIndex, newShuffleOrder: shuffleOrder };

	const indexMap = new Map<number, number>();
	let shift = 0;
	for (let i = 0; i < queue.length; i++) {
		if (toRemove.has(i)) {
			shift++;
		} else {
			indexMap.set(i, i - shift);
		}
	}

	const newQueue = queue.filter((_, i) => !toRemove.has(i));
	const newIndex = indexMap.get(currentIndex) ?? 0;
	const newShuffleOrder = shuffleEnabled
		? shuffleOrder.filter((i) => !toRemove.has(i)).map((i) => indexMap.get(i)!)
		: shuffleOrder;

	return { newQueue, newIndex, newShuffleOrder };
}

export function reorderItems<T>(items: T[], fromIndex: number, toIndex: number): T[] {
	if (fromIndex === toIndex) return items;
	const newItems = [...items];
	const [moved] = newItems.splice(fromIndex, 1);
	newItems.splice(toIndex, 0, moved);
	return newItems;
}

export function reorderShuffleItems(
	shuffleOrder: number[],
	fromPos: number,
	toPos: number
): number[] {
	if (fromPos === toPos) return shuffleOrder;
	const newOrder = [...shuffleOrder];
	const [moved] = newOrder.splice(fromPos, 1);
	newOrder.splice(toPos, 0, moved);
	return newOrder;
}
