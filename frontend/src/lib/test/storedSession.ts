import { createStore, get } from 'idb-keyval';
import {
	QUEUE_DB,
	QUEUE_KEY,
	QUEUE_STORE,
	type StoredSession
} from '$lib/features/player/state/storedSession';

let n = 0;

/** A fresh module instance, like another tab or a reload. */
export const freshStore = () =>
	import(
		/* @vite-ignore */ `/src/lib/features/player/state/storedSession.ts?tab=${n++}`
	) as Promise<typeof import('$lib/features/player/state/storedSession')>;

/** What a fresh instance resumes for `userId` after this page's writes land. */
export async function readStored(userId: string): Promise<StoredSession | null> {
	const { flushStoredQueue } = await import('$lib/features/player/state/storedSession');
	await flushStoredQueue();
	return await (await freshStore()).loadStoredSession(userId);
}

/** Another tab's store, committed to disk. */
export async function storeAsAnotherTab(session: StoredSession): Promise<void> {
	const store = await freshStore();
	store.storeSessionData(session);
	await store.flushStoredQueue();
}

/** Another tab forgets the session, including its IndexedDB record. */
export async function forgetAsAnotherTab(): Promise<void> {
	const store = await freshStore();
	store.storeSessionData(null);
}

/** The raw IndexedDB queue record, if one is stored. */
export function queueOnDisk(): Promise<unknown> {
	return get(QUEUE_KEY, createStore(QUEUE_DB, QUEUE_STORE));
}
