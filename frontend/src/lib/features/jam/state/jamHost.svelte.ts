/**
 * The pages of a Jam's host. One of them plays it, and is the only one that
 * says what plays; the server names it. The others show it, silent, until
 * Play there brings it over. All of them hold the Jam's list in the player
 * in place of the person's own queue, which waits where they left it.
 *
 * The page that plays leads: its player goes from song to song by itself and
 * each word follows (`wordDue`). What the Jam becomes only changes its list.
 */
import { untrack, type Component } from 'svelte';
import { resumeAudioEngine } from '$lib/features/player/playback/audioElement';
import type { PlaybackState, QueueItem } from '$lib/features/player/playback/types';
import { playerStore } from '$lib/features/player/state/player.svelte';
import type { SharedPlayer, SharedQueue } from '$lib/features/player/state/sharedQueue.svelte';
import { libraryTrackId } from '$lib/features/player/state/skipByRating.svelte';
import { muxEventStream } from '$lib/queries/events/MuxEventStream';
import { toastStore } from '$lib/stores/toast';
import { serverNow, serverTimeAt } from '$lib/utils/serverClock';
import { registerLastWord } from '$lib/utils/userSessionCleanup';
import { createUuid } from '$lib/utils/uuid';
import {
	askJam,
	askPast,
	currentJam,
	hosts,
	sayJamFailed,
	sayJamWord,
	startJam
} from '../queries/jam.svelte';
import { addToJam } from './addToJam';
import { afterLine, listOf, type Jam, type JamSong } from './copy';
import { itemOf, standIn } from './jamItems';
import { fromApp, placeOf, QUIET_MS } from './line';
import { fadeNow, spotNow } from './spot';
import { startSongs } from './startSongs';
import { STALL_MS, wordDue, type Sounding, type Word } from './word';

/** This page, to the server. Made up anew by every page and never stored. */
const PAGE = createUuid();
/** How long a word that failed waits before it is tried again, ms. */
const RETRY_MS = [1000, 2000, 4000, 5000] as const;
/** How long the host's page still obeys a wish, ms. */
const OBEY_MS = 8000;
/** A song paused this close to its end has run out, seconds. */
const END_S = 0.5;
/** A word is said again once the time it gave turns out this wrong, ms: this device's clock was set. */
const MISTIMED_MS = 1000;

const SOUNDS: Record<PlaybackState, Sounding['state']> = {
	idle: 'paused',
	paused: 'paused',
	loading: 'stalled',
	buffering: 'stalled',
	error: 'stalled',
	playing: 'playing',
	ended: 'ended'
};

const isMine = (jam: Jam | null) => jam?.playing.player === PAGE;
const inMs = (seconds: number) => Math.round(seconds * 1000);

/** What a word says: where the player was, when by the server's clock, and its crossfade. */
const spell = ({ at, playing, when, fade }: Omit<Word, 'song'>, answered?: number | null) => ({
	player: PAGE,
	position_ms: inMs(at),
	is_playing: playing,
	at_ms: serverTimeAt(when),
	fade,
	answered_at_ms: answered ?? undefined
});

const lineNow = (jam: Jam) => {
	const song = jam.songs.find(({ id }) => id === jam.playing.song_id);
	return placeOf(jam.playing, song?.track.duration_seconds, serverNow());
};

/** Where to go on from the line: in its song, or with the next once that ran out or lost its file. */
function onwards(jam: Jam): Pick<Word, 'song' | 'at'> {
	const { song, at, over } = lineNow(jam);
	if (over === 0 && listOf(jam).some(({ id }) => id === song)) return { song, at };
	return { song: afterLine(jam)[0]?.id ?? song, at: 0 };
}

