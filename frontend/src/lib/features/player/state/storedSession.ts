/**
 * The person's own player session, stored apart from where they are in it.
 *
 * A small localStorage pointer (`POSITION_KEY`) holds `{ userId, rev,
 * nowPlaying, currentIndex, progress }`; it is written synchronously and is
 * the only thing that decides what resumes. The queue is one IndexedDB record
 * (`QUEUE_DB`/`QUEUE_STORE`, key `QUEUE_KEY`): the JSON string `{ rev,
 * ...session }`. An old 3.5 record (`V3_KEY`) is read for the upgrade and
 * stays the fallback when IndexedDB fails or cannot be relied on while a
 * write is due or in flight.
 *
 * Every disk write uses one fence, `ours(userId, rev)`: it re-reads the
 * pointer synchronously when it acts and acts only while the pointer still
 * names its rev (forget's delete acts only while no pointer exists). A late
 * write never replaces what the pointer names and a closed queue stays
 * closed. Readers use `pick`: this user's V3 first (with or without a rev,
 * since any V3 on disk was written after the last commit), else the
 * IndexedDB record, laying the pointer's spot over the record only when its
 * rev is the pointer's, else keeping the record's own spot. A 3.5 V3 with no
 * pointer upgrades through `storeSessionData`.
 *
 * Writes start at once when no write is waiting, otherwise coalesce 3 s after
 * a burst ends and at least every 15-18 s during a long burst. A write is not
 * time-bounded: hiding or leaving the page writes a due or in-flight queue to
 * `V3_KEY` synchronously before flushing.
 */
import { createStore, get, promisifyRequest } from 'idb-keyval';
import type { NowPlaying, QueueItem } from '$lib/features/player/playback/types';
import { authStore } from '$lib/stores/authStore.svelte';

export const POSITION_KEY = 'droppedneedle_player_position';
export const V3_KEY = 'droppedneedle_player_session_v3';
export const LEGACY_KEY = 'droppedneedle_player_session';
export const QUEUE_DB = 'droppedneedle-player';
export const QUEUE_STORE = 'session';
export const QUEUE_KEY = 'queue';
const QUEUE_WRITE_DELAY_MS = 3000;
const QUEUE_MAX_WAIT_MS = 15000;
const READ_WAIT_MS = 2000;

export type StoredSession = {
	userId: string;
	nowPlaying: NowPlaying;
	queue: QueueItem[];
	currentIndex: number;
	progress: number;
	shuffleEnabled: boolean;
	shuffleOrder: number[];
};

type Position = {
	userId: string;
	rev: string;
	nowPlaying: NowPlaying;
	currentIndex: number;
	progress: number;
};

type Pending = { rev: string; session: StoredSession };
type Held = { rev: string | undefined; session: StoredSession; lagging?: string };
type StoredRecord = StoredSession & { rev?: string };

let held: Held | null = null;
let pending: Pending | null = null;
let writing: (Pending & { done: Promise<void> }) | null = null;
let timer: ReturnType<typeof setTimeout> | null = null;
let windowSince = 0;
let loading: { key: string; promise: Promise<StoredSession | null> } | null = null;
let positionBroken = false;
let queueStore = createStore(QUEUE_DB, QUEUE_STORE);
const tab = Math.random().toString(36).slice(2);
let count = 0;
const newRev = (): string => `${tab}:${++count}`;

/** This user's pointer and raw string, null for none or another user's, undefined when unreadable. */
function peekPosition(
	userId: string | undefined
): { raw: string; value: Position } | null | undefined {
	try {
		const raw = localStorage.getItem(POSITION_KEY);
		if (raw === null) return null;
		const parsed = JSON.parse(raw) as Partial<Position> | null;
		if (!parsed || parsed.userId !== userId || typeof parsed.rev !== 'string') return null;
		return { raw, value: parsed as Position };
	} catch {
		return undefined;
	}
}

/** The rev at the start of a stored record string, if it has one. */
function revOf(raw: string | null): string | undefined {
	if (raw === null) return undefined;
	return /^\{"rev":"([^"]*)"/.exec(raw.slice(0, 80))?.[1];
}

/** The parsed record when it belongs to `userId` and has a song, else null. */
function parse(raw: string | null | undefined, userId: string): StoredRecord | null {
	if (!raw) return null;
	try {
		const parsed = JSON.parse(raw) as Partial<StoredRecord> | null;
		if (parsed?.userId === userId && parsed.nowPlaying) return parsed as StoredRecord;
	} catch {
		/* unreadable record */
	}
	return null;
}

function stripped(record: StoredRecord): StoredSession {
	const { rev: _rev, ...session } = record;
	return session;
}

