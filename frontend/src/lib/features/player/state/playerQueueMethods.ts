import type { QueueItem, SourceType } from '$lib/features/player/playback/types';
import { toastStore } from '$lib/stores/toast';
import { changeItemSource, updateItemByPlaylistTrackId } from './playerPlaybackMethods';
import { reorderItems } from './playerQueueOps';
import { nextEntryId, showQueueMutationToast, stampOrigin } from './playerUtils';
import { radioSession } from './radioSession.svelte';
import type { SharedQueue } from './sharedQueue.svelte';

/** Maximum additive DJ/queue edits kept on the entry-ID Undo stack. */
export const MAX_UNDO = 5;

export interface QueueEdit {
	/** Human-readable label shown for this Undo step. */
	label?: string;
	/** Insert `insert` immediately after the item with this `entryId` in play order. */
	insertAfterEntryId?: string;
	/** Or insert at an explicit play-order position (clamped strictly after current). */
	insertAt?: number;
	/** Items to insert into the upcoming queue. */
	insert?: QueueItem[];
	/** Upcoming entry IDs to remove (never removes the playing or already-played tracks). */
	removeEntryIds?: readonly string[];
	/** Whether inserted entry IDs push onto the Undo stack (default `true`). */
	recordUndo?: boolean;
}

export interface QueueEditResult {
	insertedEntryIds: string[];
	removedEntryIds: string[];
}

interface UndoEntry {
	label: string;
	insertedEntryIds: string[];
}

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
	stop(): void;
	/** Optional notification when the additive Undo stack changes. */
	onUndoChange?: () => void;
}

/** Play order as queue indices (matching `shuffleOrder` when shuffle is active). */
function playOrderOf(state: QueueState): number[] {
	if (state.shuffleEnabled && state.shuffleOrder.length === state.queue.length) {
		return state.shuffleOrder;
	}
	return state.queue.map((_, i) => i);
}

/** Queue indices strictly after `currentIndex` in the active play order. */
function upcomingIndexSet(state: QueueState): Set<number> {
	const order = playOrderOf(state);
	const currentPos = order.indexOf(state.currentIndex);
	if (currentPos < 0) return new Set();
	return new Set(order.slice(currentPos + 1));
}

/** `state` without the item at `index`; when that one was playing, the item after it in play order is current. */
function without(state: QueueState, index: number): QueueState {
	const { currentIndex, shuffleEnabled, shuffleOrder } = state;
	const queue = state.queue.filter((_, i) => i !== index);
	const nextShuffleOrder = shuffleEnabled
		? shuffleOrder.filter((i) => i !== index).map((i) => (i > index ? i - 1 : i))
		: shuffleOrder;
	let nextCurrentIndex: number;
	if (index === currentIndex) {
		const shufflePos = shuffleEnabled ? shuffleOrder.indexOf(index) : -1;
		if (shuffleEnabled && shufflePos >= 0 && nextShuffleOrder.length > 0) {
			nextCurrentIndex = nextShuffleOrder[Math.min(shufflePos, nextShuffleOrder.length - 1)];
		} else {
			nextCurrentIndex = Math.min(index, queue.length - 1);
		}
	} else {
		nextCurrentIndex = currentIndex > index ? currentIndex - 1 : currentIndex;
	}
	return {
		queue,
		currentIndex: nextCurrentIndex,
		shuffleEnabled,
		shuffleOrder: nextShuffleOrder
	};
}

/** Stamps `items` with origin and unique `entryId`s that do not collide with `existing`. */
function stampUnique(
	existing: readonly QueueItem[],
	items: QueueItem[]
): (QueueItem & { entryId: string })[] {
	const usedIds = new Set(
		existing.map((entry) => entry.entryId).filter((id): id is string => Boolean(id))
	);
	return stampOrigin(items).map((item) => {
		let eid = item.entryId ?? nextEntryId();
		if (usedIds.has(eid)) eid = nextEntryId();
		usedIds.add(eid);
		return { ...item, entryId: eid };
	});
}

