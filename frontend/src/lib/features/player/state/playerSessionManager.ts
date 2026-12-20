import { authStore } from '$lib/stores/authStore.svelte';
import type { QueueItem } from '$lib/features/player/playback/types';
import {
	adoptResumed,
	getStoredSession,
	hasStoredSession as hasStored,
	loadStoredSession as loadStored,
	storeSessionData,
	type StoredSession
} from './storedSession';
import { stampOrigin } from './playerUtils';
import { queueChanged } from './queueSync.svelte';

/**
 * Saves the session under the signed-in user; with nobody signed in nothing is kept.
 * `send` passes it on to the person's other players as well.
 */
export function persistSession(held: Omit<StoredSession, 'userId'>, send: boolean): void {
	const userId = authStore.user?.id;
	if (!userId) return forgetSession();
	const session = { userId, ...held };
	storeSessionData(session);
	if (send) queueChanged(session);
}

/** Forgets the stored session, and the save of it that waits: a closed queue never saves. */
export function forgetSession(): void {
	storeSessionData(null);
	queueChanged(null);
}

export function restoreSessionData(): StoredSession | null {
	return getStoredSession(authStore.user?.id);
}

export function hasStoredSession(): boolean {
	return hasStored(authStore.user?.id);
}

export function loadStoredSession(): Promise<StoredSession | null> {
	return loadStored(authStore.user?.id);
}

export interface ResumeState {
	queue: QueueItem[];
	currentIndex: number;
	progress: number;
	shuffleEnabled: boolean;
	shuffleOrder: number[];
	currentItem: QueueItem;
}

/** Null for a session without a queue, which is a video played on its own. */
export function buildResumeState(session: StoredSession): ResumeState | null {
	const queue = stampOrigin(session.queue);
	adoptResumed(session.queue, queue);
	const currentItem = queue[session.currentIndex];
	if (!currentItem) return null;

	return {
		queue,
		currentIndex: session.currentIndex,
		progress: session.progress,
		shuffleEnabled: session.shuffleEnabled,
		shuffleOrder: session.shuffleOrder,
		currentItem
	};
}