function overlaid(record: StoredRecord, pos: { value: Position } | null): StoredRecord {
	if (!pos || record.rev !== pos.value.rev) return record;
	return {
		...record,
		nowPlaying: pos.value.nowPlaying,
		currentIndex: pos.value.currentIndex,
		progress: pos.value.progress
	};
}

/**
 * The record to resume for this user: their V3 first, else the IndexedDB
 * record; with no pointer only a V3 with no rev, which triggers the upgrade.
 */
function pick(
	userId: string,
	idbRaw: string | null | undefined,
	v3Raw: string | null | undefined,
	pos: { value: Position } | null
): StoredRecord | null {
	const v3 = parse(v3Raw, userId);
	if (!pos) return v3 && v3.rev === undefined ? v3 : null;
	if (v3) return overlaid(v3, pos);
	const idb = parse(idbRaw, userId);
	return idb ? overlaid(idb, pos) : null;
}

/** Whether the pointer still names `rev` (or this page still owns it while pointer writes fail). */
function ours(userId: string, rev: string): boolean {
	return positionBroken ? held?.rev === rev : peekPosition(userId)?.value.rev === rev;
}

/** The held session when its version is what the pointer names, with the pointer's spot laid over. */
export function getStoredSession(userId: string | undefined): StoredSession | null {
	if (!userId || !held || held.session.userId !== userId) return null;
	if (positionBroken) return held.session;
	const pos = peekPosition(userId);
	if (pos === undefined) return held.session;
	if (pos === null) return null;
	if (pos.value.rev === held.rev) {
		return {
			...held.session,
			nowPlaying: pos.value.nowPlaying,
			currentIndex: pos.value.currentIndex,
			progress: pos.value.progress
		};
	}
	if (pos.value.rev === held.lagging) return held.session;
	return null;
}

/** Whether a resume has a session to read for this user (without reading or deleting disk). */
export function hasStoredSession(userId: string | undefined): boolean {
	if (!userId) return false;
	const pos = peekPosition(userId);
	if (positionBroken || pos === undefined) return held?.session.userId === userId;
	return !!pos;
}

/** The restamped queue takes the held session's queue slot so it is not stamped twice. */
export function adoptResumed(stored: QueueItem[], resumed: QueueItem[]): void {
	if (held?.session.queue === stored) held.session.queue = resumed;
}

export function storeSessionData(data: StoredSession | null): void {
	if (!data) {
		held = null;
		pending = null;
		if (timer) clearTimeout(timer);
		timer = null;
		positionBroken = false;
		try {
			localStorage.removeItem(POSITION_KEY);
			localStorage.removeItem(V3_KEY);
			localStorage.removeItem(LEGACY_KEY);
		} catch {
			/* storage unavailable */
		}
		void Promise.resolve()
			.then(() =>
				queueStore('readwrite', (store) => {
					if (localStorage.getItem(POSITION_KEY) !== null) return;
					store.delete(QUEUE_KEY);
					return promisifyRequest(store.transaction);
				})
			)
			.catch(() => {});
		return;
	}
	const pos = peekPosition(data.userId);
	const known = pos !== undefined && !positionBroken;
	const changed =
		!held ||
		held.session.userId !== data.userId ||
		held.session.queue !== data.queue ||
		held.session.shuffleOrder !== data.shuffleOrder ||
		held.session.shuffleEnabled !== data.shuffleEnabled ||
		(known && pos?.value.rev !== held.rev);
	const rev: string = changed ? newRev() : (held?.rev ?? newRev());
	const pointer = JSON.stringify({
		userId: data.userId,
		rev,
		nowPlaying: data.nowPlaying,
		currentIndex: data.currentIndex,
		progress: data.progress
	});
	if (pos?.raw !== pointer) {
		try {
			localStorage.setItem(POSITION_KEY, pointer);
			positionBroken = false;
		} catch {
			positionBroken = true;
		}
	}
	held = { rev, session: data };
	if (changed) due(rev, data);
	else if (pending?.rev === rev) pending.session = data;
}

function due(rev: string, session: StoredSession): void {
	pending = { rev, session };
	if (!timer) {
		void flushStoredQueue();
		open();
		return;
	}
	if (Date.now() - windowSince < QUEUE_MAX_WAIT_MS) {
		clearTimeout(timer);
		timer = setTimeout(close, QUEUE_WRITE_DELAY_MS);
	}
}

function open(): void {
	windowSince = Date.now();
	timer = setTimeout(close, QUEUE_WRITE_DELAY_MS);
}

function close(): void {
	timer = null;
	if (pending) {
		void flushStoredQueue();
		open();
	}
}