function createJamHost() {
	let jam = $state.raw<Jam | null>(null);
	// Where the player stood as it was closed here. It stays closed until Play here or a song is picked.
	let closed = $state.raw<Sounding | null>(null);
	let taking = $state(false);
	let Panel: Component | null = null;
	let player: SharedPlayer | null = null;
	let detach: (() => void) | null = null;
	// The songs in the player, by number: what it plays is the one at its index.
	let ids: number[] = [];
	// The song shown on a page that does not play.
	let shown: number | null = null;

	// The last word the server took, the time it gave, and what it made the Jam's revision.
	let said: (Word & { at_ms: number | null; revision: number }) | null = null;
	let out = 0;
	let failed: (Word & { answered: number | null }) | null = null;
	let retries = 0;
	let obeyed = 0;
	let pendingAnswer: number | null = null;
	let retry: ReturnType<typeof setTimeout> | undefined;
	let stall: ReturnType<typeof setTimeout> | undefined;
	let now: Pick<Sounding, 'song' | 'state' | 'since'> = { song: null, state: 'paused', since: 0 };

	const here = $derived(isMine(jam) && !closed);

	function sounding(): Sounding {
		if (closed) return closed;
		const { playbackState, currentQueueItem, currentIndex } = playerStore;
		const song = currentQueueItem ? (ids[currentIndex] ?? null) : null;
		const state = SOUNDS[playbackState];
		if (song !== now.song || state !== now.state) {
			now = { song, state, since: Date.now() };
			clearTimeout(stall);
			if (state === 'stalled') stall = setTimeout(check, STALL_MS);
		}
		return { ...now, at: spotNow(), fade: fadeNow() };
	}

	/** Whether the line is not the last word's: one that was given up on landed after it. */
	function isUndone(): boolean {
		if (!jam || !said || jam.revision <= said.revision) return false;
		const { song_id, position_ms, is_playing } = jam.playing;
		return song_id !== said.song || position_ms !== inMs(said.at) || is_playing !== said.playing;
	}

	/** Whether this device's clock was set since the last word, which then named the wrong time. */
	function isMistimed(): boolean {
		if (!said?.playing || said.at_ms === null) return false;
		return Math.abs((serverTimeAt(said.when) ?? said.at_ms) - said.at_ms) > MISTIMED_MS;
	}

	/** Says what the player does, when the last word no longer does. */
	function check(): void {
		const doing = sounding();
		// A take says so itself, and the Jam may name this page before its song is loaded.
		if (!isMine(jam) || taking || out > 0) return;
		const force = pendingAnswer !== null || isUndone() || isMistimed();
		const word = wordDue(doing, force ? null : said, Date.now());
		if (!word) return;
		// One that failed is tried again in a while. Another song, a press, or a wish does not wait.
		if (
			failed?.song === word.song &&
			failed.playing === word.playing &&
			failed.answered === pendingAnswer
		) {
			return;
		}
		void speak(word);
	}

	async function give(word: Word, take = false, keepalive = false): Promise<void> {
		out += 1;
		const answered = take ? null : pendingAnswer;
		const spelled = spell(word, answered);
		try {
			const { id, revision } = await sayJamWord(
				{ ...spelled, song_id: word.song, take },
				keepalive
			);
			retries = 0;
			if (answered !== null && pendingAnswer === answered) pendingAnswer = null;
			if (id === jam?.id && revision > (said?.revision ?? 0)) {
				said = { ...word, at_ms: spelled.at_ms, revision };
			}
		} finally {
			out -= 1;
		}
	}

	async function speak(word: Word): Promise<void> {
		clearTimeout(retry);
		const answered = pendingAnswer;
		try {
			await give(word);
			failed = null;
		} catch {
			failed = { ...word, answered };
			const delay = RETRY_MS[Math.min(retries++, RETRY_MS.length - 1)];
			// One that hung has waited already.
			const waited = Date.now() - word.when;
			retry = setTimeout(
				() => {
					failed = null;
					check();
				},
				Math.max(0, delay - waited)
			);
		}
		check();
	}

	/** The page or the person goes: whoever looks on sees a pause, not a host who went quiet. */
	async function sayPaused(): Promise<void> {
		const { song, at, state, fade } = sounding();
		if (!isMine(jam) || song === null || state === 'ended') return;
		if (said?.playing === false && out === 0) return;
		const word = { song, at, playing: false, when: Date.now(), fade };
		await give(word, false, true).catch(() => undefined);
	}

	const queue: SharedQueue = {
		name: 'Jam',
		get Panel() {
			return Panel!;
		},
		line: 'Jam',
		get count() {
			return jam?.waiting.length ?? 0;
		},
		upcoming: null,
		get locked() {
			return here ? null : 'Press Play to bring the Jam here';
		},
		get elsewhere() {
			return !here;
		},
		playLocked: null,
		takesNext: true,
		passes: () => 0,
		play(items) {
			void playNow(items);
			return true;
		},
		add: (items, next) => void addToJam(items, next),
		resume() {
			if (!here) {
				void take();
				return true;
			}
			const { playbackState, progress, duration, currentIndex } = playerStore;
			const ranOut = playbackState === 'paused' && duration > 0 && duration - progress < END_S;
			if (playbackState !== 'ended' && !ranOut) return false;
			// On to the song after it, when one came in.
			playAt(currentIndex + 1 < ids.length ? currentIndex + 1 : currentIndex);
			return true;
		},
		close() {
			const doing = sounding();
			closed = doing.state === 'ended' ? doing : { ...doing, state: 'paused' };
			return false;
		}
	};

	/** Follows the player, and shows where the line is on a page that does not play. */
	function attach(): SharedPlayer {
		if (player) return player;
		const stopWords = $effect.root(() => {
			// Runs on what the player does and says, not on a timer.
			$effect(() => {
				void [sounding(), here, taking];
				untrack(check);
			});
			// The page that plays hears the Jam while it is hidden too.
			$effect(() => (here ? muxEventStream.hold() : undefined));
		});
		const spots = setInterval(() => {
			if (!jam?.playing.is_playing || isMine(jam) || closed || document.hidden) return;
			const { at, over } = lineNow(jam);
			player?.spot(at);
			if (over >= QUIET_MS) askPast(jam.playing);
		}, 1000);
		window.addEventListener('pagehide', sayPaused);
		const signOut = registerLastWord(() => {
			playerStore.pause();
			return sayPaused();
		});
		detach = () => {
			signOut();
			stopWords();
			clearInterval(spots);
			clearTimeout(retry);
			clearTimeout(stall);
			window.removeEventListener('pagehide', sayPaused);
		};
		return (player = playerStore.share(queue));
	}

	/** Forgets the Jam, with the player wherever it is. */
	function reset(): void {
		detach?.();
		detach = player = jam = closed = said = failed = pendingAnswer = shown = null;
		ids = [];
		retries = obeyed = 0;
		taking = false;
		now = { song: null, state: 'paused', since: 0 };
	}

	/** Puts the Jam's songs in the player. Answers them, and whether that changed anything. */
	function relist(songs: JamSong[]): { items: QueueItem[]; moved: boolean } {
		const next = songs.map((song) => song.id);
		const moved = next.length !== ids.length || next.some((id, at) => id !== ids[at]);
		ids = next;
		return { items: songs.map(itemOf), moved };
	}

	const playAt = (index: number, seconds = 0): void => {
		if (jam) player?.play(relist(listOf(jam)).items, index, seconds);
	};

	/** The Jam changed, and this page plays it: only the list is taken, round the song playing. */
	function keepPlaying(next: Jam): void {
		const playing = ids[playerStore.currentIndex];
		const songs = listOf(next);
		const { items, moved } = relist(songs);
		if (!moved || songs.length === 0) return;
		const at = ids.indexOf(playing);
		if (at < 0) {
			// It was taken out as it started, before the server heard that it plays.
			const [after] = afterLine(next);
			if (after) return player?.play(items, ids.indexOf(after.id));
			const line = ids.indexOf(next.playing.song_id);
			return player?.show(items, Math.max(0, line), lineNow(next).at);
		}
		player?.list(items, at);
		// The queue had run out, and a song came in.
		if (playerStore.playbackState === 'ended' && at + 1 < items.length) player?.play(items, at + 1);
	}

	/** The Jam plays on another page, or on none: this one is silent and shows it. */
	function show(next: Jam): void {
		const songs = listOf(next);
		if (songs.length === 0) return;
		const { song_id: line } = next.playing;
		const { items, moved } = relist(songs);
		const at = ids.indexOf(line);
		const index = at < 0 ? Math.max(0, ids.indexOf(afterLine(next)[0]?.id ?? -1)) : at;
		const seconds = at < 0 ? 0 : lineNow(next).at;
		if (shown !== line) {
			player?.show(items, index, seconds);
			shown = line;
			return;
		}
		if (moved) player?.list(items, index);
		player?.spot(seconds);
	}

	/** The line is this page's and nothing of it is here: a start or a take given up on went through. */
	function goOn(next: Jam): void {
		const { song, at } = onwards(next);
		const index = listOf(next).findIndex(({ id }) => id === song);
		closed = shown = null;
		if (next.playing.is_playing && index >= 0) playAt(index, at);
		else show(next);
	}

	/** Acts on a member's or other host tab's wish once, while this page sounds or loads it. */
	function obey(next: Jam): void {
		const { asked } = next.playing;
		if (taking || closed || !asked || asked.at_ms === obeyed) return;
		if (serverNow() - asked.at_ms >= OBEY_MS) return;
		obeyed = asked.at_ms;
		const doing = sounding();
		if (doing.song !== asked.song_id) return;
		if (doing.state !== 'playing' && doing.state !== 'stalled') return;
		if (asked.does === 'next') playerStore.nextTrack();
		else if (asked.does === 'previous') playerStore.previousTrack();
		else if (asked.position_ms != null) playerStore.seekTo(asked.position_ms / 1000);
		pendingAnswer = asked.at_ms;
		failed = null;
		clearTimeout(retry);
	}

	/** Takes what the Jam is now. Safe to run again. */
	function apply(): void {
		const next = currentJam();
		if (!next || !hosts(next)) return;
		const wasMine = isMine(jam);
		const sounded = wasMine
			? !closed
			: !player && (playerStore.isPlaying || playerStore.isBuffering);
		jam = next;
		attach();
		if (isMine(next)) {
			if (pendingAnswer !== null && next.playing.asked?.at_ms !== pendingAnswer) {
				pendingAnswer = null;
			}
			if (!wasMine && !taking) goOn(next);
			else if (!closed) {
				keepPlaying(next);
				obey(next);
			}
			shown = null;
			return check();
		}
		said = failed = pendingAnswer = null;
		retries = 0;
		if (closed) return;
		show(next);
		if (sounded) {
			toastStore.notify(
				fromApp(next.playing) ? 'Playing in your app now' : 'Playing on another device or tab now',
				'info'
			);
		}
	}

	/**
	 * Brings the Jam to this page, at a song picked or where the line has it:
	 * only ever from a press. Nothing sounds before the server says yes, so no
	 * two pages play.
	 */
	async function take(song?: number): Promise<void> {
		// Now, inside the press, or the browser would keep it silent.
		void resumeAudioEngine();
		const from = currentJam();
		if (!from || taking) return;
		const fromAppPlaying =
			fromApp(from.playing) && from.playing.is_playing && lineNow(from).over === 0;
		taking = true;
		const place = song === undefined ? onwards(from) : { song, at: 0 };
		const word: Word = { ...place, playing: true, when: Date.now(), fade: fadeNow() };
		let refused: unknown = null;
		try {
			await give(word, true);
		} catch (error) {
			refused = error;
		}
		// The answer may be lost and the word taken all the same.
		if (refused || !isMine(currentJam())) await askJam();
		const now = currentJam();
		const index = now && isMine(now) ? listOf(now).findIndex(({ id }) => id === word.song) : -1;
		if (index < 0) {
			taking = false;
			sayJamFailed(refused, "Couldn't move the Jam here");
		} else {
			closed = null;
			jam = now!;
			attach();
			playAt(index, word.at);
			taking = false;
			apply();
			if (fromAppPlaying) toastStore.notify('Playing here. Stop it in your app too.', 'info');
		}
	}

	/** Plays a song of the Jam, here. */
	function play(song: number): void {
		const index = ids.indexOf(song);
		if (here && index >= 0) playAt(index);
		else void take(song);
	}

	/** Songs the host pressed Play on: they go in next, and the first of them starts. */
	async function playNow(items: QueueItem[]): Promise<void> {
		void resumeAudioEngine();
		const answer = await addToJam(items, true);
		if (!answer) return;
		// Past 50 new songs only the whole Jam names them.
		if (!answer.songs.length) await askJam();
		const next = currentJam();
		const first = answer.songs[0] ?? (next && afterLine(next)[0]);
		if (!first) return;
		apply();
		// One that came in after the list had run out plays by itself.
		if (!here || ids[playerStore.currentIndex] !== first.id) play(first.id);
	}

	/**
	 * Starts a Jam from the queue this page plays, which goes on without a gap:
	 * the songs the person has in the player stand in for the Jam's, so none
	 * of them loads again.
	 */
	async function start(userIds: string[]): Promise<void> {
		const { items } = startSongs();
		const { isPlaying } = playerStore;
		const word = { at: spotNow(), playing: isPlaying, when: Date.now(), fade: fadeNow() };
		const spelled = spell(word);
		await startJam(
			{
				...spelled,
				track_ids: items.map((item) => libraryTrackId(item)!),
				user_ids: userIds
			},
			(started) => {
				standIn(started, items);
				const playing = playerStore.currentQueueItem;
				jam = started;
				const { playing: line, revision } = started;
				said = { ...word, song: line.song_id, at_ms: spelled.at_ms, revision };
				const { items: list } = relist(listOf(started));
				const at = playing ? list.indexOf(playing) : -1;
				const port = attach();
				if (at >= 0) port.list(list, at);
				// They moved on to a song that is not in the Jam while the server made it.
				else port.play(list, 0, word.at);
			}
		).catch(async (error) => {
			// The answer may be lost and the Jam made all the same: then it is taken up from the line.
			await askJam();
			if (!isMine(currentJam())) throw error;
		});
	}

	/**
	 * The Jam is over. `kept`: this page played it, so its songs are the person's own queue
	 * now and play on. `left`: the player is closed, and their own queue may come back.
	 */
	function off(): 'kept' | 'left' | null {
		if (!player) return null;
		const how = here && playerStore.currentQueueItem ? 'kept' : 'left';
		player.letGo(how);
		reset();
		return how;
	}

	return {
		/** Hands over what the player shows in its Queue tab: loaded beside this, since it reads this. */
		use(panel: Component): void {
			Panel = panel;
		},
		/** Whether this page plays the Jam. */
		get here() {
			return here;
		},
		get taking() {
			return taking;
		},
		/** What its player does, in words. */
		get status(): string {
			const { playbackState, serverNote, isPlaying, isBuffering } = playerStore;
			if (serverNote) return serverNote;
			if (playbackState === 'ended') return 'Nothing next. It starts again when a song comes in.';
			return isPlaying || isBuffering ? 'Playing on this device' : 'Paused';
		},
		/** The song in this page's player, ahead of the server's word for it. */
		get song() {
			return here && playerStore.currentQueueItem ? (ids[playerStore.currentIndex] ?? null) : null;
		},
		apply,
		take,
		play,
		start,
		off,
		/** The person signs out. Their player has let the Jam go by then. */
		stop: reset
	};
}

export const jamHost = createJamHost();
