import type { QueueItem, SourceType } from '$lib/features/player/playback/types';
import { toastStore } from '$lib/stores/toast';
import { changeItemSource, updateItemByPlaylistTrackId } from './playerPlaybackMethods';
import { reorderItems } from './playerQueueOps';
import { authStore } from '$lib/stores/authStore.svelte';
import { buildResumeState, restoreSessionData, type ResumeState } from './playerSessionManager';
import { settleQueueSave } from './queueSync.svelte';
import { repeat, type RepeatMode } from './repeat.svelte';
import { showQueueMutationToast, stampOrigin, type StoredSession } from './playerUtils';
import { radioSession } from './radioSession.svelte';
import type { SharedQueue } from './sharedQueue.svelte';

export interface QueueState {
	queue: QueueItem[];
	currentIndex: number;
	shuffleEnabled: boolean;
	shuffleOrder: number[];
}

/** The player whose queue these edit. */
interface QueueHolder {
	/** The queue that has the player and is not the person's own: it takes what is added. */
	shared(): SharedQueue | null;
	/** An edit that does nothing while a shared queue has the player. */
	own<Args extends unknown[], Result>(
		edit: (...args: Args) => Result
	): (...args: Args) => Result | undefined;
	read(): QueueState;
	/** Takes what an edit changed. Nothing is stored until `persist`. */
	set(next: Partial<QueueState>): void;
	persist(): void;
	/** Plays the item now at `index`, which stores the session itself. */
	load(index: number): void;
	start(items: QueueItem[]): void;
	resume(state: ResumeState, sameSongs: boolean): void;
	stop(): void;
}

/** `state` without the item at `index`; when that one was playing, the item after it is current. */
function without(state: QueueState, index: number): QueueState {
	const { currentIndex, shuffleEnabled, shuffleOrder } = state;
	const queue = state.queue.filter((_, i) => i !== index);
	const stays = currentIndex > index ? currentIndex - 1 : currentIndex;
	return {
		queue,
		currentIndex: index === currentIndex ? Math.min(index, queue.length - 1) : stays,
		shuffleEnabled,
		shuffleOrder: shuffleEnabled
			? shuffleOrder.filter((i) => i !== index).map((i) => (i > index ? i - 1 : i))
			: shuffleOrder
	};
}

