import {
	PREVIEW_UNAVAILABLE,
	type PlaybackSource,
	type PlaybackState,
	type NowPlaying,
	type PlayEnd,
	type QueueItem
} from '$lib/features/player/playback/types';
import { untrack } from 'svelte';
import {
	buildPlaybackSource,
	ensureSourceModule,
	itemSourceKey,
	needsConversion,
	nextFallbackSource,
	resolveUnplayableReason,
	type BuiltSource,
	type UnplayableReason
} from '$lib/features/player/playback/buildSource';
import {
	createPlaybackSession,
	sessionKeyFor
} from '$lib/features/player/playback/playbackSession';
import type { TranscodeFormat } from '$lib/features/player/playback/transcodeTarget';
import {
	AUTOPLAY_BLOCKED,
	NativeAudioSource,
	STREAM_REFUSED,
	UNPLAYABLE_ERROR
} from '$lib/features/player/playback/NativeAudioSource';
import { createTransition, type Preload } from '$lib/features/player/playback/transition';
import { edgesOf } from '$lib/features/player/playback/fadeWindow';
import { playEndFrom } from '$lib/features/player/playback/playEnd';
import { isSaidRefusal } from '$lib/features/player/playback/streamRefusal';
import {
	getPlaybackConversionQueryOptions,
	type Conversion
} from '$lib/features/player/queries/conversion';
import { queryClient } from '$lib/queries/QueryClient';
import { radioSession } from '$lib/features/player/state/radioSession.svelte';
import { sayFailed, sayStopped, whyFailed, type Failure } from './failureNotes';
import { getStoredVolume, nextEntryId, storeVolume } from './playerUtils';
import { performCleanup, type Step } from './playerQueueOps';
import { buildNowPlayingMetadata } from './playerSourceResolver';
import { repeat } from './repeat.svelte';
import { createServerWait } from './serverWait.svelte';
import { resumeAudioEngine } from '$lib/features/player/playback/audioElement';
import { registerUserSessionReset } from '$lib/utils/userSessionCleanup';
import {
	persistSession,
	forgetSession,
	restoreSessionData,
	hasStoredSession,
	buildResumeState
} from './playerSessionManager';
import { createPlayOrder } from './playOrder.svelte';
import { createQueueEdits, type QueueState } from './playerQueueMethods';
import { createSharing } from './sharedQueue.svelte';
import { createSongLevels } from './songLevels';
import {
	buildPlayQueueState,
	computeToggleShuffle,
	changeItemSource
} from './playerPlaybackMethods';

export { REPEAT_LABELS } from './repeat.svelte';
export type { UnplayableReason };

const MAX_CONSECUTIVE_ERRORS = 3;
const PREVIEW_FADE_S = 2;
const ERROR_SKIP_DELAY_MS = 2000;
const MAX_HISTORY_LENGTH = 3;
const SESSION_PERSIST_INTERVAL_MS = 5000;
const SESSION_REPORT_INTERVAL_MS = 10_000;
const MAX_SESSION_REPORT_FAILURES = 3;
const REARM_AFTER_PLAYED_S = 30;
// Progress arrives a few times a second; a bigger jump is a seek, not listening.
const MAX_PROGRESS_STEP_S = 5;
// The next track loads this long before the current one ends, or this long
// before a crossfade that starts earlier.
const PRELOAD_LEAD_S = 30;
const PRELOAD_BEFORE_FADE_S = 15;
// Sought back this far past the preload's time, the preload is dropped.
const PRELOAD_RELEASE_S = 15;

/**
 * How the current item is recovering. A failed item is reloaded once (as a transcode when the
 * browser could not read it, and not at all when that was one already), then moved to another
 * source once, without a word, where an original the browser could not read is reloaded once
 * more as a transcode. Then it is counted failed and skipped after a pause, with one message; three
 * failures in a row stop playback. A track that fails soon after starting spends the same steps,
 * and only real playback clears the count. Thirty seconds heard since the last load earns the
 * steps back, so a dropped connection on a long track retries each time. A decode error after
 * that point is the file's, and is not retried: it would fail there again, for ever. A load
 * the server refused (the source asks it why) is reloaded as it was, never as a transcode, and
 * its message says why; a conversion it refused fails as one it is not making.
 *
 * A track the browser cannot play while the server is not converting is never asked for: it
 * fails at once, may still move to another source, and is marked with why.
 *
 * A server that is out of reach or busy is not a failed track: the track and the queue are held
 * and it is tried again (`serverWait`), but never by itself while the listener has it paused; a
 * track that failed for good is not skipped then either. A browser that will not play without a
 * press leaves it paused too.
 */
type RecoveryPhase = 'idle' | 'loading' | 'retrying' | 'fallingBack' | 'failed';
// A rejoin loads the same track again, after the browser refused it at a join
// or the server could not send it: the same play goes on, so it spends no
// recovery step and keeps what recovery knows. A resume loads the track Play
// is pressed on, restored and not loaded yet, or failed for good.
type LoadKind = 'fresh' | 'retry' | 'fallback' | 'rejoin' | 'resume';