/** Writes the waiting queue (at once, or chained after the write in flight). */
export function flushStoredQueue(): Promise<void> {
	const w = pending;
	pending = null;
	const before = writing?.done ?? Promise.resolve();
	if (!w) return before;
	const done = before
		.then(async () => {
			let committed: boolean;
			try {
				committed = await queueStore('readwrite', (store) => {
					if (!ours(w.session.userId, w.rev)) return false;
					const json = JSON.stringify({ rev: w.rev, ...w.session });
					store.put(json, QUEUE_KEY);
					return promisifyRequest(store.transaction).then(() => true);
				});
			} catch {
				queueStore = createStore(QUEUE_DB, QUEUE_STORE);
				if (!ours(w.session.userId, w.rev)) return;
				try {
					localStorage.setItem(V3_KEY, JSON.stringify({ rev: w.rev, ...w.session }));
				} catch {
					/* no room: held still answers for this page */
				}
				return;
			}
			if (!committed) return;
			try {
				const currentRev = peekPosition(w.session.userId)?.value.rev;
				const v3 = localStorage.getItem(V3_KEY);
				if (!(revOf(v3) === currentRev && currentRev !== w.rev)) {
					localStorage.removeItem(V3_KEY);
				}
				localStorage.removeItem(LEGACY_KEY);
			} catch {
				/* storage unavailable */
			}
		})
		.catch(() => {});
	writing = { ...w, done };
	void done.then(() => {
		if (writing?.done === done) writing = null;
	});
	return done;
}

/** Reads the IndexedDB record, giving up after READ_WAIT_MS and replacing a failed handle. */
async function readQueueRaw(): Promise<string | undefined> {
	let wait: ReturnType<typeof setTimeout> | undefined;
	const timeout = new Promise<undefined>((resolve) => {
		wait = setTimeout(() => {
			queueStore = createStore(QUEUE_DB, QUEUE_STORE);
			resolve(undefined);
		}, READ_WAIT_MS);
	});
	try {
		return await Promise.race([
			Promise.resolve().then(() => get<string>(QUEUE_KEY, queueStore)),
			timeout
		]);
	} catch {
		queueStore = createStore(QUEUE_DB, QUEUE_STORE);
		return undefined;
	} finally {
		if (wait) clearTimeout(wait);
	}
}

/** Reads what is on disk into this tab's held session, upgrading a 3.5 record on the way. */
export async function loadStoredSession(userId: string | undefined): Promise<StoredSession | null> {
	if (!userId) return null;
	const pos = peekPosition(userId);
	if (pos === null && !held) {
		let v3Raw: string | null = null;
		try {
			v3Raw = localStorage.getItem(V3_KEY);
		} catch {
			/* storage unavailable */
		}
		const record = pick(userId, null, v3Raw, null);
		if (record) {
			storeSessionData(stripped(record));
			return getStoredSession(userId);
		}
	}
	if (
		pos === null ||
		pos === undefined ||
		positionBroken ||
		(held && (pos.value.rev === held.rev || pos.value.rev === held.lagging))
	) {
		return getStoredSession(userId);
	}
	const key = pos.value.rev;
	if (loading?.key === key) return loading.promise;
	const since = held?.rev;
	const promise = (async (): Promise<StoredSession | null> => {
		const idbRaw = await readQueueRaw();
		if (authStore.user?.id === userId && held?.rev === since) {
			const now = peekPosition(userId);
			if (now?.value.rev === key) {
				let v3Raw: string | null = null;
				try {
					v3Raw = localStorage.getItem(V3_KEY);
				} catch {
					/* storage unavailable */
				}
				const record = pick(userId, idbRaw, v3Raw, now);
				if (record) {
					const rev = record.rev;
					held = {
						rev,
						session: stripped(record),
						lagging: rev === key ? undefined : key
					};
				}
			}
		}
		return getStoredSession(userId);
	})();
	loading = { key, promise };
	void promise.then(
		() => {
			if (loading?.promise === promise) loading = null;
		},
		() => {
			if (loading?.promise === promise) loading = null;
		}
	);
	return promise;
}

function saveBeforeLeaving(): void {
	const dueWrite = pending ?? writing;
	if (dueWrite && ours(dueWrite.session.userId, dueWrite.rev)) {
		try {
			localStorage.setItem(V3_KEY, JSON.stringify({ rev: dueWrite.rev, ...dueWrite.session }));
		} catch {
			/* no room: IndexedDB keeps the last commit */
		}
	}
	void flushStoredQueue();
}

if (typeof document !== 'undefined' && typeof window !== 'undefined') {
	document.addEventListener('visibilitychange', () => {
		if (document.visibilityState === 'hidden') saveBeforeLeaving();
	});
	window.addEventListener('pagehide', saveBeforeLeaving);
}