/** The edits of a player's queue. None uses `this`, so each can be passed on by itself. */
export function createQueueEdits(holder: QueueHolder) {
	function append(items: QueueItem[]): void {
		const { queue, shuffleEnabled, shuffleOrder } = holder.read();
		holder.set({
			queue: [...queue, ...stampOrigin(items, 'manual')],
			shuffleOrder: shuffleEnabled
				? [...shuffleOrder, ...items.map((_, i) => queue.length + i)]
				: shuffleOrder
		});
		holder.persist();
	}

	function addMultipleToQueue(items: QueueItem[]): void {
		if (items.length === 0) return;
		const shared = holder.shared();
		if (shared) return shared.add(items, false);
		if (holder.read().queue.length === 0) holder.start(items);
		else append(items);
		showQueueMutationToast('queue', items.length);
	}

	function appendQueueSilent(items: QueueItem[]): void {
		if (items.length > 0) append(items);
	}

	function playMultipleNext(items: QueueItem[]): void {
		if (items.length === 0) return;
		const shared = holder.shared();
		if (shared) return shared.add(items, true);
		const { queue, currentIndex, shuffleEnabled, shuffleOrder } = holder.read();
		if (queue.length === 0) {
			holder.start(items);
		} else {
			const at = currentIndex + 1;
			const newQueue = [...queue];
			newQueue.splice(at, 0, ...stampOrigin(items, 'manual'));
			let newOrder = shuffleOrder;
			if (shuffleEnabled) {
				newOrder = shuffleOrder.map((i) => (i >= at ? i + items.length : i));
				newOrder.splice(newOrder.indexOf(currentIndex) + 1, 0, ...items.map((_, i) => at + i));
			}
			holder.set({ queue: newQueue, shuffleOrder: newOrder });
			holder.persist();
		}
		showQueueMutationToast('next', items.length);
	}

	function regenerateShuffleOrder(): void {
		const { queue, currentIndex, shuffleEnabled, shuffleOrder } = holder.read();
		if (!shuffleEnabled || queue.length === 0) return;

		// Find current position in shuffle order (not raw queue index)
		const currentShufflePos = shuffleOrder.indexOf(currentIndex);

		// Keep everything up to and including current position (played + now playing)
		const kept =
			currentShufflePos >= 0 ? shuffleOrder.slice(0, currentShufflePos + 1) : [currentIndex];
		const keptSet = new Set(kept);

		// Everything else (including newly-appended indices) gets reshuffled
		const remaining = Array.from({ length: queue.length }, (_, i) => i).filter(
			(i) => !keptSet.has(i)
		);
		for (let i = remaining.length - 1; i > 0; i--) {
			const j = Math.floor(Math.random() * (i + 1));
			[remaining[i], remaining[j]] = [remaining[j], remaining[i]];
		}

		holder.set({ shuffleOrder: [...kept, ...remaining] });
		holder.persist();
	}

	/** Takes library tracks a removal took out of the library out of the queue. */
	function dropTracks(trackIds: readonly string[]): void {
		const gone = new Set(trackIds);
		const isGone = (item: QueueItem | undefined) =>
			item?.sourceType === 'local' && gone.has(item.trackSourceId);
		let state = holder.read();
		// From the end, so every index still names its item; the current one goes last.
		for (let index = state.queue.length - 1; index >= 0; index--) {
			if (index === state.currentIndex || !isGone(state.queue[index])) continue;
			state = without(state, index);
		}
		holder.set(state);
		if (isGone(state.queue[state.currentIndex])) removeFromQueue(state.currentIndex);
		else holder.persist();
	}

	function removeFromQueue(index: number): void {
		const state = holder.read();
		if (index < 0 || index >= state.queue.length) return;
		if (state.queue.length <= 1) {
			holder.stop();
			return;
		}
		const next = without(state, index);
		holder.set(next);
		if (index === state.currentIndex) holder.load(next.currentIndex);
		else holder.persist();
	}

	function reorderQueue(fromIndex: number, toIndex: number): void {
		const { queue, currentIndex } = holder.read();
		const isRow = (index: number) => index >= 0 && index < queue.length;
		if (fromIndex !== toIndex && isRow(fromIndex) && isRow(toIndex)) {
			let newIndex = currentIndex;
			if (currentIndex === fromIndex) newIndex = toIndex;
			else if (fromIndex < currentIndex && toIndex >= currentIndex) newIndex = currentIndex - 1;
			else if (fromIndex > currentIndex && toIndex <= currentIndex) newIndex = currentIndex + 1;
			holder.set({ queue: reorderItems(queue, fromIndex, toIndex), currentIndex: newIndex });
		}
		holder.persist();
	}

	function reorderShuffleOrder(fromPos: number, toPos: number): void {
		const { shuffleOrder } = holder.read();
		holder.set({ shuffleOrder: reorderItems(shuffleOrder, fromPos, toPos) });
		holder.persist();
	}

	function clearQueue(): void {
		radioSession.end();
		const { queue, currentIndex } = holder.read();
		const current = queue[currentIndex];
		if (!current) {
			holder.stop();
			return;
		}
		holder.set({ queue: [current], currentIndex: 0, shuffleEnabled: false, shuffleOrder: [] });
		holder.persist();
	}

	function changeTrackSource(index: number, newSourceType: SourceType): void {
		const { queue, currentIndex } = holder.read();
		if (index < 0 || index >= queue.length) return;
		if (index === currentIndex) {
			toastStore.notify('Cannot change source for the currently playing track', 'warning');
			return;
		}
		const r = changeItemSource(queue, index, newSourceType);
		if (r.error) {
			toastStore.notify(r.error, 'warning');
			return;
		}
		holder.set({ queue: r.newQueue });
		holder.persist();
	}

	/** Radio hydration: patch a not-yet-playing item (video id / preview URL)
	 * without touching the current track. */
	function patchQueueItemByPlaylistTrackId(
		playlistTrackId: string,
		patch: Partial<QueueItem>
	): boolean {
		const { queue, currentIndex } = holder.read();
		const index = queue.findIndex((q) => q.playlistTrackId === playlistTrackId);
		if (index < 0 || index === currentIndex) return false;
		const newQueue = [...queue];
		newQueue[index] = { ...newQueue[index], ...patch };
		holder.set({ queue: newQueue });
		holder.persist();
		return true;
	}

	function updateQueueItemByPlaylistTrackId(
		playlistTrackId: string,
		newSourceType: SourceType,
		newTrackSourceId: string,
		newFormat?: string,
		plexRatingKey?: string
	): void {
		const { queue, currentIndex } = holder.read();
		const newQueue = updateItemByPlaylistTrackId(
			queue,
			playlistTrackId,
			currentIndex,
			newSourceType,
			newTrackSourceId,
			newFormat,
			plexRatingKey
		);
		if (!newQueue) return;
		holder.set({ queue: newQueue });
		holder.persist();
	}

	const { own } = holder;
	return {
		addMultipleToQueue,
		playMultipleNext,
		resumeSession: own((sameSongs: boolean = false) => {
			const stored = restoreSessionData();
			const resume = stored && buildResumeState(stored);
			if (resume) holder.resume(resume, sameSongs);
		}),
		restoreNamedQueue: own((saved: { session: StoredSession; repeat: RepeatMode }) => {
			if (saved.session.userId !== authStore.user?.id) return;
			const resume = buildResumeState(saved.session);
			if (!resume) return;
			radioSession.end();
			repeat.set(saved.repeat);
			holder.resume(resume, false);
			// Choosing a snapshot is an edit even if only the position changed.
			holder.persist();
			settleQueueSave();
		}),
		appendQueueSilent: own(appendQueueSilent),
		regenerateShuffleOrder: own(regenerateShuffleOrder),
		dropTracks: own(dropTracks),
		removeFromQueue: own(removeFromQueue),
		reorderQueue: own(reorderQueue),
		reorderShuffleOrder: own(reorderShuffleOrder),
		clearQueue: own(clearQueue),
		changeTrackSource: own(changeTrackSource),
		patchQueueItemByPlaylistTrackId: own(patchQueueItemByPlaylistTrackId),
		updateQueueItemByPlaylistTrackId: own(updateQueueItemByPlaylistTrackId)
	};
}
