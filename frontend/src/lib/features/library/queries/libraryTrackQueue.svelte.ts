import type { QueueItem } from '$lib/features/player/playback/types';
import type { TrackView } from '$lib/features/library/queries/types';
import { toastStore } from '$lib/stores/toast';
import type { LibraryV3TracksParams } from './LibraryQueryKeyFactory';
import {
	fetchLibraryTracks,
	fetchLibraryTracksAt,
	libraryTrackParams,
	type LibraryTrackFilters,
	type LibraryTrackPage,
	type LibraryTrackSort
} from './libraryTracks';

const BATCH_SIZE = 500;

export interface LibraryTrackQueueHooks {
	buildQueue(tracks: TrackView[]): QueueItem[];
	/** `loader` is this list's own, aborted once the player has another queue. */
	playQueue(
		items: QueueItem[],
		startIndex: number,
		shuffle: boolean,
		loader: AbortController
	): void;
	appendQueue(items: QueueItem[]): void;
	reshuffle(): void;
}

/** How a start went: playing, nothing to play, or the first page failed (already said). */
export type LibraryTrackQueueStart = 'playing' | 'empty' | 'failed';

// Plays the local track list from a position (the top unless asked): the
// first page at once, the rest appended in the background as the cursor
// walks on. Shuffle walks the list's own shuffle, so every track comes once.
export function createLibraryTrackQueue(hooks: LibraryTrackQueueHooks) {
	let controller: AbortController | null = null;
	let loading = $state(false);
	let loaded = $state(0);
	let total = $state(0);

	function release(ac: AbortController) {
		if (controller === ac) {
			loading = false;
			controller = null;
		}
	}

	function abort() {
		controller?.abort();
		controller = null;
		loading = false;
	}

	async function walk(
		ac: AbortController,
		params: LibraryV3TracksParams,
		after: string,
		shuffle: boolean
	) {
		let next: string | null = after;
		try {
			while (next !== null) {
				const page = await fetchLibraryTracks(params, next, ac.signal);
				if (ac.signal.aborted) return;
				const batch = hooks.buildQueue(page.items);
				if (batch.length > 0) {
					hooks.appendQueue(batch);
					if (shuffle) hooks.reshuffle();
				}
				loaded += page.items.length;
				next = page.next ?? null;
			}
		} catch (error) {
			if (!ac.signal.aborted) {
				toastStore.fromError(
					error,
					`Couldn't load the rest of the tracks. ${loaded} of ${total} are ready.`
				);
			}
		} finally {
			release(ac);
		}
	}

	// Plays from `first` (or the list's page at `offset`), then walks the rest.
	async function play(
		sort: LibraryTrackSort,
		q: string,
		favorites: boolean,
		shuffle: boolean,
		first: LibraryTrackPage | null,
		filters: LibraryTrackFilters,
		offset = 0
	): Promise<LibraryTrackQueueStart> {
		abort();
		const ac = new AbortController();
		controller = ac;
		const params = libraryTrackParams(BATCH_SIZE, sort, q, favorites, filters);
		let page: LibraryTrackPage;
		try {
			page =
				first ??
				(offset > 0
					? await fetchLibraryTracksAt(params, offset, ac.signal)
					: await fetchLibraryTracks(params, null, ac.signal));
		} catch (error) {
			release(ac);
			if (ac.signal.aborted) return 'empty';
			toastStore.fromError(error, "Couldn't start playback");
			return 'failed';
		}
		const queue = hooks.buildQueue(page.items);
		if (ac.signal.aborted || queue.length === 0) {
			release(ac);
			return 'empty';
		}
		hooks.playQueue(queue, 0, shuffle, ac);
		loaded = page.items.length;
		total = Math.max(page.total - offset, loaded);
		if (page.next) {
			loading = true;
			void walk(ac, params, page.next, shuffle);
		} else {
			release(ac);
		}
		return 'playing';
	}

	return {
		get loading() {
			return loading;
		},
		get progressText() {
			return loading ? `Loading ${loaded.toLocaleString()} of ${total.toLocaleString()}` : null;
		},
		/**
		 * Plays the list in `sort` order, only the favourites and what
		 * `filters` keep when asked, continuing after `first` when given.
		 */
		playAll: (
			sort: LibraryTrackSort,
			q: string,
			first: LibraryTrackPage | null = null,
			favorites = false,
			filters: LibraryTrackFilters = {}
		) => play(sort, q, favorites, false, first, filters),
		/**
		 * Plays the list in `sort` order from the row at `offset` (its
		 * position in the list) to the end, only the favourites and what
		 * `filters` keep when asked.
		 */
		playFrom: (
			offset: number,
			sort: LibraryTrackSort,
			q: string,
			favorites = false,
			filters: LibraryTrackFilters = {}
		) => play(sort, q, favorites, false, null, filters, offset),
		/** Plays the list shuffled, only the favourites and what `filters` keep when asked. */
		shuffleAll: (q: string, favorites = false, filters: LibraryTrackFilters = {}) =>
			play('random', q, favorites, true, null, filters),
		abort
	};
}
