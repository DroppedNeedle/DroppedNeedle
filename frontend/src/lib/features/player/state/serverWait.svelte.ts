/**
 * The player's wait for a server that is out of reach or busy. That says
 * nothing about the song, so the song and the queue stay: the server is asked
 * again after a few seconds, then every half minute, and at once when the
 * browser comes online or the listener presses Play. Only once it answers,
 * this or a heartbeat, does the song load, as the browser may still have part
 * of it, and would play that with the server away. After ten minutes it rests,
 * paused, until Play. A song nobody is listening to (paused, or restored and
 * not played yet) rests from the start, so no music starts by itself once the
 * server is back. Nothing here runs while the server answers.
 */
import { serverAnswers } from '$lib/features/player/playback/streamRefusal';
import { muxEventStream } from '$lib/queries/events/MuxEventStream';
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
	// The question to the server that is out, the newest one.
	let asking: symbol | null = null;
	let stopHearing: (() => void) | null = null;

	function clearTimer(): void {
		if (timer) clearTimeout(timer);
		timer = asking = null;
	}

	function enter(next: typeof state, says: string | null): void {
		clearTimer();
		stopHearing?.();
		stopHearing = next === 'waiting' ? muxEventStream.onBack(answered) : null;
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

	function later(): void {
		clearTimer();
		if (overdue()) return rest(STOPPED);
		// The player bar shows the note, except where the Listening Room's deck replaces it.
		if (tries === 0 && deckFocus.inView) toastStore.notify(WAITING, 'warning');
		const wait = WAITS_MS[Math.min(tries++, WAITS_MS.length - 1)];
		timer = setTimeout(() => void due(), Math.min(wait, until - Date.now()));
	}

	function answered(): void {
		// The song is loading already.
		if (!timer && !asking) return;
		clearTimer();
		if (overdue()) return rest(STOPPED);
		tries = 0;
		tryAgain();
	}

	async function due(): Promise<void> {
		clearTimer();
		if (overdue()) return rest(STOPPED);
		const asked = (asking = Symbol());
		const back = await serverAnswers();
		// Play, Pause, another song or another question came meanwhile.
		if (asking !== asked) return;
		asking = null;
		if (back && !overdue()) tryAgain();
		else later();
	}

	function online(): void {
		// The network may need a moment yet, so the short waits start over.
		tries = 0;
		void due();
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
			unload('loading');
			later();
		},
		/** Play was pressed: tries now, with ten new minutes. */
		now(): void {
			start();
			unload('loading');
			void due();
		},
		/** Pause was pressed: nothing is tried until Play. */
		rest: () => rest(),
		/** The song plays, or is no longer the one to play. */
		over(): void {
			if (state !== 'off') enter('off', null);
		}
	};
}
