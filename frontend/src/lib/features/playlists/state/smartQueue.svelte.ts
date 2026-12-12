import type { TrackView } from '$lib/features/library/queries/types';
import {
	buildDiscoveryQueueFromLocal,
	withPlayedFrom
} from '$lib/features/player/playback/queueHelpers';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { toastStore } from '$lib/stores/toast';
import { fetchSmartTracks } from '../queries/smart.svelte';

const BATCH = 500;

const toQueue = (tracks: TrackView[]) =>
	withPlayedFrom(buildDiscoveryQueueFromLocal(tracks), { kind: 'library' });

/** Songs already read, and the cursor that reads on from them. */
export interface SmartLoaded {
	tracks: TrackView[];
	next: string | null;
}

// Plays every song a smart playlist matches: the first page at once, the
// rest appended in the background as the cursor walks on. A new start
// stops the walk before it.
export function createSmartQueue() {
	let controller: AbortController | null = null;
	let starting = $state<'play' | 'shuffle' | null>(null);

	function abort() {
		controller?.abort();
		controller = null;
		starting = null;
	}

	async function walk(ac: AbortController, id: string, after: string, shuffle: boolean) {
		let next: string | null = after;
		try {
			while (next !== null) {
				const page = await fetchSmartTracks(id, next, BATCH, ac.signal);
				if (ac.signal.aborted) return;
				const batch = toQueue(page.items);
				if (batch.length > 0) {
					playerStore.appendQueueSilent(batch);
					if (shuffle) playerStore.regenerateShuffleOrder();
				}
				next = page.next_cursor;
			}
		} catch {
			if (!ac.signal.aborted) {
				toastStore.show({ message: "Couldn't load the rest of the songs.", type: 'error' });
			}
		} finally {
			if (controller === ac) controller = null;
		}
	}

	/** Plays from `index` in `loaded` when given, else from the first match. */
	async function start(id: string, shuffle: boolean, loaded?: SmartLoaded, index = 0) {
		abort();
		const ac = new AbortController();
		controller = ac;
		let first = loaded;
		if (!first) {
			starting = shuffle ? 'shuffle' : 'play';
			try {
				const page = await fetchSmartTracks(id, null, BATCH, ac.signal);
				first = { tracks: page.items, next: page.next_cursor };
			} catch {
				if (!ac.signal.aborted) {
					toastStore.show({ message: "Couldn't start playback", type: 'error' });
				}
				return;
			} finally {
				if (controller === ac) starting = null;
			}
		}
		if (ac.signal.aborted) return;
		const queue = toQueue(first.tracks);
		if (queue.length === 0) {
			controller = null;
			toastStore.show({ message: 'No matching songs yet.', type: 'info' });
			return;
		}
		playerStore.playQueue(queue, index, shuffle, ac);
		if (first.next) void walk(ac, id, first.next, shuffle);
		else controller = null;
	}

	return {
		/** Which start is reading its first page. */
		get starting() {
			return starting;
		},
		play: (id: string) => start(id, false),
		shuffle: (id: string) => start(id, true),
		playFrom: (id: string, loaded: SmartLoaded, index: number) => start(id, false, loaded, index),
		abort
	};
}