/** The edits of a player's queue. None uses `this`, so each can be passed on by itself. */
export function createQueueEdits(holder: QueueHolder) {
	let undoStack: UndoEntry[] = [];

	function upcomingEntryIds(state: QueueState): Set<string> {
		const ids = new Set<string>();
		for (const idx of upcomingIndexSet(state)) {
			const eid = state.queue[idx]?.entryId;
			if (eid) ids.add(eid);
		}
		return ids;
	}

	function clearUndo(): void {
		if (undoStack.length === 0) return;
		undoStack = [];
		holder.onUndoChange?.();
	}

	/**
	 * Atomically removes upcoming `removeEntryIds` and/or inserts `insert` into
	 * play order without resetting or interrupting the currently playing track.
	 */
	function applyQueueEdit(edit: QueueEdit): QueueEditResult {
		const state = holder.read();
		if (state.queue.length === 0) {
			return { insertedEntryIds: [], removedEntryIds: [] };
		}

		let newQueue = [...state.queue];
		let newCurrentIndex = state.currentIndex;
		let newShuffleOrder = state.shuffleEnabled ? [...state.shuffleOrder] : state.shuffleOrder;
		const removedEntryIds: string[] = [];

		if (edit.removeEntryIds && edit.removeEntryIds.length > 0) {
			const wantRemove = new Set(edit.removeEntryIds);
			const upcoming = upcomingIndexSet({
				queue: newQueue,
				currentIndex: newCurrentIndex,
				shuffleEnabled: state.shuffleEnabled,
				shuffleOrder: newShuffleOrder
			});
			const removedIndices = new Set<number>();
			for (let idx = 0; idx < newQueue.length; idx++) {
				const eid = newQueue[idx].entryId;
				if (upcoming.has(idx) && eid && wantRemove.has(eid)) {
					removedIndices.add(idx);
					removedEntryIds.push(eid);
				}
			}
			if (removedIndices.size > 0) {
				const indexMap = new Map<number, number>();
				let shift = 0;
				for (let i = 0; i < newQueue.length; i++) {
					if (removedIndices.has(i)) shift++;
					else indexMap.set(i, i - shift);
				}
				newQueue = newQueue.filter((_, i) => !removedIndices.has(i));
				newCurrentIndex = indexMap.get(newCurrentIndex) ?? 0;
				if (state.shuffleEnabled) {
					newShuffleOrder = newShuffleOrder
						.filter((i) => !removedIndices.has(i))
						.map((i) => indexMap.get(i)!);
				}
			}
		}

		const insertedEntryIds: string[] = [];
		if (edit.insert && edit.insert.length > 0) {
			const stamped = stampUnique(newQueue, edit.insert);

			const order = playOrderOf({
				queue: newQueue,
				currentIndex: newCurrentIndex,
				shuffleEnabled: state.shuffleEnabled,
				shuffleOrder: newShuffleOrder
			});
			const curPos = order.indexOf(newCurrentIndex);
			const minPos = Math.max(0, curPos + 1);
			let targetPlayPos = order.length;
			let refuseInsert = false;

			if (edit.insertAfterEntryId) {
				const anchorIdx = newQueue.findIndex((item) => item.entryId === edit.insertAfterEntryId);
				const anchorPos = anchorIdx >= 0 ? order.indexOf(anchorIdx) : -1;
				if (anchorPos < 0 || anchorPos < curPos) {
					refuseInsert = true;
				} else {
					targetPlayPos = Math.max(minPos, anchorPos + 1);
				}
			} else if (edit.insertAt !== undefined) {
				targetPlayPos = Math.max(minPos, Math.min(edit.insertAt, order.length));
			}

			if (!refuseInsert) {
				if (!state.shuffleEnabled) {
					newQueue.splice(targetPlayPos, 0, ...stamped);
				} else {
					const base = newQueue.length;
					newQueue = [...newQueue, ...stamped];
					const addedIndices = stamped.map((_, i) => base + i);
					newShuffleOrder = [...newShuffleOrder];
					newShuffleOrder.splice(targetPlayPos, 0, ...addedIndices);
				}

				for (const item of stamped) {
					insertedEntryIds.push(item.entryId);
				}
			}
		}

		if (removedEntryIds.length === 0 && insertedEntryIds.length === 0) {
			return { insertedEntryIds, removedEntryIds };
		}

		holder.set({
			queue: newQueue,
			currentIndex: newCurrentIndex,
			shuffleOrder: newShuffleOrder
		});
		holder.persist();

		if (insertedEntryIds.length > 0 && edit.recordUndo !== false) {
			undoStack = [...undoStack, { label: edit.label ?? 'Queue edit', insertedEntryIds }].slice(
				-MAX_UNDO
			);
			holder.onUndoChange?.();
		}

		return { insertedEntryIds, removedEntryIds };
	}

	/**
	 * Undoes the newest additive queue edit by removing only its surviving
	 * upcoming entry IDs in play order (safe under Shuffle and manual edits).
	 */
	function undoLastQueueEdit(): boolean {
		const upcoming = upcomingEntryIds(holder.read());
		while (undoStack.length > 0) {
			const top = undoStack[undoStack.length - 1];
			undoStack = undoStack.slice(0, -1);
			const toRemove = top.insertedEntryIds.filter((id) => upcoming.has(id));
			if (toRemove.length > 0) {
				applyQueueEdit({ removeEntryIds: toRemove, recordUndo: false });
				holder.onUndoChange?.();
				return true;
			}
		}
		holder.onUndoChange?.();
		return false;
	}

	function canUndoQueueEdit(): boolean {
		if (undoStack.length === 0) return false;
		const upcoming = upcomingEntryIds(holder.read());
		return undoStack.some((entry) => entry.insertedEntryIds.some((id) => upcoming.has(id)));
	}

	function lastUndoLabel(): string | null {
		if (undoStack.length === 0) return null;
		const upcoming = upcomingEntryIds(holder.read());
		for (let i = undoStack.length - 1; i >= 0; i--) {
			if (undoStack[i].insertedEntryIds.some((id) => upcoming.has(id))) {
				return undoStack[i].label;
			}
		}
		return null;
	}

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

	/**
	 * Reinserts a previously removed already-played track at `playPos` (clamped
	 * strictly before the current track) without interrupting playback.
	 */
	function reinsertBeforeCurrent(item: QueueItem, playPos: number): boolean {
		const state = holder.read();
		if (state.queue.length === 0) return false;
		const [stamped] = stampUnique(state.queue, [item]);

		if (!state.shuffleEnabled) {
			const at = Math.max(0, Math.min(playPos, state.currentIndex));
			const newQueue = [...state.queue];
			newQueue.splice(at, 0, stamped);
			holder.set({ queue: newQueue, currentIndex: state.currentIndex + 1 });
		} else {
			const curPos = state.shuffleOrder.indexOf(state.currentIndex);
			if (curPos < 0) return false;
			const at = Math.max(0, Math.min(playPos, curPos));
			const insertedIdx = state.queue.length;
			const newOrder = [...state.shuffleOrder];
			newOrder.splice(at, 0, insertedIdx);
			holder.set({
				queue: [...state.queue, stamped],
				shuffleOrder: newOrder
			});
		}
		holder.persist();
		return true;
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
		clearUndo();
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
		appendQueueSilent: own(appendQueueSilent),
		applyQueueEdit: own(applyQueueEdit),
		undoLastQueueEdit: own(undoLastQueueEdit),
		canUndoQueueEdit,
		lastUndoLabel,
		clearUndo,
		regenerateShuffleOrder: own(regenerateShuffleOrder),
		dropTracks: own(dropTracks),
		reinsertBeforeCurrent: own(reinsertBeforeCurrent),
		removeFromQueue: own(removeFromQueue),
		reorderQueue: own(reorderQueue),
		reorderShuffleOrder: own(reorderShuffleOrder),
		clearQueue: own(clearQueue),
		changeTrackSource: own(changeTrackSource),
		patchQueueItemByPlaylistTrackId: own(patchQueueItemByPlaylistTrackId),
		updateQueueItemByPlaylistTrackId: own(updateQueueItemByPlaylistTrackId)
	};
}
