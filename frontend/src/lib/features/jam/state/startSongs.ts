/** The songs a Jam takes from the host's own queue as it starts. */
import type { QueueItem } from '$lib/features/player/playback/types';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { upcomingIndexes } from '$lib/features/player/state/playerQueueOps';
import {
	libraryTrackId,
	skipByRating,
	skippedRating
} from '$lib/features/player/state/skipByRating.svelte';
import { MOST_SONGS } from './addToJam';

interface StartSongs {
	/** From the one playing on, in the order they would play. */
	items: QueueItem[];
	/** How many stay out because the library lacks them. */
	out: number;
	/** How many stay out because a Jam takes no more. */
	over: number;
}

/**
 * The library's songs of the queue, without those the rating floor would pass
 * over. None while the song playing is not one of them: a Jam starts on it.
 */
export function startSongs(): StartSongs {
	const { queue, currentIndex, shuffleEnabled, shuffleOrder, floorRatings } = playerStore;
	const ours = (item: QueueItem) => !item.isPreview && libraryTrackId(item) !== null;
	const current = queue[currentIndex];
	if (!current || !ours(current)) return { items: [], out: 0, over: 0 };
	const next = upcomingIndexes(queue.length, currentIndex, shuffleEnabled, shuffleOrder)
		.map((index) => queue[index])
		.filter((item) => skippedRating(skipByRating.floor, floorRatings, item) === null);
	const all = [current, ...next.filter(ours)];
	const items = all.slice(0, MOST_SONGS);
	return { items, out: next.length + 1 - all.length, over: all.length - items.length };
}
