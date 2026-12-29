import type { QueueItem, QueueOrigin } from '$lib/features/player/playback/types';
import { toastStore } from '$lib/stores/toast';

const VOLUME_STORAGE_KEY = 'droppedneedle_player_volume';

export function shuffleArray(length: number): number[] {
	const arr = Array.from({ length }, (_, i) => i);
	for (let i = arr.length - 1; i > 0; i--) {
		const j = Math.floor(Math.random() * (i + 1));
		[arr[i], arr[j]] = [arr[j], arr[i]];
	}
	return arr;
}

/** A fresh shuffle for a repeating queue's next lap, never starting on `lastPlayed`. */
export function dealLap(length: number, lastPlayed: number | undefined): number[] {
	const order = shuffleArray(length);
	if (length > 1 && order[0] === lastPlayed) [order[0], order[1]] = [order[1], order[0]];
	return order;
}

let entries = 0;

/** Next stable unique queue-entry id for this page session. */
export function nextEntryId(): string {
	return `q-${++entries}`;
}

/** The items as entries of a queue, each put there by `origin`, else by what it says itself. */
export function stampOrigin(items: QueueItem[], origin?: QueueOrigin): QueueItem[] {
	return items.map((item) => {
		const entry = ++entries;
		return {
			...item,
			queueOrigin: origin ?? item.queueOrigin ?? 'context',
			entry,
			entryId: item.entryId || `q-${entry}`
		};
	});
}

const stampedSharedItems = new WeakMap<QueueItem, QueueItem>();

/**
 * Stamps each item in a shared keeper's list with a unique `entryId`, reusing
 * one stamped copy per unstamped item so unchanged songs keep object identity
 * across `list` calls and armed preloads stay put.
 */
export function stampSharedList(items: QueueItem[]): QueueItem[] {
	const reserved: Record<string, true> = Object.create(null);
	for (const item of items) {
		if (item.entryId) reserved[item.entryId] = true;
		const knownId = stampedSharedItems.get(item)?.entryId;
		if (knownId) reserved[knownId] = true;
	}
	const used: Record<string, true> = Object.create(null);
	return items.map((item) => {
		if (item.entryId && !used[item.entryId]) {
			used[item.entryId] = true;
			return item;
		}
		const known = stampedSharedItems.get(item);
		if (known?.entryId && !used[known.entryId]) {
			used[known.entryId] = true;
			return known;
		}
		let entryId = nextEntryId();
		while (used[entryId] || reserved[entryId]) entryId = nextEntryId();
		const fresh = { ...item, entryId };
		if (!known) stampedSharedItems.set(item, fresh);
		used[entryId] = true;
		return fresh;
	});
}

// The listening room manages its queue inline, so its "added to queue" toasts are noise there.
let queueMutationToastsSuppressed = false;

export function setQueueMutationToastsSuppressed(suppressed: boolean): void {
	queueMutationToastsSuppressed = suppressed;
}

export function showQueueMutationToast(action: 'queue' | 'next', count: number): void {
	if (queueMutationToastsSuppressed) return;
	const label = count === 1 ? 'track' : 'tracks';
	if (action === 'queue') {
		toastStore.notify(
			count === 1 ? 'Added track to queue' : `Added ${count} ${label} to queue`,
			'info'
		);
		return;
	}
	toastStore.notify(
		count === 1 ? 'Queued track to play next' : `Queued ${count} ${label} to play next`,
		'info'
	);
}

/** The volume this browser was left at; one that is no number would keep every song from loading. */
export function getStoredVolume(): number {
	try {
		const raw = localStorage.getItem(VOLUME_STORAGE_KEY)?.trim();
		if (raw) {
			const stored = Number(raw);
			if (Number.isFinite(stored)) return Math.max(0, Math.min(100, stored));
		}
	} catch {
		/* empty */
	}
	return 75;
}

export function storeVolume(volume: number): void {
	if (!Number.isFinite(volume)) return;
	try {
		localStorage.setItem(VOLUME_STORAGE_KEY, String(volume));
	} catch {
		/* empty */
	}
}
