/**
 * The door for a queue the player plays and does not own. While one has the
 * player, nothing of the person's own queue is stored, sent, picked up or
 * cleared, so it is where they left it once the player is let go. The player
 * asks `queue` at each place that would touch it, and knows nothing more of
 * whoever keeps the shared one.
 */
import type { Component } from 'svelte';
import type { QueueItem } from '$lib/features/player/playback/types';
import { hasStoredSession, restoreSessionData } from './playerSessionManager';
import { storeSessionData } from './storedSession';
import { settleQueueSave } from './queueSync.svelte';
import { radioSession } from './radioSession.svelte';

/** Metadata for a remote speaker output controlled through `SharedQueue`. */
export interface RemoteOutputInfo {
	readonly transport: 'sonos_lan' | 'sonos_cloud';
	readonly roomName: string;
	readonly playing: boolean;
	readonly maxBitDepth: number;
	readonly volume: number;
	readonly muted: boolean;
	readonly converted: boolean;
	readonly targetRate: number;
	readonly targetBits: number;
}

/** A queue the player plays and does not own. Whoever keeps it answers these. */
export interface SharedQueue {
	/** The drawer tab's name, and what it shows in place of the queue. */
	readonly name: string;
	readonly Panel: Component;
	/** The bar's line, in place of "Track 4 of 50". */
	readonly line: string;
	/** The number on the queue button; 0 shows none. */
	readonly count: number;
	/** How many songs are still to come, where the player has only the next of them; else null. */
	readonly upcoming: number | null;
	/** Why the song can't be chosen here, said on the locked buttons; null where it can. */
	readonly locked: string | null;
	/** Why Play does nothing now, said on it; null while it does. */
	readonly playLocked: string | null;
	/** Songs can go in right after the one playing, so the menus have Play Next. */
	readonly takesNext: boolean;
	/** Seconds of the next song to pass over, asked as it is loaded ahead. Only a conversion can start there. */
	passes(): number;
	/** The song shown here plays somewhere else. */
	readonly elsewhere: boolean;
	/** Present when this shared queue controls a remote speaker rather than a Jam. */
	readonly remoteOutput?: RemoteOutputInfo;
	/**
	 * Songs to play now, in order; none for a video. True when they went to
	 * the shared queue; false hands the player back, to play them as its own.
	 */
	play(items: QueueItem[]): boolean;
	add(items: QueueItem[], next: boolean): void;
	/** Play was pressed, or the player is about to close. True when that is taken care of. */
	resume(): boolean;
	close(): boolean;
	/** Optional remote speaker hooks (pause, skip, seek, jump, volume, mute). */
	pause?(): boolean;
	next?(): boolean;
	previous?(): boolean;
	seek?(seconds: number): boolean;
	jumpTrack?(index: number): boolean;
	setVolume?(level: number): boolean;
	toggleMute?(): boolean;
}

/** What a keeper can have the player do with the songs of its queue. */
interface Handles {
	/** The list, round the song playing, which goes on. Loads nothing. */
	list(items: QueueItem[], index: number): void;
	play(items: QueueItem[], index: number, seconds?: number): void;
	/** Shows a song, silent, with nothing loaded; `spot` moves its time on. */
	show(items: QueueItem[], index: number, seconds: number): void;
	spot(seconds: number): void;
	/** Reflects remote playback state (playing vs paused) while `show` is active. */
	setPlaying?(playing: boolean): void;
	/** Goes to another spot of the song in it, which `locked` keeps the person from. */
	jump(seconds: number): void;
	/** The paused song plays on: the same play, though it may have to load again. */
	playOn(): void;
}

/** The player in its keeper's hands. Once let go, every call does nothing. */
export interface SharedPlayer extends Handles {
	/**
	 * `kept`: the songs become the person's own and play on. `left`: the player
	 * closes, and `restoreOwnQueue(false)` brings their own queue back.
	 */
	letGo(how: 'kept' | 'left'): void;
}

interface Player extends Handles {
	/**
	 * The person's own queue leaves the player: what it has that is not stored yet, the spot
	 * of this second, is stored, and whoever still loads songs for it stops.
	 */
	leaveOwn(): void;
	/** Stores the songs as their own. They are sent on once they play: nobody asked for them here. */
	keep(): void;
	close(): void;
}

export function createSharing(player: Player) {
	let shared = $state.raw<SharedQueue | null>(null);
	// Counts the takings, so an older keeper's calls do nothing.
	let turn = 0;

	return {
		/** The shared queue that has the player, or null while it plays the person's own. */
		get queue(): SharedQueue | null {
			return shared;
		},
		get locked(): boolean {
			return !!shared?.locked;
		},

		/** Hands the player to a shared queue, whose keeper gives it a song in the same breath. */
		take(queue: SharedQueue): SharedPlayer {
			player.leaveOwn();
			settleQueueSave();
			radioSession.end();
			const own = restoreSessionData();
			shared = queue;
			const mine = ++turn;
			const held =
				<Args extends unknown[]>(act: (...args: Args) => void) =>
				(...args: Args): void => {
					if (shared && turn === mine) act(...args);
				};
			return {
				list: held(player.list),
				play: held(player.play),
				show: held(player.show),
				spot: held(player.spot),
				setPlaying: player.setPlaying ? held(player.setPlaying) : undefined,
				jump: held(player.jump),
				playOn: held(player.playOn),
				letGo: held((how) => {
					if (how === 'left') {
						// Closed while it still stores nothing, so the person's own queue stays
						// stored, or is again if another tab closed its player meanwhile.
						player.close();
						if (own && !hasStoredSession()) storeSessionData(own);
					}
					shared = null;
					if (how === 'kept') player.keep();
				})
			};
		},

		/**
		 * Songs are about to play here: true when a shared queue took them. One
		 * that does not has let the player go.
		 */
		offer(items: QueueItem[]): boolean {
			const queue = shared;
			if (!queue) return false;
			if (queue.play(items)) return true;
			if (shared === queue) shared = null;
			return false;
		},

		/**
		 * An action on the person's own queue, or on how it plays. While a shared one has the
		 * player it does nothing: that one is its keeper's to change.
		 */
		own:
			<Args extends unknown[], Result>(act: (...args: Args) => Result) =>
			(...args: Args): Result | undefined =>
				shared ? undefined : act(...args),

		/** Choosing another song or spot: nothing while that is not the person's to do here. */
		choosing:
			<Args extends unknown[]>(act: (...args: Args) => void) =>
			(...args: Args): void => {
				if (!shared?.locked) act(...args);
			},

		resume: (): boolean => shared?.resume() ?? false,
		close: (): boolean => shared?.close() ?? false,

		/** The person signs out: the player is nobody's, with no word to the keeper. */
		drop(): void {
			shared = null;
		}
	};
}
