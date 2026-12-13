/**
 * What plays next in a player's queue: by Repeat, Shuffle and the rating
 * floor. It reads the player and never changes it. Read `player` only inside
 * the functions and deriveds here: a value taken from it once, when this is
 * made, never changes again, and the wrong next song is loaded ahead.
 */
import {
	cachedTrackRatings,
	readTrackRatings,
	warmTrackRatings,
	type TrackRatings
} from '$lib/features/library/queries/ratings.svelte';
import type { QueueItem } from '$lib/features/player/playback/types';
import { toastStore } from '$lib/stores/toast';
import type { QueueState } from './playerQueueMethods';
import {
	computeNextAlbumIndex,
	computePreviousAlbumIndex,
	nextStep,
	previousStep,
	queueHasAlbums,
	upcomingIndexes,
	type Step
} from './playerQueueOps';
import { dealLap } from './playerUtils';
import { radioSession } from './radioSession.svelte';
import { repeat, type RepeatMode } from './repeat.svelte';
import { libraryTrackId, skipByRating, skippedRating } from './skipByRating.svelte';

// How long a pick waits for the queue's ratings before it plays on without them.
const RATINGS_WAIT_MS = 5000;

interface Pick {
	step: Step | null;
	/** Tracks are left that the floor passes over. */
	floorStopped: boolean;
}

function withinTime<T>(promise: Promise<T>, ms: number): Promise<T> {
	let timer: ReturnType<typeof setTimeout> | undefined;
	const late = new Promise<never>((_, reject) => {
		timer = setTimeout(() => reject(new Error('timed out')), ms);
	});
	return Promise.race([promise, late]).finally(() => clearTimeout(timer));
}

