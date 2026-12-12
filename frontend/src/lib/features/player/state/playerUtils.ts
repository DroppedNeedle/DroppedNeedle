import type { NowPlaying, QueueItem, QueueOrigin } from '$lib/features/player/playback/types';
import { toastStore } from '$lib/stores/toast';

const VOLUME_STORAGE_KEY = 'droppedneedle_player_volume';
const SESSION_STORAGE_KEY = 'droppedneedle_player_session_v3';
// The old unversioned save held v2 stream addresses and no owner: it is dropped, never resumed.
const LEGACY_SESSION_STORAGE_KEY = 'droppedneedle_player_session';

export type StoredSession = {
	userId: string;
	nowPlaying: NowPlaying;
	queue: QueueItem[];
	currentIndex: number;
	progress: number;
	shuffleEnabled: boolean;
	shuffleOrder: number[];
};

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

/** The items as entries of a queue, each put there by `origin`, else by what it says itself. */
export function stampOrigin(items: QueueItem[], origin?: QueueOrigin): QueueItem[] {
	return items.map((item) => ({
		...item,
		queueOrigin: origin ?? item.queueOrigin ?? 'context',
		entry: ++entries
	}));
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

// The session the browser had no room for (a queue of some 10,000 songs) or would not
// keep: it holds while the page lives, and what is stored is an older one.
let unstored: StoredSession | null = null;

/** The saved session, only when it belongs to `userId`. Any other save is removed. */
export function getStoredSession(userId: string | undefined): StoredSession | null {
	if (unstored && unstored.userId === userId) return unstored;
	try {
		localStorage.removeItem(LEGACY_SESSION_STORAGE_KEY);
		if (!userId) return null;
		const stored = localStorage.getItem(SESSION_STORAGE_KEY);
		if (!stored) return null;
		const parsed = JSON.parse(stored);
		if (parsed?.userId === userId && parsed.nowPlaying) return parsed as StoredSession;
		localStorage.removeItem(SESSION_STORAGE_KEY);
	} catch {
		/* empty */
	}
	return null;
}

export function storeSessionData(data: StoredSession | null): void {
	unstored = null;
	try {
		if (data) {
			localStorage.setItem(SESSION_STORAGE_KEY, JSON.stringify(data));
		} else {
			localStorage.removeItem(SESSION_STORAGE_KEY);
			localStorage.removeItem(LEGACY_SESSION_STORAGE_KEY);
		}
	} catch {
		unstored = data;
	}
}
