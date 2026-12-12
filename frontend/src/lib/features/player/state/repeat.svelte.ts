// The player's Repeat: off, the whole queue again from the top, or the
// track playing again when it ends. Kept per user in this browser, so it
// stays on for the next queue.
import { authStore } from '$lib/stores/authStore.svelte';

export type RepeatMode = 'off' | 'queue' | 'one';

const MODES: readonly RepeatMode[] = ['off', 'queue', 'one'];

export const REPEAT_LABELS: Record<RepeatMode, string> = {
	off: 'Repeat: off',
	queue: 'Repeat: queue',
	one: 'Repeat: this track'
};

const storageKey = (userId: string) => `droppedneedle_player_repeat:${userId}`;

// Each user's stored mode, read once.
const storedModes: Record<string, RepeatMode> = {};

function readStored(userId: string): RepeatMode {
	if (!(userId in storedModes)) {
		let stored: string | null = null;
		try {
			stored = localStorage.getItem(storageKey(userId));
		} catch {
			/* nothing stored is off */
		}
		storedModes[userId] = MODES.find((mode) => mode === stored) ?? 'off';
	}
	return storedModes[userId];
}

class Repeat {
	// What was set this visit, by user; the rest is read from storage.
	#set = $state<Record<string, RepeatMode>>({});

	get mode(): RepeatMode {
		const userId = authStore.user?.id;
		if (!userId) return 'off';
		return this.#set[userId] ?? readStored(userId);
	}

	/** Off, then the queue, then this track, then off again. */
	cycle(): void {
		this.set(MODES[(MODES.indexOf(this.mode) + 1) % MODES.length]);
	}

	set(mode: RepeatMode): void {
		const userId = authStore.user?.id;
		if (!userId) return;
		this.#set = { ...this.#set, [userId]: mode };
		try {
			localStorage.setItem(storageKey(userId), mode);
		} catch {
			/* the mode still holds for this visit */
		}
	}
}

export const repeat = new Repeat();
