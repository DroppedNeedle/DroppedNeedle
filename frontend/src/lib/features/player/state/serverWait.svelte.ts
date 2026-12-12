/**
 * The player's wait for a server that is out of reach or busy. That says
 * nothing about the song, so the song and the queue stay: it is tried again
 * after a few seconds, then every half minute, and at once when the browser
 * comes online or the listener presses Play. After ten minutes it rests,
 * paused, until Play. A song nobody is listening to (paused, or restored and
 * not played yet) rests from the start, so no music starts by itself once the
 * server is back. Nothing here runs while the server answers.
 */
import { toastStore } from '$lib/stores/toast';
import { deckFocus } from './deckFocus.svelte';

// The waits between tries; the last one repeats.
const WAITS_MS = [2_000, 4_000, 8_000, 15_000, 30_000];
const LIMIT_MS = 10 * 60_000;

const WAITING = 'Waiting for the server';
const STOPPED = 'Stopped waiting for the server';

/** How the wait moves the player, which keeps the song and its spot. */
interface Hooks {
	/** Lets go of the song's source and of every load of it, and shows `state`. */
	unload(state: 'loading' | 'paused'): void;
	/** Loads the song again. */
	tryAgain(): void;
}

export function createServerWait({ unload, tryAgain }: Hooks) {
	let state: 'off' | 'waiting' | 'resting' = 'off';
	let note = $state<string | null>(null);
	let tries = 0;
	let until = 0;
	let timer: ReturnType<typeof setTimeout> | null = null;

	function clearTimer(): void {
		if (timer) clearTimeout(timer);
		timer = null;
	}

	function enter(next: typeof state, says: string | null): void {
		clearTimer();
		if (typeof window !== 'undefined') {
			if (next === 'waiting') window.addEventListener('online', online);
			else window.removeEventListener('online', online);
		}
		state = next;
		note = says;
	}

	function start(): void {
		enter('waiting', WAITING);
		tries = 0;
		until = Date.now() + LIMIT_MS;
	}

	function rest(says: string | null = null): void {
		enter('resting', says);
		unload('paused');
	}

	// By the clock, not the timers: a laptop that slept through the ten
	// minutes must not start to play when it wakes.
	const overdue = () => state === 'waiting' && Date.now() >= until;

	function due(): void {
		clearTimer();
		if (overdue()) rest(STOPPED);
		else tryAgain();
	}

	function online(): void {
		// The network may need a moment yet, so the short waits start over.
		tries = 0;
		due();
	}

	return {
		/** What the player says while it waits, or once it stopped; else null. */
		get note(): string | null {
			return note;
		},
		/** The song is not loaded, and Play is a `now`. */
		get held(): boolean {
			return state !== 'off';
		},
		/** The song is tried again by itself, and plays once the server answers. */
		get waiting(): boolean {
			return state === 'waiting';
		},
		/** The ten minutes ran out while a try was under way. */
		get overdue(): boolean {
			return overdue();
		},
		/** A load failed on the server: the song rests if it was `paused`, else is tried again later. */
		failed(paused: boolean): void {
			if (paused) return rest();
			if (state !== 'waiting') start();
			if (overdue()) return rest(STOPPED);
			unload('loading');
			// The player bar shows the note, except where the Listening Room's deck replaces it.
			if (tries === 0 && deckFocus.inView) toastStore.notify(WAITING, 'warning');
			const wait = WAITS_MS[Math.min(tries++, WAITS_MS.length - 1)];
			timer = setTimeout(due, Math.min(wait, until - Date.now()));
		},
		/** Play was pressed: tries now, with ten new minutes. */
		now(): void {
			start();
			tryAgain();
		},
		/** Pause was pressed: nothing is tried until Play. */
		rest: () => rest(),
		/** The song plays, or is no longer the one to play. */
		over(): void {
			if (state !== 'off') enter('off', null);
		}
	};
}