interface Recovery {
	phase: RecoveryPhase;
	/** Bumped by every load: a callback from an older load is ignored. */
	generation: number;
	/** The tracks that failed in a row and why; its length is the error count. */
	failed: Failure[];
	/** The current load asked the server for a transcode. */
	transcoded: boolean;
	/** The browser could not read this track's original, so its reloads stay transcodes. */
	directFailed: boolean;
	/** The item moved to another source once already. */
	fellBack: boolean;
	/** The track was brought back and not heard yet: if it fails, none starts in its place. */
	restored: boolean;
	/** Seconds heard since the last load, counted from the player's own progress. */
	heard: number;
	lastPosition: number;
	skipTimer: ReturnType<typeof setTimeout> | null;
}

const LOAD_PHASE: Record<Exclude<LoadKind, 'rejoin'>, RecoveryPhase> = {
	fresh: 'loading',
	retry: 'retrying',
	fallback: 'fallingBack',
	resume: 'loading'
};

// The load error for a track the server would not convert; its message is the Conversion.
const NOT_CONVERTING = 'NOT_CONVERTING';

function createPlayerStore() {
	let currentSource = $state<PlaybackSource | null>(null);
	let nowPlaying = $state<NowPlaying | null>(null);
	let playbackState = $state<PlaybackState>('idle');
	let isSeekable = $state(true);
	const initialVolume = getStoredVolume();
	let volume = $state(initialVolume);
	let unmutedVolume = initialVolume || 75;
	let progress = $state(0);
	let duration = $state(0);
	let isPlayerVisible = $state(false);
	let queue = $state.raw<QueueItem[]>([]);
	let currentIndex = $state(0);
	let shuffleEnabled = $state(false);
	let shuffleOrder = $state.raw<number[]>([]);
	// Whether the server converts, as last read; null until read, or when it could not be.
	let conversion = $state<Conversion | null>(null);
	// Queue items that failed to play here, by source and id, with why.
	let unplayable = $state<Record<string, UnplayableReason>>({});
	// The current load is a conversion for this browser.
	let converting = $state(false);
	// Playback stopped at a track's end because the rating floor passes over the rest.
	let floorStopped = $state(false);
	// Bumped by every new play of a track (a fresh load or a move to the next),
	// so the same song twice in a row counts twice.
	let playId = $state(0);
	// Bumped whenever the additive Undo stack changes so reactive UI tracks it.
	let undoRevision = $state(0);
	// Why the last play ended and where it was, read when `playId` moves on or the player stops.
	let playEnd: PlayEnd = 'stopped';
	let playEndProgress: number | null = null;
	// The load whose next track was asked for, so each play preloads once;
	// null lets the next position ask again.
	let preloadFor: number | null = null;
	// The listener paused this song and has not played it since: a reload
	// after a failure waits for them to press play.
	let listenerPaused = false;
	// Where the load under way starts playing, until it is there; until then
	// the source's own position is not the listener's.
	let landAt: number | null = null;
	const recovery: Recovery = {
		phase: 'idle',
		generation: 0,
		failed: [],
		transcoded: false,
		directFailed: false,
		fellBack: false,
		restored: false,
		heard: 0,
		lastPosition: 0,
		skipTimer: null
	};
	let lastPersistTime = 0;

	function cancelSkip(): void {
		if (recovery.skipTimer) clearTimeout(recovery.skipTimer);
		recovery.skipTimer = null;
	}

	/** Starts a load in the given phase and returns its generation. */
	function beginLoad(phase: RecoveryPhase): number {
		cancelSkip();
		recovery.phase = phase;
		recovery.heard = 0;
		recovery.lastPosition = 0;
		landAt = null;
		floorStopped = false;
		preloadFor = null;
		return ++recovery.generation;
	}

	const isCurrent = (gen: number) => gen === recovery.generation;
	const isLive = (gen: number) =>
		isCurrent(gen) && recovery.phase !== 'failed' && playbackState !== 'error';

	const currentPosition = (): number => {
		const t = landAt === null ? currentSource?.getCurrentTime() : undefined;
		return t !== undefined && Number.isFinite(t) && t > 0 ? t : progress;
	};

	/** Another play begins; `endedBy` is why the last one ended. */
	function newPlay(endedBy: PlayEnd, endedAt: number | null = currentPosition()): void {
		playEnd = endedBy;
		playEndProgress = endedAt;
		playId++;
		serverWait.over();
	}

	function resumePlaying(): void {
		void resumeAudioEngine();
		if (!sharing.resume()) playOn();
	}

	function playOn(): void {
		listenerPaused = false;
		if (serverWait.held) serverWait.now();
		else if (hasQueue && !recovery.skipTimer && ['idle', 'failed'].includes(recovery.phase)) {
			// Nothing is loaded yet, or nothing skips on from this one and it is tried again.
			// A press starts the count over: three on one broken song are not three broken songs.
			recovery.failed = [];
			void loadQueueItem(currentIndex, 'resume');
		} else currentSource?.play();
	}

	function pausePlaying(): void {
		listenerPaused = true;
		if (serverWait.waiting) serverWait.rest();
		currentSource?.pause();
		// The browser says nothing when a song that ended, or is not loaded yet, is paused.
		if (sharing.queue && ['ended', 'loading'].includes(playbackState)) playbackState = 'paused';
		transition.interrupt();
		session.paused(progress);
		persist();
	}

	const readQueue = (): QueueState => ({ queue, currentIndex, shuffleEnabled, shuffleOrder });
	function setQueue(next: Partial<QueueState>): void {
		if (next.queue) queue = next.queue;
		if (next.currentIndex !== undefined) currentIndex = next.currentIndex;
		if (next.shuffleEnabled !== undefined) shuffleEnabled = next.shuffleEnabled;
		if (next.shuffleOrder) shuffleOrder = next.shuffleOrder;
	}

	// Whoever still loads songs for the queue in the player. Aborted once it has another,
	// so a long list's later pages never land in a queue they were not read for.
	let queueLoader = new AbortController();
	// The songs of a shared queue were kept while nobody listened: this browser stores them, and
	// the person's other players hear of them once they play here.
	let unheard = false;
	function changeQueue(loader = new AbortController()): void {
		queueLoader.abort();
		queueLoader = loader;
		unheard = false;
	}

	// The person is listening. A player that stands still was stored as it stopped, and since
	// then another tab may have stored a newer queue, or their phone saved one.
	const goingOn = () => isPlaying || (isBuffering && !listenerPaused);

	// A keeper's list comes in the order it plays.
	function setList(items: QueueItem[], index: number): void {
		const stamped = items.map((item) =>
			item.entryId ? item : { ...item, entryId: nextEntryId() }
		);
		setQueue({ queue: stamped, currentIndex: index, shuffleEnabled: false, shuffleOrder: [] });
		floorStopped = false;
	}

	const sharing = createSharing({
		leaveOwn() {
			edits.clearUndo();
			if (goingOn() || !hasStoredSession()) persist(goingOn());
			changeQueue();
		},
		keep() {
			unheard = !goingOn();
			persist();
		},
		close: closePlayer,
		list: setList,
		play(items, index, seconds = 0) {
			// The load moves the index: the song before it is the one that played last.
			setList(items, currentIndex);
			isPlayerVisible = true;
			recovery.failed = [];
			void loadQueueItem(index, 'fresh', seconds);
		},
		show(items, index, seconds) {
			setList(items, index);
			hold(buildNowPlayingMetadata(items[index]), seconds);
		},
		spot: (seconds) => void (progress = seconds),
		jump,
		playOn() {
			playbackState = 'loading'; // Before sound starts, or a quick pause looks like the person's.
			playOn();
		}
	});

	const order = createPlayOrder({
		get queue() {
			return queue;
		},
		get currentIndex() {
			return currentIndex;
		},
		get shuffleEnabled() {
			return shuffleEnabled;
		},
		get shuffleOrder() {
			return shuffleOrder;
		},
		get playId() {
			return playId;
		},
		get shared() {
			return sharing.queue !== null;
		}
	});
	const isPlaying = $derived(playbackState === 'playing');
	const isBuffering = $derived(playbackState === 'buffering' || playbackState === 'loading');
	const hasQueue = $derived(queue.length > 0);
	const currentQueueItem = $derived(queue.length > 0 ? queue[currentIndex] : null);

	const session = createPlaybackSession({
		intervalMs: SESSION_REPORT_INTERVAL_MS,
		maxFailures: MAX_SESSION_REPORT_FAILURES,
		position: () => ({ seconds: progress, isPaused: playbackState !== 'playing' }),
		duration: () => duration
	});

	const levels = createSongLevels({
		placeOf: (item) => (queue[currentIndex] === item ? currentIndex : queue.indexOf(item)),
		after: order.after
	});

	const transition = createTransition({ handover, refused });
	const serverWait = createServerWait({
		tryAgain: () => void loadQueueItem(currentIndex, 'rejoin'),
		unload(state) {
			recovery.generation++;
			transition.reset();
			currentSource = null;
			playbackState = state;
		}
	});

	$effect.root(() => {
		$effect(() => {
			// A queue edit, a source switch or the rating floor changed what plays next.
			const next = order.upcoming;
			untrack(() => {
				if (transition.preload?.item === next) return;
				transition.drop();
				preloadFor = null;
				if (next && duration > 0 && currentSource instanceof NativeAudioSource) {
					const lead = Math.max(
						PRELOAD_LEAD_S,
						duration - transition.earliestStart(duration) + PRELOAD_BEFORE_FADE_S
					);
					if (duration - progress <= lead) preloadNext(recovery.generation);
				}
			});
		});
	});

	/** A step past the end of a shuffled queue starts its next lap's order. */
	function enterLap(step: Step): void {
		const lap = order.lapOf(step);
		if (lap) shuffleOrder = lap;
	}

	// A repeating queue keeps what it played, to come back to it. A shared one is its keeper's.
	function tidy(): void {
		if (sharing.queue) return;
		if (order.repeatMode !== 'queue') setQueue(performCleanup(readQueue(), MAX_HISTORY_LENGTH));
		persist();
	}

	/** Plays the track a forward step lands on. */
	function advance(step: Step): void {
		enterLap(step);
		const loader = queueLoader;
		// Not a queue that took this one's place meanwhile.
		void loadQueueItem(step.index).then(() => loader === queueLoader && tidy());
	}

	/**
	 * Stores the person's own queue: never a shared one, and nothing while the
	 * player is empty (not restored yet). Only closing their own forgets it.
	 * Their other players hear of it with `send`.
	 */
	function persist(send = !unheard): void {
		if (sharing.queue || !nowPlaying) return;
		persistSession({ ...readQueue(), nowPlaying, progress }, send);
	}

	function applyResetState(): void {
		edits.clearUndo();
		changeQueue();
		// Whatever the last load still reports is no longer about this player.
		recovery.generation++;
		playEnd = playEndFrom(playbackState, 'stopped');
		playEndProgress = currentPosition();
		radioSession.end();
		transition.reset();
		preloadFor = null;
		currentSource = null;
		nowPlaying = null;
		playbackState = 'idle';
		isSeekable = true;
		isPlayerVisible = false;
		progress = 0;
		duration = 0;
		setQueue({ queue: [], currentIndex: 0, shuffleEnabled: false, shuffleOrder: [] });
		cancelSkip();
		serverWait.over();
		recovery.phase = 'idle';
		recovery.transcoded = false;
		recovery.failed = [];
		unplayable = {};
		converting = false;
		floorStopped = false;
		listenerPaused = false;
		session.clear();
		if (!sharing.queue) forgetSession();
	}

	function closePlayer(): void {
		void session.end(progress);
		applyResetState();
	}

	/** Reads whether the server converts, from the cache while it is fresh unless `fresh`. */
	async function readConversion(fresh = false): Promise<Conversion | null> {
		const options = getPlaybackConversionQueryOptions();
		try {
			const answer = await queryClient.fetchQuery(fresh ? { ...options, staleTime: 0 } : options);
			conversion = answer.conversion;
		} catch {
			conversion = null;
		}
		return conversion;
	}

	function unplayableReasonFor(item: QueueItem): UnplayableReason | null {
		return resolveUnplayableReason(item, unplayable, conversion);
	}

	/** What a built source says about the current track becomes the player's. */
	function applyBuilt(built: { format: TranscodeFormat | null; seekable: boolean }): void {
		isSeekable = built.seekable;
		recovery.transcoded = built.format !== null;
		converting = built.format !== null;
	}

	/**
	 * Loads the queue's item at `index`. Played songs may be tidied away while
	 * it waits, which moves every index, so past the first wait only `item` and
	 * `currentIndex` name it. A new play starts `at` that many seconds.
	 */
	async function loadQueueItem(index: number, kind: LoadKind = 'fresh', at = 0): Promise<void> {
		const item = queue[index];
		if (!item) return;
		const gen = beginLoad(kind === 'rejoin' ? recovery.phase : LOAD_PHASE[kind]);
		if (kind !== 'retry' && kind !== 'rejoin') {
			recovery.transcoded = false;
			recovery.directFailed = false;
			recovery.fellBack = kind === 'fallback';
		}
		if (item.sourceType === 'youtube' || item.sourceType === 'preview') {
			await ensureSourceModule(item.sourceType);
			if (!isCurrent(gen)) return;
		}
		const prevItem = currentSource ? (queue[currentIndex] ?? null) : null;
		const outgoingProgress = currentPosition();
		// A rejoin is the same play going on, so its session stays open.
		if (kind !== 'rejoin') void session.end(progress);
		transition.reset();
		currentSource = null;
		if (kind === 'fresh') {
			// A song its keeper ends was not skipped by whoever listens here.
			newPlay(playEndFrom(playbackState, sharing.locked ? 'stopped' : 'skipped'), outgoingProgress);
			listenerPaused = recovery.restored = false;
			progress = at;
			duration = 0;
		}
		// Any other load is of the same track: it picks up where the listener was.
		landAt = progress;
		// A reload of the song playing (a retry, another source) keeps the level it
		// started at; a new play waits for its loudness beside the stream, for a
		// moment. Its sound edges are taken whenever the loudness answers.
		const read = levels.read(item);
		const level = levels.forPlay(playId, item, prevItem, read);
		currentIndex = index;
		playbackState = 'loading';
		if (recovery.directFailed || needsConversion(item)) {
			const state = await readConversion();
			if (!isCurrent(gen)) return;
			if (state === 'off' || state === 'unavailable') {
				converting = false;
				nowPlaying = buildNowPlayingMetadata(item);
				handleTrackError(gen, { code: NOT_CONVERTING, message: state });
				return;
			}
		}
		// Fading songs may hold both decks for a few milliseconds after a skip;
		// a rejoin waits for the deck that played.
		const deck = transition.waitForDeck(kind === 'rejoin');
		if (deck) {
			await deck;
			if (!isCurrent(gen)) return;
		}
		let built: BuiltSource;
		try {
			// The spot as it is now: a seek made meanwhile moved it, and costs no second conversion.
			built = buildPlaybackSource(item, recovery.directFailed, landAt ?? 0, () =>
				readConversion(true)
			);
		} catch (e) {
			handleTrackError(
				gen,
				e instanceof Error ? { code: 'LOAD_ERROR', message: e.message } : undefined
			);
			return;
		}
		const { source } = built;
		applyBuilt(built);
		currentSource = source;
		nowPlaying = buildNowPlayingMetadata(item);
		// What a resume restores is stored already, and saving it would pass it
		// to the person's other players as a queue they just started here.
		if (kind !== 'resume') persist();
		transition.follow({ source, item, transcoded: built.format !== null });
		void read.then((loudness) => transition.timed(source, edgesOf(loudness)));
		subscribeToSource(source, gen);
		source.setVolume(volume);
		try {
			const loadPromise = source.load({
				trackSourceId: item.trackSourceId,
				url: built.url,
				format: item.format
			});
			// A failure while the level is awaited is heard below, not as unhandled.
			loadPromise.catch(() => {});
			if (kind !== 'rejoin') session.begin(sessionKeyFor(item));
			// The level is in place before anything is heard, and stays for the song.
			const factor = await level;
			if (!isLive(gen)) return;
			levels.set(source, factor);
			levels.started(playId, source);
			// Read now, not when the load began: Play and Pause may be pressed meanwhile.
			const deferredPlay = item.sourceType === 'youtube' || item.sourceType === 'preview';
			if (!deferredPlay && !listenerPaused) source.play();
			await loadPromise;
			if (!isLive(gen)) return;
			const spot = landAt ?? built.start;
			landAt = null;
			// A conversion was started there; anything else, or a later seek, goes there now.
			if (spot !== built.start) source.seekTo(spot);
			progress = spot;
			if (listenerPaused) playbackState = 'paused';
			else if (deferredPlay) source.play();
		} catch (e) {
			handleTrackError(
				gen,
				e instanceof Error ? { code: 'LOAD_ERROR', message: e.message } : undefined
			);
		}
	}

	function handleTrackError(gen: number, reported?: { code: string; message: string }): void {
		// A failed load reports twice, through the source and through its promise.
		if (!isCurrent(gen) || recovery.phase === 'failed') return;
		// The browser wants a press first: the song is loaded, and Play starts it.
		if (reported?.code === AUTOPLAY_BLOCKED) {
			serverWait.over();
			listenerPaused = true;
			playbackState = 'paused';
			return;
		}
		// A conversion the server refused fails as one it was found not making before the load.
		const error =
			reported?.code === STREAM_REFUSED && reported.message === 'not_converting'
				? { code: NOT_CONVERTING, message: conversion === 'off' ? 'off' : 'unavailable' }
				: reported;
		const index = currentIndex;
		const item = queue[index];
		const trackName = nowPlaying?.trackName ?? item?.trackName ?? 'Unknown track';
		const { phase, transcoded } = recovery;
		const isPreview = item?.sourceType === 'preview';
		const undecodable = error?.code === UNPLAYABLE_ERROR && !isPreview;
		const notConverting = error?.code === NOT_CONVERTING;
		const previewUnavailable = error?.code === PREVIEW_UNAVAILABLE;
		const answer = error?.code === STREAM_REFUSED ? error.message : '';
		const refusal = isSaidRefusal(answer) ? answer : null;
		const fileBroke = undecodable && recovery.heard >= REARM_AFTER_PLAYED_S;
		if (answer === 'unreachable' || serverWait.overdue) return serverWait.failed(listenerPaused);
		// A first failure may be transient: reload once. An original the browser could
		// not read becomes a transcode, on the source it moved to as well. A transcode it
		// could not read, or the server refused, is not one to repeat, but a load that
		// failed as the server came back says nothing of it.
		const reload = phase === 'loading' || (phase === 'fallingBack' && undecodable);
		const settled = transcoded && (undecodable || !!refusal) && !serverWait.waiting;
		if (
			item &&
			reload &&
			!settled &&
			!fileBroke &&
			!notConverting &&
			!previewUnavailable &&
			answer !== 'busy'
		) {
			recovery.directFailed ||= undecodable;
			void loadQueueItem(index, 'retry');
			return;
		}
		// The same track may play from another source (Plex fails, the local copy works).
		if (item && !recovery.fellBack && (phase === 'retrying' || phase === 'loading')) {
			const next = nextFallbackSource(item);
			const switched = next ? changeItemSource(queue, index, next) : null;
			if (switched && !switched.error) {
				queue = switched.newQueue;
				void loadQueueItem(index, 'fallback');
				return;
			}
		}
		// Busy, and there is no other source to play it from.
		if (answer === 'busy') return serverWait.failed(listenerPaused);
		cancelSkip();
		serverWait.over();
		recovery.phase = 'failed';
		playbackState = 'error';
		// A refusal is the server's, not the track's, so the queue does not mark it.
		const reason: UnplayableReason | null = notConverting
			? error?.message === 'off'
				? 'converting_off'
				: 'cannot_convert'
			: transcoded && !refusal
				? 'conversion_failed'
				: null;
		if (item && reason) unplayable = { ...unplayable, [itemSourceKey(item)]: reason };
		const why = previewUnavailable
			? 'no preview available'
			: whyFailed(item?.format, notConverting, refusal);
		recovery.failed.push({ track: trackName, why });
		// While the song can't be chosen here, its keeper moves on.
		const { locked } = sharing;
		if (recovery.failed.length >= MAX_CONSECUTIVE_ERRORS && !locked) {
			sayStopped(recovery.failed, refusal);
			// A shared queue stays, on this song: Play tries it again.
			if (!sharing.queue) applyResetState();
			return;
		}
		const convertingOff = reason === 'converting_off';
		// With a song paused, or restored and not heard yet, nothing else starts by itself.
		if (!listenerPaused && !recovery.restored && !locked && order.next() !== null) {
			sayFailed(`Skipped "${trackName}": ${why}`, 'warning', convertingOff);
			recovery.skipTimer = setTimeout(() => {
				recovery.skipTimer = null;
				if (!isCurrent(gen) || listenerPaused) return;
				// Found only now: played songs tidied away meanwhile move every index.
				const next = order.next();
				if (next === null) return;
				enterLap(next);
				void loadQueueItem(next.index);
			}, ERROR_SKIP_DELAY_MS);
		} else {
			const reasoned = notConverting || refusal || previewUnavailable;
			const note = `Can't play "${trackName}"${reasoned ? `: ${why}` : ''}`;
			sayFailed(note, 'error', convertingOff);
		}
	}

	function noteHeard(position: number): void {
		const step = position - recovery.lastPosition;
		recovery.lastPosition = position;
		if (step <= 0 || step > MAX_PROGRESS_STEP_S) return;
		recovery.heard += step;
		if (recovery.heard >= REARM_AFTER_PLAYED_S && recovery.phase !== 'failed') {
			recovery.phase = 'loading';
			recovery.fellBack = false;
		}
	}

	/**
	 * Loads the next track on the idle deck, picked now (with the rating
	 * floor's read) so the moment the current one ends waits on nothing. A
	 * preload that fails is dropped, and the track loads as usual at its turn.
	 */
	function preloadNext(gen: number): void {
		// A fading song holds the other deck until it ends.
		if (preloadFor === gen || transition.hasTail()) return;
		if (!(currentSource instanceof NativeAudioSource)) return;
		preloadFor = gen;
		order.pick('end', ({ step }) => {
			if (!isCurrent(gen) || preloadFor !== gen || step === null) return;
			const item = queue[step.index];
			if (
				!item ||
				item.sourceType === 'youtube' ||
				item.sourceType === 'preview' ||
				unplayableReasonFor(item)
			) {
				return;
			}
			void preload(item, gen);
		});
	}

	async function preload(item: QueueItem, gen: number): Promise<void> {
		if (needsConversion(item)) {
			const state = await readConversion();
			if (state === 'off' || state === 'unavailable') return;
			if (!isCurrent(gen) || preloadFor !== gen || order.upcoming !== item) return;
		}
		const { factor, loudness } = await levels.ahead(item, queue[currentIndex] ?? null);
		if (!isCurrent(gen) || preloadFor !== gen || order.upcoming !== item) return;
		let built: BuiltSource;
		try {
			built = buildPlaybackSource(item, false, sharing.queue?.passes(), () => readConversion(true));
		} catch (e) {
			console.warn('The next track could not be loaded ahead', e);
			return;
		}
		const { source } = built;
		if (!(source instanceof NativeAudioSource)) {
			source.destroy();
			return;
		}
		source.setVolume(volume);
		transition.prepare({
			item,
			source,
			format: built.format,
			seekable: built.seekable,
			edges: edgesOf(loudness)
		});
		// After prepare, which takes the deck: the level is in place before it plays.
		levels.set(source, factor);
		// A failure reaches the transition, which drops the preload.
		source
			.load({ trackSourceId: item.trackSourceId, url: built.url, format: item.format })
			.catch(() => {});
	}

	/** The preloaded track takes over, just before it plays: A's session ends, B's begins. */
	function handover(next: Preload): boolean {
		const step = order.atEnd();
		if (step === null || queue[step.index] !== next.item) return false;
		const outgoingProgress = currentPosition();
		void session.end(duration || progress);
		const gen = beginLoad('loading');
		recovery.directFailed = false;
		recovery.fellBack = false;
		applyBuilt(next);
		currentSource = next.source;
		currentIndex = step.index;
		nowPlaying = buildNowPlayingMetadata(next.item);
		playbackState = 'playing';
		progress = 0;
		duration = next.source.getDuration();
		newPlay('finished', outgoingProgress);
		levels.started(playId, next.source);
		subscribeToSource(next.source, gen);
		session.begin(sessionKeyFor(next.item));
		enterLap(step);
		tidy();
		return true;
	}

	/** The preloaded track did not start at its turn: it loads again, on the deck that played. */
	function refused(next: Preload): void {
		if (currentSource !== next.source || recovery.phase === 'failed') return;
		void loadQueueItem(currentIndex, 'rejoin');
	}

	function subscribeToSource(source: PlaybackSource, gen: number): void {
		source.onStateChange((state) => {
			if (!isCurrent(gen)) return;
			if (state === 'playing' && serverWait.overdue) return serverWait.failed(false);
			// A source that failed asks the server why, and the verdict comes with its error.
			if (state !== 'error') playbackState = state;
			else if (!listenerPaused) playbackState = 'loading';
			if (state === 'playing') {
				serverWait.over();
				unheard = false;
				listenerPaused = recovery.restored = false;
				floorStopped = false;
				recovery.failed = [];
				session.playing();
			}
			if (state === 'paused') {
				listenerPaused = true;
				session.paused(progress);
				transition.interrupt();
			}
			if (state === 'buffering') transition.hold();
			if (state === 'ended') {
				if (transition.ended()) return;
				void session.end(progress);
				order.pick('end', (next) => {
					if (!isCurrent(gen)) return;
					if (next.step !== null) {
						advance(next.step);
					} else if (next.floorStopped) {
						// The rest of the queue stays, for the floor to be lowered or a track picked.
						floorStopped = true;
					} else if (!sharing.queue) {
						// A shared queue waits on its last song for the next to come in.
						applyResetState();
					}
				});
			}
		});
		source.onProgress((t, d) => {
			if (!isCurrent(gen)) return;
			if (landAt === null) progress = t;
			if (d > 0) duration = d;
			noteHeard(t);
			const lead = Math.max(
				PRELOAD_LEAD_S,
				d - transition.earliestStart(d) + PRELOAD_BEFORE_FADE_S
			);
			if (d > 0 && d - t <= lead) {
				preloadNext(gen);
			} else if (d - t > lead + PRELOAD_RELEASE_S && transition.preload) {
				// Sought back well before the preload's time: B's stream (or transcode) waits for it.
				transition.drop();
				preloadFor = null;
			}
			transition.progress(t, d);
			// preview tier: PreviewAudioSource owns its own idempotent 2s fade; for any
			// other preview-flagged source keep volume idempotent across backward seeks.
			const item = queue[currentIndex];
			if (item?.isPreview && source.type !== 'preview' && d > 0) {
				const remaining = d - t;
				if (remaining <= PREVIEW_FADE_S && remaining >= 0) {
					source.setVolume(volume * Math.max(0, remaining / PREVIEW_FADE_S));
				} else {
					source.setVolume(volume);
				}
			}
			const now = Date.now();
			// Only playing moves the spot: an original's own ticks start at 0:00, before
			// a resume puts it back where it was.
			if (playbackState === 'playing' && now - lastPersistTime >= SESSION_PERSIST_INTERVAL_MS) {
				lastPersistTime = now;
				persist();
			}
		});
		source.onError((error) => {
			if (!isCurrent(gen)) return;
			handleTrackError(gen, error);
		});
	}

	/** Plays `items`. Whoever goes on loading songs for this queue hands over its `loader`. */
	function playQueue(
		items: QueueItem[],
		startIndex = 0,
		shuffle = false,
		loader = new AbortController()
	): void {
		if (items.length === 0) return;
		void resumeAudioEngine();
		const s = buildPlayQueueState(items, startIndex, shuffle);
		const taken = sharing.offer(
			s.shuffleEnabled ? s.shuffleOrder.map((i) => s.queue[i]) : s.queue.slice(s.startIndex)
		);
		// A station that does not play here would ask for more songs for ever.
		if (taken || !items.some((item) => item.playlistTrackId?.startsWith('radio:'))) {
			radioSession.end();
		}
		if (taken) return loader.abort();
		edits.clearUndo();
		changeQueue(loader);
		setQueue(s);
		isPlayerVisible = true;
		recovery.failed = [];
		unplayable = {};
		// So the queue can mark what will not play before it is reached.
		if (items.some(needsConversion)) void readConversion();
		void loadQueueItem(s.startIndex);
	}

	function stop(): void {
		if (!sharing.close()) closePlayer();
	}

	function jump(seconds: number): void {
		if (!isSeekable) return;
		transition.interrupt();
		if (landAt === null) currentSource?.seekTo(seconds);
		else landAt = seconds;
		progress = seconds;
		persist();
	}

	/** Puts a song in the player at a spot, silent and with nothing loaded. */
	function hold(shown: NowPlaying, seconds: number): void {
		const outgoingProgress = currentPosition();
		void session.end(progress);
		beginLoad('idle');
		transition.reset();
		currentSource = null;
		newPlay(playEndFrom(playbackState, 'stopped'), outgoingProgress);
		applyBuilt({ format: null, seekable: true });
		isPlayerVisible = true;
		recovery.failed = [];
		nowPlaying = shown;
		progress = seconds;
		duration = queue[currentIndex]?.duration ?? 0;
		playbackState = 'paused';
		// It waits for Play, as one the listener paused.
		listenerPaused = recovery.restored = true;
	}

	// The next person on this browser never resumes the last one's listening. Their
	// own queue goes with them, so a shared one lets go first.
	registerUserSessionReset(() => {
		sharing.drop();
		closePlayer();
	});

	const edits = createQueueEdits({
		read: readQueue,
		set: setQueue,
		shared: () => sharing.queue,
		own: sharing.own,
		persist,
		load: (index) => void loadQueueItem(index),
		start: playQueue,
		stop,
		onUndoChange: () => {
			undoRevision++;
		}
	});

	return {
		get currentSource() {
			return currentSource;
		},
		get nowPlaying() {
			return nowPlaying;
		},
		get playbackState() {
			return playbackState;
		},
		get isPlaying() {
			return isPlaying;
		},
		get isBuffering() {
			return isBuffering;
		},
		get isSeekable() {
			return isSeekable;
		},
		get volume() {
			return volume;
		},
		get progress() {
			return progress;
		},
		get duration() {
			return duration;
		},
		get isPlayerVisible() {
			return isPlayerVisible;
		},
		get hasQueue() {
			return hasQueue;
		},
		get hasNext() {
			return order.hasNext;
		},
		get hasPrevious() {
			return order.hasPrevious;
		},
		get hasNextAlbum() {
			return order.nextAlbum !== null;
		},
		get hasPreviousAlbum() {
			return order.previousAlbum !== null;
		},
		get shuffleEnabled() {
			return shuffleEnabled;
		},
		/** What happens at the queue's end, or a track's; off while a station plays. */
		get repeatMode() {
			return order.repeatMode;
		},
		/** Repeat can be changed: not while a station plays. */
		get canRepeat() {
			return !radioSession.active;
		},
		get queue() {
			return queue;
		},
		get currentIndex() {
			return currentIndex;
		},
		get currentQueueItem() {
			return currentQueueItem;
		},
		/** The tracks still to play, less those the rating floor passes over. */
		get upcomingQueueLength() {
			return sharing.queue?.upcoming ?? order.upcomingCount;
		},
		/** The library tracks the rating floor judges; empty while it is off. */
		get floorTrackIds() {
			return order.floorTrackIds;
		},
		/** What the cache holds of the queue's ratings while the floor is on, else null. */
		get floorRatings() {
			return order.ratings;
		},
		/** Playback stopped because the rating floor passes over the rest of the queue. */
		get floorStopped() {
			return floorStopped;
		},
		get currentTrackNumber() {
			return order.trackNumber;
		},
		get shuffleOrder() {
			return shuffleOrder;
		},
		/** What the player says while it waits for the server, or once it stopped; else null. */
		get serverNote() {
			return serverWait.note;
		},
		/** The current track plays as a conversion for this browser. */
		get converting() {
			return converting;
		},
		/** Bumped by every new play of a track, the same one again included. */
		get playId() {
			return playId;
		},
		/** Why the last play ended, read when `playId` moves on or the player stops. */
		get playEnd() {
			return playEnd;
		},
		/** Position in seconds where the outgoing play ended, captured before reset. */
		get playEndProgress() {
			return playEndProgress;
		},
		currentPosition,
		/** The queue that has the player and is not the person's own, or null. */
		get shared() {
			return sharing.queue;
		},
		share: sharing.take,

		earliestTransitionStart(length = duration): number {
			return transition.earliestStart(length);
		},

		unplayableReasonFor,

		/** Plays a video on its own. False when a shared queue has the player and keeps it. */
		playAlbum(source: PlaybackSource, metadata: NowPlaying): boolean {
			edits.clearUndo();
			radioSession.end();
			void resumeAudioEngine();
			if (sharing.offer([])) {
				source.destroy();
				return false;
			}
			changeQueue();
			const outgoingProgress = currentPosition();
			void session.end(progress);
			transition.reset();
			const gen = beginLoad('loading');
			newPlay(playEndFrom(playbackState, 'skipped'), outgoingProgress);
			progress = 0;
			duration = 0;
			recovery.failed = [];
			applyBuilt({ format: null, seekable: true });
			currentSource = source;
			transition.follow({ source, item: null, transcoded: false });
			nowPlaying = metadata;
			playbackState = 'loading';
			isPlayerVisible = true;
			setQueue({ queue: [], currentIndex: 0, shuffleOrder: [] });
			subscribeToSource(source, gen);
			source.setVolume(volume);
			persist();
			return true;
		},

		playQueue,

		nextTrack: sharing.choosing(() =>
			order.pick('next', ({ step }) => {
				if (step !== null) advance(step);
			})
		),

		previousTrack: sharing.choosing(() =>
			order.pick('previous', ({ step }) => {
				if (step !== null) void loadQueueItem(step.index);
			})
		),

		nextAlbum: sharing.choosing(() => {
			const index = order.nextAlbum;
			if (index !== null) advance({ index, lap: null });
		}),

		previousAlbum: sharing.choosing(() => {
			const index = order.previousAlbum;
			if (index !== null) void loadQueueItem(index);
		}),

		/** Off, then the whole queue, then this track. */
		cycleRepeat: sharing.own(() => {
			if (!radioSession.active) repeat.cycle();
		}),

		toggleShuffle: sharing.own(() => {
			setQueue(computeToggleShuffle(queue.length, currentIndex, shuffleEnabled));
			persist();
		}),

		jumpToTrack: sharing.own((index: number) => {
			if (index >= 0 && index < queue.length) void loadQueueItem(index);
		}),

		...edits,

		canUndoQueueEdit(): boolean {
			void [undoRevision, queue, currentIndex, shuffleEnabled, shuffleOrder];
			return edits.canUndoQueueEdit();
		},

		lastUndoLabel(): string | null {
			void [undoRevision, queue, currentIndex, shuffleEnabled, shuffleOrder];
			return edits.lastUndoLabel();
		},

		play: resumePlaying,
		pause: pausePlaying,
		togglePlay: () => (isPlaying ? pausePlaying() : resumePlaying()),
		seekTo: sharing.choosing(jump),
		setVolume(level: number): void {
			const clamped = Math.max(0, Math.min(100, level));
			if (clamped) unmutedVolume = clamped;
			volume = clamped;
			currentSource?.setVolume(clamped);
			transition.setVolume(clamped);
			storeVolume(clamped);
		},
		toggleMute(): void {
			this.setVolume(volume ? 0 : unmutedVolume);
		},
		setEvenOutVolume: levels.evenOut,
		stop,

		/** Brings the stored queue back, paused. With the `sameSongs` a list that still loads goes on. */
		resumeSession: sharing.own((sameSongs = false) => {
			const stored = restoreSessionData();
			const resume = stored && buildResumeState(stored);
			if (!resume) return;
			edits.clearUndo();
			if (!sameSongs) changeQueue();
			setQueue(resume);
			// It loads at Play: a tab nobody listens to holds no stream and no conversion.
			hold(buildNowPlayingMetadata(resume.currentItem), resume.progress);
			// Read now, so the queue can mark what will not play and Play need not wait to hear it.
			if (queue.some(needsConversion)) void readConversion();
		})
	};
}

export const playerStore = createPlayerStore();
