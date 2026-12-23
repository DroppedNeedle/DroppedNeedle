/**
 * Listen along: a member's own player plays the Jam, in time with the host's
 * page. It has the Jam's list up to one song after the line's, goes from song
 * to song by itself with the host's crossfade, and is put right where it is
 * out of step (`follow`). So with no word from the host it plays that one song
 * more, and waits.
 *
 * It looks as each word comes, and while its own sound runs: a moment after
 * the sound starts, then every few seconds of it. There is no timer, so a
 * locked phone that still plays looks too.
 *
 * A song with pauses in it, the host's or their own, is one play: it stays in
 * the player and goes on. So it counts once in the person's history.
 *
 * The person's own queue waits where they left it, and comes back, paused,
 * once they stop.
 */
import { QueryObserver } from '@tanstack/svelte-query';
import { untrack, type Component } from 'svelte';
import { resumeAudioEngine } from '$lib/features/player/playback/audioElement';
import { edgesOf } from '$lib/features/player/playback/fadeWindow';
import { isStationItem } from '$lib/features/player/playback/launchRadio';
import type { PlaybackState } from '$lib/features/player/playback/types';
import { PlayerLoudnessQueryKeyFactory } from '$lib/features/player/queries/loudness';
import { crossfade } from '$lib/features/player/state/crossfade.svelte';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { restoreOwnQueue } from '$lib/features/player/state/restoreSession';
import type { SharedPlayer, SharedQueue } from '$lib/features/player/state/sharedQueue.svelte';
import { muxEventStream } from '$lib/queries/events/MuxEventStream';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { serverNow } from '$lib/utils/serverClock';
import { registerUserSessionReset } from '$lib/utils/userSessionCleanup';
import { askJam, askPast, currentJam, hosts, jamQueryOptions } from '../queries/jam.svelte';
import { addToJam, takesSong } from './addToJam';
import { createAim } from './aim';
import { afterLine, listOf, type Jam, type JamSong } from './copy';
import { follow, type Here, type Tries } from './follow';
import { hostOf, itemOf } from './jamItems';
import { placeOf, type Place } from './line';
import { SETTLED_S } from './phone';
import { borrowFade, spotNow } from './spot';

/** Seconds of sound between two looks. */
const EVERY_S = 5;

const DOES: Record<PlaybackState, Here['state']> = {
	idle: 'ended',
	ended: 'ended',
	paused: 'paused',
	loading: 'stalled',
	buffering: 'stalled',
	error: 'failed',
	playing: 'playing'
};
const UNTRIED: Tries = { moves: 0, jumpedAt: -Infinity, waits: 0, asked: false };
/** A player that joins in: nothing of the Jam is in it. */
const NOWHERE: Here = {
	song: null,
	at: 0,
	left: 0,
	state: 'ended',
	converted: false,
	loaded: false
};

const isSame = ({ asked: _a, ...a }: Jam['playing'], { asked: _b, ...b }: Jam['playing']) =>
	JSON.stringify(a) === JSON.stringify(b);

/**
 * Seconds until a player goes on by itself. A smart fade ends with a song's
 * sound, which may be well before the song does.
 */
function untilNext(
	song: JamSong,
	at: number,
	length = song.track.duration_seconds ?? Infinity
): number {
	const { seconds, smart } = crossfade.inForce;
	if (seconds === 0 || !smart) return length - at;
	const key = PlayerLoudnessQueryKeyFactory.track(song.track.id);
	return Math.min(length, edgesOf(queryClient.getQueryData(key))?.soundEnd ?? length) - at;
}

