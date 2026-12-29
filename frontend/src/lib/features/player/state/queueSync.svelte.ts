/**
 * The web player on the one saved play queue Subsonic apps share
 * (`/me/play-queue`). This tab saves its library songs a moment after the
 * queue or song changes, when it pauses, and when it goes out of view; a
 * closed player never saves, nor does one a shared queue has, which picks
 * nothing up either. While it is paused or stopped, it picks up a
 * queue another app or tab saved: at page open always, and live (a save
 * heard, the tab coming back) only while this tab's player is showing, so
 * a closed player stays closed. A new list of songs replaces the session,
 * paused, and says so with Undo; the same list moved on (another song, a
 * later spot) only moves this session there, quietly. A save this browser
 * already saved, took or undid is never offered again, even after a reload.
 */
import { serverEvents } from '$lib/queries/events/dispatcher';
import { muxEventStream } from '$lib/queries/events/MuxEventStream';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { registerUserSessionReset } from '$lib/utils/userSessionCleanup';
import {
	readPlayQueue,
	writePlayQueue,
	type PlayQueue,
	type PlayQueueSave
} from '../playback/playbackGateway';
import { buildDiscoveryQueueFromLocal } from '../playback/queueHelpers';
import type { NowPlaying, PlaybackState, QueueItem } from '../playback/types';
import { buildNowPlayingMetadata } from './playerSourceResolver';
import {
	getStoredSession,
	loadStoredSession,
	storeSessionData,
	type StoredSession
} from './storedSession';
import type { SharedQueue } from './sharedQueue.svelte';

/** The most songs the server keeps. */
const MAX_SONGS = 500;
/** A run of queue edits saves once, this long after the last. */
const SAVE_DELAY_MS = 3000;
/** A look that takes longer gives up, so a page open still resumes. */
const READ_TIMEOUT_MS = 5000;
/** The name the server gives this player's saves. */
const WEB_PLAYER = 'DroppedNeedle web player';
/** The newest save this browser saved, took or undid: `{ userId, changedAt }`. */
const SEEN_KEY = 'droppedneedle_play_queue_seen';

/** The player this follows: what it is doing and holding, and how it moves. */
export interface QueuePlayer {
	readonly playbackState: PlaybackState;
	readonly isPlayerVisible: boolean;
	readonly nowPlaying: NowPlaying | null;
	readonly queue: QueueItem[];
	readonly currentIndex: number;
	readonly progress: number;
	readonly shuffleEnabled: boolean;
	readonly shuffleOrder: number[];
	readonly shared: SharedQueue | null;
	resumeSession(sameSongs?: boolean): void;
	seekTo(seconds: number): void;
}

/** This tab's own session, as the player holds it (the stored one is every tab's). */
function heldBy(player: QueuePlayer, userId: string): StoredSession | null {
	const { nowPlaying, queue, currentIndex, progress, shuffleEnabled, shuffleOrder } = player;
	if (!nowPlaying) return null;
	return { userId, nowPlaying, queue, currentIndex, progress, shuffleEnabled, shuffleOrder };
}

function sameSession(a: StoredSession | null, b: StoredSession | null): boolean {
	if (a === b) return true;
	if (!a || !b) return false;
	return (
		a.userId === b.userId &&
		a.queue === b.queue &&
		a.shuffleOrder === b.shuffleOrder &&
		a.shuffleEnabled === b.shuffleEnabled &&
		a.currentIndex === b.currentIndex &&
		a.progress === b.progress &&
		JSON.stringify(a.nowPlaying) === JSON.stringify(b.nowPlaying)
	);
}

let timer: ReturnType<typeof setTimeout> | null = null;
let next: PlayQueueSave | null = null;
/** The last placement and the session fields it came from. */
let placement: {
	of: [QueueItem[], number[], boolean, number];
	save: PlayQueueSave | null;
	shape: string;
} | null = null;
let sentShape = '';
let sentPosition = -1;
let saving: Promise<unknown> = Promise.resolve();
/** When the queue this tab last saved or took up was saved, unix ms. */
let own = 0;
/** Aborts the reads in flight when sync stops. */
let reads = new AbortController();
/** The last look got no answer: a save may wait there that nothing tells of again. */
let missed = false;

registerUserSessionReset(() => localStorage.removeItem(SEEN_KEY));

function seenBy(userId: string): number {
	try {
		const seen = JSON.parse(localStorage.getItem(SEEN_KEY) ?? 'null');
		return seen?.userId === userId && typeof seen.changedAt === 'number' ? seen.changedAt : 0;
	} catch {
		return 0;
	}
}

/** Notes a save this tab saved or took up, here and for the next page open. */
function see(userId: string, changedAt: number): void {
	own = Math.max(own, changedAt);
	if (changedAt <= seenBy(userId)) return;
	try {
		localStorage.setItem(SEEN_KEY, JSON.stringify({ userId, changedAt }));
	} catch {
		/* the next page open may offer it again */
	}
}