/** `shared`: the queue is not the person's own, so their Repeat and rating floor wait. */
export function createPlayOrder(
	player: Readonly<QueueState & { playId: number; shared: boolean }>
) {
	// A failed ratings read was told once; the next good read clears it.
	let ratingsReadFailed = false;
	// A repeating shuffled queue's next lap, dealt once for the queue's length
	// and last track, so what plays next holds still until the lap starts.
	let lap: { key: string; order: number[] } | null = null;

	// A station never runs out, so Repeat waits while one plays.
	const repeatMode = $derived<RepeatMode>(
		radioSession.active || player.shared ? 'off' : repeat.mode
	);
	// The library tracks the rating floor judges; none while it is off.
	const floorTrackIds = $derived(
		skipByRating.on && !player.shared
			? player.queue.map(libraryTrackId).filter((id): id is string => id !== null)
			: []
	);
	// What the cache holds of their ratings, followed as it changes.
	const cachedRatings = $derived(
		floorTrackIds.length > 0 ? cachedTrackRatings(floorTrackIds) : null
	);
	const hasNext = $derived(next() !== null);
	const hasPrevious = $derived(previous() !== null);
	const upcoming = $derived(itemAt(atEnd()));
	const upcomingCount = $derived.by(() => {
		const indexes = upcomingIndexes(
			player.queue.length,
			player.currentIndex,
			player.shuffleEnabled,
			player.shuffleOrder,
			nextLap()
		);
		return cachedRatings === null ? indexes.length : indexes.filter(plays(cachedRatings)).length;
	});
	// Album-skip is disabled under shuffle, which has no album boundaries.
	const skipsAlbums = $derived(!player.shuffleEnabled && queueHasAlbums(player.queue));
	const nextAlbum = $derived(
		skipsAlbums ? computeNextAlbumIndex(player.queue, player.currentIndex) : null
	);
	const previousAlbum = $derived(
		skipsAlbums ? computePreviousAlbumIndex(player.queue, player.currentIndex) : null
	);
	const trackNumber = $derived(
		player.shuffleEnabled && player.shuffleOrder.length > 0
			? player.shuffleOrder.indexOf(player.currentIndex) + 1 || player.currentIndex + 1
			: player.currentIndex + 1
	);

	$effect.root(() => {
		$effect(() => {
			// Reads only what no lookup holds, again after the cache lets one go. A read that
			// failed waits for that, any other rating's answer, a queue edit or the next pick.
			if (cachedRatings !== null) warmTrackRatings(floorTrackIds);
		});
	});

	/** Whether the queue item at an index plays under the floor, given these ratings. */
	function plays(ratings: TrackRatings | null): (index: number) => boolean {
		if (player.shared) return () => true;
		const floor = skipByRating.floor;
		return (index) => skippedRating(floor, ratings, player.queue[index]) === null;
	}

	/**
	 * The order the queue plays in again once it runs out, or null when it
	 * stops at its end. A shuffled queue deals a fresh order for each lap.
	 */
	function nextLap(): number[] | null {
		const { length } = player.queue;
		if (repeatMode !== 'queue' || length === 0) return null;
		if (!player.shuffleEnabled) return Array.from({ length }, (_, i) => i);
		const last = player.shuffleOrder.at(-1);
		const key = `${length}:${last}`;
		if (lap?.key !== key) lap = { key, order: dealLap(length, last) };
		return lap.order;
	}

	function itemAt(step: Step | null): QueueItem | null {
		return step === null ? null : (player.queue[step.index] ?? null);
	}

	// Next and previous pass over the tracks the rating floor skips, by the
	// ratings given, else by what the cache holds.
	function stepAfter(index: number, ratings: TrackRatings | null): Step | null {
		return nextStep(
			index,
			player.queue.length,
			player.shuffleEnabled,
			player.shuffleOrder,
			nextLap(),
			plays(ratings)
		);
	}
	function next(ratings: TrackRatings | null = cachedRatings): Step | null {
		return stepAfter(player.currentIndex, ratings);
	}
	function previous(ratings: TrackRatings | null = cachedRatings): Step | null {
		return previousStep(
			player.currentIndex,
			player.queue.length,
			player.shuffleEnabled,
			player.shuffleOrder,
			repeatMode === 'queue',
			plays(ratings)
		);
	}
	/** What plays when the current track ends by itself: itself again under "Repeat: this track". */
	function atEnd(ratings: TrackRatings | null = cachedRatings): Step | null {
		const index = player.currentIndex;
		if (repeatMode === 'one' && player.queue[index]) return { index, lap: null };
		return next(ratings);
	}

	/**
	 * The queue's ratings for a pick, waiting for a read the cache lacks. A
	 * read that fails or is slow lets everything play, with one note.
	 */
	async function ratingsForPick(): Promise<TrackRatings | null> {
		try {
			const ratings = await withinTime(readTrackRatings(floorTrackIds), RATINGS_WAIT_MS);
			ratingsReadFailed = false;
			return ratings;
		} catch {
			if (!ratingsReadFailed) {
				toastStore.notify("Couldn't read your ratings, so nothing was skipped.", 'warning');
			}
			ratingsReadFailed = true;
			return null;
		}
	}

	return {
		/** What happens at the queue's end, or a track's; off while a station plays. */
		get repeatMode() {
			return repeatMode;
		},
		/** The library tracks the rating floor judges; empty while it is off. */
		get floorTrackIds() {
			return floorTrackIds;
		},
		/** What the cache holds of the queue's ratings while the floor is on, else null. */
		get ratings() {
			return cachedRatings;
		},
		get hasNext() {
			return hasNext;
		},
		get hasPrevious() {
			return hasPrevious;
		},
		/** The track that plays when this one ends, by what the cache holds of the ratings. */
		get upcoming() {
			return upcoming;
		},
		/** How many tracks are still to play, less those the rating floor passes over. */
		get upcomingCount() {
			return upcomingCount;
		},
		/** Where Next album and Previous album land, or null when they cannot. */
		get nextAlbum() {
			return nextAlbum;
		},
		get previousAlbum() {
			return previousAlbum;
		},
		/** The playing track's place in the order it plays in, from 1. */
		get trackNumber() {
			return trackNumber;
		},
		next,
		atEnd,

		/** The song after the one at `index`, in play order. */
		after: (index: number): QueueItem | null => itemAt(stepAfter(index, cachedRatings)),

		/**
		 * Hands `use` the next or previous track, or the one that follows the
		 * current one's end: at once while the floor is off, else once the
		 * ratings are read, and never when another play began meanwhile.
		 */
		pick(move: 'next' | 'previous' | 'end', use: (picked: Pick) => void): void {
			const find = { next, previous, end: atEnd }[move];
			const any = find(null);
			if (any === null || floorTrackIds.length === 0) {
				use({ step: any, floorStopped: false });
				return;
			}
			const play = player.playId;
			void ratingsForPick().then((ratings) => {
				if (player.playId !== play) return;
				const step = find(ratings);
				use({ step, floorStopped: step === null });
			});
		},

		/**
		 * The shuffled order a step past the queue's end starts, or null when the
		 * step stays in this lap. The lap after it is dealt afresh.
		 */
		lapOf(step: Step): number[] | null {
			if (!step.lap || !player.shuffleEnabled) return null;
			if (step.lap.length !== player.queue.length) return null;
			lap = null;
			return [...step.lap];
		}
	};
}
