/**
 * The web player on the one saved play queue Subsonic apps share
 * (`/me/play-queue`). This tab saves its library songs a moment after the
 * queue or song changes, when it pauses, and when it goes out of view.
 * While it isn't playing, it picks up a queue another app or tab saved,
 * paused where that one left off: a new list of songs says so with Undo,
 * the same list moved on to another song follows quietly.
 */
import { serverEvents } from '$lib/queries/events/dispatcher';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { readPlayQueue, sessionOf, writePlayQueue, type PlayQueueSave } from '../queries/playQueue';
import { getStoredSession, storeSessionData, type StoredSession } from './playerUtils';

/** The most songs the server keeps. */
const MAX_SONGS = 500;
/** A run of queue edits saves once, this long after the last. */
const SAVE_DELAY_MS = 3000;
/** The name the server gives this player's saves. */
const WEB_PLAYER = 'DroppedNeedle web player';

/** The player this follows: whether it plays, and how it resumes the stored session. */
export interface QueuePlayer {
	readonly isPlaying: boolean;
	resumeSession(): void;
}

let timer: ReturnType<typeof setTimeout> | null = null;
let next: PlayQueueSave | null = null;
let sentShape = '';
let sentPosition = -1;
let saving: Promise<unknown> = Promise.resolve();
/** When the queue this tab last saved or took up was saved, unix ms. */
let own = 0;

/**
 * The save for a session: its library songs in play order, at most 500 from
 * around the current one. Null when the current song is not a library song.
 */
export function queueSaveFor(session: StoredSession): PlayQueueSave | null {
	const { queue, shuffleOrder } = session;
	const order =
		session.shuffleEnabled && shuffleOrder.length === queue.length
			? shuffleOrder
			: queue.map((_, index) => index);
	const ids: string[] = [];
	let current = -1;
	for (const index of order) {
		const item = queue[index];
		const id = item?.sourceType === 'local' ? item.trackSourceId : item?.sourceIds?.local;
		if (!id || item?.isPreview) continue;
		if (index === session.currentIndex) current = ids.length;
		ids.push(id);
	}
	if (current < 0) return null;
	const start = Math.min(current, Math.max(0, ids.length - MAX_SONGS));
	return {
		track_ids: ids.slice(start, start + MAX_SONGS),
		current_index: current - start,
		position_ms: Math.max(0, Math.round(session.progress * 1000))
	};
}

const shapeOf = (save: PlayQueueSave) => `${save.current_index}:${save.track_ids.join(',')}`;

/** Every stored session comes here: a new queue or song saves a moment later. */
export function queueChanged(session: StoredSession | null): void {
	next = session && queueSaveFor(session);
	if (!next || shapeOf(next) === sentShape) return;
	if (timer) clearTimeout(timer);
	timer = setTimeout(() => saveNow(), SAVE_DELAY_MS);
}

/** Save what is waiting now, unless the server already has it. */
export function saveNow(keepalive = false): void {
	if (timer) clearTimeout(timer);
	timer = null;
	const save = next;
	if (!save || (shapeOf(save) === sentShape && save.position_ms === sentPosition)) return;
	sentShape = shapeOf(save);
	sentPosition = save.position_ms;
	// A failed save is tried again on the next change.
	saving = Promise.resolve()
		.then(() => writePlayQueue(save, keepalive))
		.then((saved) => {
			own = Math.max(own, saved.changed_at);
		})
		.catch(() => {
			sentShape = '';
		});
}

function from(changedBy: string): string {
	if (changedBy === WEB_PLAYER) return 'another DroppedNeedle tab';
	return changedBy || 'another app';
}

/**
 * Take up the saved queue when another app or tab saved it after this one
 * and this player isn't playing. A save that only moved the position is
 * noted, not taken up.
 */
export async function followSavedQueue(player: QueuePlayer, changedAt?: number): Promise<void> {
	const userId = authStore.user?.id;
	await saving;
	if (!userId || player.isPlaying || (changedAt !== undefined && changedAt <= own)) return;
	const queue = await readPlayQueue().catch(() => null);
	if (!queue || queue.changed_at <= own || player.isPlaying || authStore.user?.id !== userId) {
		return;
	}
	own = queue.changed_at;
	const session = sessionOf(queue, userId);
	const save = session && queueSaveFor(session);
	const before = getStoredSession(userId);
	const mine = before && queueSaveFor(before);
	if (!session || !save || (mine && shapeOf(mine) === shapeOf(save))) return;
	next = save;
	sentShape = shapeOf(save);
	sentPosition = save.position_ms;
	storeSessionData(session);
	player.resumeSession();
	if (mine && mine.track_ids.join(',') === save.track_ids.join(',')) return;
	toastStore.show({
		message: `Picked up your queue from ${from(queue.changed_by)}.`,
		type: 'info',
		action: before
			? {
					label: 'Undo',
					run: () => {
						storeSessionData(before);
						player.resumeSession();
					}
				}
			: undefined
	});
}

/**
 * Keep this tab on the saved queue while someone is signed in: it saves when
 * the player pauses or the tab is hidden, and looks again when another save
 * is heard or the tab comes back. Returns the stop.
 */
export function startQueueSync(player: QueuePlayer): () => void {
	const onVisibility = () => {
		if (document.visibilityState === 'hidden') saveNow(true);
		else void followSavedQueue(player);
	};
	document.addEventListener('visibilitychange', onVisibility);
	// A hidden tab looks when it comes back instead.
	const unheard = serverEvents.on('play_queue_changed', (data) => {
		if (document.visibilityState === 'visible') void followSavedQueue(player, data.changed_at);
	});
	const stopPauses = $effect.root(() => {
		$effect(() => {
			if (!player.isPlaying) saveNow();
		});
	});
	return () => {
		document.removeEventListener('visibilitychange', onVisibility);
		unheard();
		stopPauses();
		if (timer) clearTimeout(timer);
		timer = next = null;
		sentShape = '';
		sentPosition = -1;
		own = 0;
	};
}
