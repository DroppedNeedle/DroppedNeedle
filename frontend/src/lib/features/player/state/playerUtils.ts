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

export function getStoredVolume(): number {
	try {
		const stored = localStorage.getItem(VOLUME_STORAGE_KEY);
		if (stored !== null) return Math.max(0, Math.min(100, Number(stored)));
	} catch {
		/* empty */
	}
	return 75;
}

export function storeVolume(volume: number): void {
	try {
		localStorage.setItem(VOLUME_STORAGE_KEY, String(volume));
	} catch {
		/* empty */
	}
}