/** Paused, stopped or failed with the person's own queue: nothing they are waiting on. */
const free = ({ shared, playbackState: state }: QueuePlayer) =>
	!shared && (state === 'paused' || state === 'idle' || state === 'error');

/**
 * The save for a session: its library songs in play order, at most 500 from
 * around the current one, with each one's index in the session's queue.
 * Null when the current song is not a library song.
 */
function placed(session: StoredSession): { save: PlayQueueSave; at: number[] } | null {
	const { queue, shuffleOrder } = session;
	const order =
		session.shuffleEnabled && shuffleOrder.length === queue.length
			? shuffleOrder
			: queue.map((_, index) => index);
	const ids: string[] = [];
	const at: number[] = [];
	for (const index of order) {
		const item = queue[index];
		const id = item?.sourceType === 'local' ? item.trackSourceId : item?.sourceIds?.local;
		if (!id || item?.isPreview || item?.sourceType === 'preview') continue;
		ids.push(id);
		at.push(index);
	}
	let current = at.indexOf(session.currentIndex);
	let positionMs = Math.max(0, Math.round(session.progress * 1000));
	if (current < 0) {
		const curItem = queue[session.currentIndex];
		const isScoutPreview = Boolean(curItem?.isPreview || curItem?.sourceType === 'preview');
		if (!isScoutPreview || ids.length === 0) return null;
		const curPos = order.indexOf(session.currentIndex);
		let fallback = -1;
		for (let i = at.length - 1; i >= 0; i--) {
			if (order.indexOf(at[i]) < curPos) {
				fallback = i;
				break;
			}
		}
		current = fallback >= 0 ? fallback : 0;
		positionMs = 0;
	}
	const start = Math.min(current, Math.max(0, ids.length - MAX_SONGS));
	return {
		save: {
			track_ids: ids.slice(start, start + MAX_SONGS),
			current_index: current - start,
			position_ms: positionMs
		},
		at: at.slice(start, start + MAX_SONGS)
	};
}

const shapeOf = (save: PlayQueueSave) => `${save.current_index}:${save.track_ids.join(',')}`;

/** The saved queue as a session the player resumes, paused; null when it is empty. */
function sessionOf(queue: PlayQueue, userId: string): StoredSession | null {
	const items = buildDiscoveryQueueFromLocal(queue.tracks);
	const currentIndex = queue.current_index ?? 0;
	const current = items[currentIndex];
	if (!current) return null;
	return {
		userId,
		nowPlaying: buildNowPlayingMetadata(current),
		queue: items,
		currentIndex,
		progress: queue.position_ms / 1000,
		shuffleEnabled: false,
		shuffleOrder: []
	};
}

/**
 * Every stored session comes here: a new queue or song saves a moment later.
 * A closed player (null) drops what was waiting, so it never saves.
 */
export function queueChanged(session: StoredSession | null): void {
	let save: PlayQueueSave | null = null;
	let shape = '';
	if (session) {
		const { queue, shuffleOrder, shuffleEnabled, currentIndex } = session;
		let hit = false;
		if (placement) {
			const { of } = placement;
			hit =
				of[0] === queue &&
				of[1] === shuffleOrder &&
				of[2] === shuffleEnabled &&
				of[3] === currentIndex;
		}
		if (hit && placement) {
			save = placement.save;
			shape = placement.shape;
		} else {
			save = placed(session)?.save ?? null;
			shape = save ? shapeOf(save) : '';
			placement = { of: [queue, shuffleOrder, shuffleEnabled, currentIndex], save, shape };
		}
		if (save) {
			const curItem = queue[currentIndex];
			const isScoutPreview = Boolean(curItem?.isPreview || curItem?.sourceType === 'preview');
			save.position_ms = isScoutPreview ? 0 : Math.max(0, Math.round(session.progress * 1000));
		}
	} else {
		placement = null;
	}
	next = save;
	if (next && shape === sentShape) return;
	if (timer) clearTimeout(timer);
	timer = next ? setTimeout(() => saveNow(), SAVE_DELAY_MS) : null;
}

/** Save what is waiting now, unless the server already has it. */
function saveNow(keepalive = false): void {
	if (timer) clearTimeout(timer);
	timer = null;
	const save = next;
	if (!save || (shapeOf(save) === sentShape && save.position_ms === sentPosition)) return;
	sentShape = shapeOf(save);
	sentPosition = save.position_ms;
	const userId = authStore.user?.id;
	// A failed save is tried again on the next change.
	saving = Promise.resolve()
		.then(() => writePlayQueue(save, keepalive))
		.then((saved) => {
			if (userId) see(userId, saved.changed_at);
		})
		.catch(() => {
			sentShape = '';
		});
}

/** Sends the save that waits, if any, and forgets it: nothing of this queue goes out later. */
export function settleQueueSave(): void {
	saveNow();
	next = null;
}