function createJamListen() {
	// The Jam that is listened to; null while it is off.
	let jam = $state.raw<Jam | null>(null);
	// The line keeps the player silent. Any other pause is the person's, a phone call's or a headset's.
	let silenced = $state(false);
	// The song sounded since it was started here. One that never did waits for a press.
	let sounded = $state(false);
	let Panel: Component | null = null;
	let player: SharedPlayer | null = null;
	let detach: (() => void) | null = null;
	// The songs in the player, by number.
	let ids: number[] = [];

	let tries = UNTRIED;
	let aim = createAim();
	// The play that sounded last, so a pause has something to keep.
	let heardPlay: number | null = null;
	// The play that sounds, the spot in it where its sound has run for a moment, and the one to
	// look at next.
	let running: number | null = null;
	let settledAt = 0;
	let lookAt = 0;

	const pausedHere = () => playerStore.playbackState === 'paused' && !silenced;
	/** The line's time is up, and the player has played all it has. */
	const waits = () => silenced || playerStore.playbackState === 'ended';

	const queue: SharedQueue = {
		name: 'Jam',
		get Panel() {
			return Panel!;
		},
		get line() {
			return `With ${jam ? hostOf(jam) : ''}`;
		},
		count: 0,
		get upcoming() {
			return jam && afterLine(jam).length;
		},
		get locked() {
			if (!jam) return null;
			return jam.members_steer ? "Skip in the Jam's panel" : `${hostOf(jam, true)} picks the song`;
		},
		get playLocked() {
			if (!jam || pausedHere()) return null;
			if (!jam.playing.is_playing) return `${hostOf(jam, true)} paused`;
			return waits() ? `Waiting for ${hostOf(jam)}` : null;
		},
		takesNext: false,
		passes: () => aim.passes(),
		elsewhere: false,
		play(items) {
			// A video, a station, a Daily Mix, or something the library has none of is
			// theirs to play: the player takes it back. Anything else goes into the Jam,
			// so it plays there while listen-along stays on.
			if (
				items.some((item) => isStationItem(item) || item.playedFrom?.kind === 'mix') ||
				!items.some(takesSong)
			) {
				reset();
				return false;
			}
			void addToJam(items);
			return true;
		},
		add: (items) => void addToJam(items),
		resume() {
			if (queue.playLocked) return true;
			const { playbackState } = playerStore;
			if (playbackState !== 'paused' && playbackState !== 'error') return false;
			tries = UNTRIED;
			step(true);
			return true;
		},
		close() {
			stop();
			return true;
		}
	};

	/** What the player does, with the line at `place`. */
	function doing(place: Place): Here {
		const { currentIndex, currentSource, playbackState, converting } = playerStore;
		const song = jam?.songs.find(({ id }) => id === ids[currentIndex]);
		const at = spotNow();
		// The element says a moment later that it paused, and the next word may be here by then.
		const state = silenced ? 'paused' : DOES[playbackState];
		// A word often comes just as its song starts here. A look at that would see it late,
		// and one is due in a moment.
		const settles = state === 'playing' && (running === null || at < settledAt);
		return {
			song: ids[currentIndex] ?? null,
			at,
			left: song ? untilNext(song, at, playerStore.duration || undefined) : 0,
			state: settles ? 'stalled' : state,
			converted: converting,
			loaded:
				state !== 'ended' &&
				ids[currentIndex] === place.song &&
				!!currentSource?.isLoaded?.(place.at)
		};
	}

	/** The sound runs from here: looked at once it has for a moment. */
	const settle = (at: number) => void (lookAt = settledAt = at + SETTLED_S);

	/** Silent at the line's spot. The song stays in the player, and its play goes on later. */
	function rest(at: number): void {
		silenced = true;
		playerStore.pause();
		// A conversion would hold one of the server's few for as long as nobody hears it.
		playerStore.currentSource?.dropPipe?.();
		player?.spot(at);
	}

	/** The song in the player goes on from here. */
	function goOn(at: number): void {
		silenced = sounded = false;
		running = null;
		player?.jump(at);
		player?.playOn();
	}

	/** Looks at where the Jam is and where the player is, and puts it right. */
	function step(joins = false): void {
		if (!jam || !player) return;
		const { playing } = jam;
		const all = listOf(jam);
		const line = all.findIndex(({ id }) => id === playing.song_id);
		const [next] = afterLine(jam);
		// While he has paused it ends with his song, or the next one would wait here loaded.
		const last = playing.is_playing && next ? all.indexOf(next) : line;
		const songs = last < 0 ? all : all.slice(0, last + 1);
		const list = songs.map(({ id }) => id);
		const put = (how: 'play' | 'show', song: number | undefined, at: number) => {
			const index = Math.max(0, list.indexOf(song ?? -1));
			if (songs.length === 0) return;
			ids = list;
			silenced = how === 'show';
			sounded = false;
			running = null;
			player?.[how](songs.map(itemOf), index, at);
		};

		// A song that lost its file has no details. It is silent, as one that fails here, unless
		// it plays already.
		if (line < 0) {
			const plays = ids[playerStore.currentIndex] === playing.song_id;
			if (!silenced && !plays) put('show', next?.id, 0);
			return;
		}
		const now = serverNow();
		const at = placeOf(playing, all[line].track.duration_seconds, now);
		const place = { ...at, left: untilNext(all[line], at.at) };
		const seen = doing(place);
		// Play on the line's song goes on with it. Anything else joins in afresh.
		const here = joins && !(seen.song === place.song && seen.state === 'paused') ? NOWHERE : seen;
		if (here.song === place.song && here.state === 'playing' && !place.over) {
			aim.seen(place.at - here.at);
		}
		const move = follow(place, here, {
			before: all[line - 1]?.id ?? null,
			after: next?.id ?? null,
			fade: crossfade.inForce.seconds,
			tries,
			cost: aim.cost(here.converted),
			now
		});
		if (!move) {
			// The line itself is silent, or a press found it so.
			if (silenced || joins) rest(place.at);
		} else if (move.do === 'ask') {
			tries = { ...tries, asked: true };
			askPast(playing);
		} else if (move.do === 'wait') {
			tries = { ...tries, waits: tries.waits + 1 };
			lookAt = here.at + SETTLED_S;
		} else if (move.do === 'hold') {
			const keeps = here.song === move.song && playerStore.playId === heardPlay;
			if (!keeps || here.state === 'failed' || here.state === 'ended') {
				return put('show', move.song, move.at);
			}
			rest(move.at);
		} else {
			tries = { ...tries, moves: tries.moves + 1 };
			aim.moved(move.by, move.at - place.at);
			if (move.do === 'jump') {
				tries = { ...tries, jumpedAt: now };
				player.jump(move.at);
				settle(move.at);
			} else if (here.song === move.song && here.state === 'paused') {
				// What playing on takes after a pause says nothing of a jump.
				if (here.loaded) aim.forget();
				goOn(move.at);
			} else {
				return put('play', move.song, move.at);
			}
		}
		// The song in the player goes on, with what comes after it as the Jam has it now.
		const index = list.indexOf(ids[playerStore.currentIndex] ?? -1);
		if (index < 0 || list.join() === ids.join()) return;
		ids = list;
		player.list(songs.map(itemOf), index);
	}

	/** Takes what the Jam is now. */
	function hear(next: Jam | null): void {
		if (!jam || next === jam) return;
		// It is over for them, or they are in another one by now.
		if (!next || next.id !== jam.id || hosts(next)) return stop();
		const word = !isSame(next.playing, jam.playing);
		jam = next;
		if (word) {
			tries = UNTRIED;
			aim.forget();
			borrowFade(next.playing.fade);
		}
		if (!pausedHere()) step();
	}

	/** Runs on what the audio element says, so as long as there is sound. */
	function heard(): void {
		const { isPlaying, playId, progress, serverNote } = playerStore;
		// A wait for the server is not what a start costs.
		if (serverNote) aim.forget();
		if (isPlaying) heardPlay = playId;
		if (!isPlaying) {
			running = null;
		} else if (running !== playId) {
			running = playId;
			sounded = true;
			settle(progress);
		} else if (progress >= lookAt) {
			lookAt = progress + EVERY_S;
			step();
		}
	}

	/** From the press on the switch. `panel` is what the player shows in its Queue tab. */
	function start(panel: Component): void {
		const now = currentJam();
		if (jam || !now || hosts(now) || listOf(now).length === 0) return;
		// Inside the press, or the browser would keep it silent.
		void resumeAudioEngine();
		Panel = panel;
		jam = now;
		const release = muxEventStream.hold();
		player = playerStore.share(queue);
		borrowFade(now.playing.fade);
		const stopSound = $effect.root(() => {
			$effect(() => {
				const { isPlaying, playId, progress, serverNote } = playerStore;
				void [isPlaying, playId, progress, serverNote];
				untrack(heard);
			});
		});
		const copy = new QueryObserver(queryClient, jamQueryOptions(authStore.user?.id));
		const stopCopy = copy.subscribe(({ data }) => data && hear(data.jam));
		detach = () => {
			stopCopy();
			stopSound();
			release();
			crossfade.borrow(null);
		};
		step(true);
		// The line as it is now, and one more reading of the server's clock.
		void askJam();
	}

	/** Forgets the Jam, with the player wherever it is. */
	function reset(): void {
		detach?.();
		detach = player = jam = running = heardPlay = null;
		silenced = sounded = false;
		tries = UNTRIED;
		ids = [];
	}

	/** The player is closed, and their own queue is back, paused. */
	function stop(): void {
		player?.letGo('left');
		reset();
		void restoreOwnQueue(false);
	}

	// The person signs out. Their player lets the Jam go by itself.
	registerUserSessionReset(() => {
		reset();
		aim = createAim();
	});

	return {
		get on(): boolean {
			return jam !== null;
		},
		/** What it does, in words; null while it is off. */
		get line(): string | null {
			if (!jam) return null;
			const { playbackState, serverNote } = playerStore;
			if (pausedHere() && sounded) return 'Paused here. Play joins back in.';
			if (!jam.playing.is_playing) return `${hostOf(jam, true)} paused.`;
			const { song_id } = jam.playing;
			const hasFile = jam.songs.some(({ id }) => id === song_id);
			if (playbackState === 'error' || (silenced && !hasFile)) {
				return "Can't play this one here. The next one tries again.";
			}
			if (serverNote) return `${serverNote}.`;
			if (waits()) return `Waiting for ${hostOf(jam)}.`;
			if (pausedHere()) return 'Press Play to hear it.';
			return 'Your own queue comes back when you turn this off.';
		},
		start,
		stop: () => {
			if (jam) stop();
		}
	};
}

export const jamListen = createJamListen();