/**
 * Take up the saved queue when another app or tab saved it after this one
 * and this player is idle. A `live` look (a save heard, the tab coming back)
 * only moves this tab's player while it is showing. True when it moved or
 * resumed the player.
 */
export async function followSavedQueue(
	player: QueuePlayer,
	live?: { changedAt?: number }
): Promise<boolean> {
	const userId = authStore.user?.id;
	await saving;
	if (!userId || !free(player)) return false;
	if (live && !player.isPlayerVisible) return false;
	// A page open skips a save this browser already saved, took or undid.
	if (!live) own = Math.max(own, seenBy(userId));
	if (live?.changedAt !== undefined && live.changedAt <= own) return false;
	// A live look compares this tab's own player; a page open has only what
	// is stored, which is what it would resume.
	const current = () => (live ? heldBy(player, userId) : getStoredSession(userId));
	const before = current();
	const { signal } = reads;
	missed = false;
	const queue = await readPlayQueue(signal, READ_TIMEOUT_MS).catch(() => {
		missed = !signal.aborted;
		return null;
	});
	if (
		!queue ||
		queue.changed_at <= own ||
		!free(player) ||
		authStore.user?.id !== userId ||
		// The person started something else while this looked.
		!sameSession(current(), before)
	) {
		return false;
	}
	see(userId, queue.changed_at);
	const session = sessionOf(queue, userId);
	const theirs = session && placed(session);
	if (!session || !theirs) return false;
	const save = theirs.save;
	const mine = before && placed(before);
	sentShape = shapeOf(save);
	sentPosition = save.position_ms;
	if (mine && before && mine.save.track_ids.join(',') === save.track_ids.join(',')) {
		if (shapeOf(mine.save) === sentShape && mine.save.position_ms === sentPosition) return false;
		// The same list moved on: keep this session (YouTube songs, songs past
		// the 500, shuffle) and move only its current song and spot.
		const currentIndex = mine.at[save.current_index];
		const progress = save.position_ms / 1000;
		const moved = {
			...before,
			currentIndex,
			progress,
			nowPlaying:
				currentIndex === before.currentIndex
					? before.nowPlaying
					: buildNowPlayingMetadata(before.queue[currentIndex])
		};
		next = placed(moved)?.save ?? null;
		// Taken as sent, so a 500-song window that moved with it saves nothing.
		if (next) {
			sentShape = shapeOf(next);
			sentPosition = next.position_ms;
		}
		storeSessionData(moved);
		const showing = player.isPlayerVisible && player.playbackState === 'paused';
		if (currentIndex === before.currentIndex && showing) player.seekTo(progress);
		else player.resumeSession(true);
		return true;
	}
	next = save;
	storeSessionData(session);
	player.resumeSession();
	const by = queue.changed_by === WEB_PLAYER ? 'the web player' : queue.changed_by || 'another app';
	// A video played on its own can't be resumed, so there is nothing to undo to.
	const undoable = before?.queue[before.currentIndex] ? before : null;
	toastStore.show({
		message: `Picked up your queue from ${by}.`,
		type: 'info',
		// Undo resumes this tab's own session and saves nothing over theirs.
		action: undoable
			? {
					label: 'Undo',
					run: () => {
						storeSessionData(undoable);
						player.resumeSession();
					}
				}
			: undefined
	});
	return true;
}

/**
 * Keep this tab on the saved queue while someone is signed in: it saves when
 * the player pauses or the tab is hidden, and looks again when another save
 * is heard or the tab comes back, or as the event stream opens after a look
 * that got no answer. Returns the stop.
 */
export function startQueueSync(player: QueuePlayer): () => void {
	void loadStoredSession(authStore.user?.id);
	const onVisibility = () => {
		if (document.visibilityState === 'hidden') saveNow(true);
		else void followSavedQueue(player, {});
	};
	document.addEventListener('visibilitychange', onVisibility);
	// A hidden tab looks when it comes back instead.
	const unheard = serverEvents.on('play_queue_changed', (data) => {
		if (document.visibilityState === 'visible') {
			void followSavedQueue(player, { changedAt: data.changed_at });
		}
	});
	const unopened = muxEventStream.onConnect(() => {
		if (missed) void followSavedQueue(player, {});
	});
	// Only the person pausing playback saves at once. Loading and buffering pass
	// on every skip and stall, and a song loading into a pause (a resume, a skip
	// while paused) waits for the debounce like any other change.
	let last = player.playbackState;
	const stopPauses = $effect.root(() => {
		$effect(() => {
			const state = player.playbackState;
			if (state === 'paused' && (last === 'playing' || last === 'buffering')) saveNow();
			last = state;
		});
	});
	return () => {
		document.removeEventListener('visibilitychange', onVisibility);
		unheard();
		unopened();
		stopPauses();
		reads.abort();
		reads = new AbortController();
		if (timer) clearTimeout(timer);
		timer = next = null;
		sentShape = '';
		sentPosition = -1;
		own = 0;
	};
}
