import type {
	PlaybackSource,
	PlaybackState,
	NowPlaying,
	PlayEnd,
	QueueItem
} from '$lib/features/player/playback/types';
import { untrack } from 'svelte';
import {
	buildPlaybackSource,
	ensureSourceModule,
	needsConversion,
	resolveUnplayableReason,
	type BuiltSource,
	type UnplayableReason
} from '$lib/features/player/playback/buildSource';
import {
	createPlaybackSession,
	sessionKeyFor
} from '$lib/features/player/playback/playbackSession';
import type { TranscodeFormat } from '$lib/features/player/playback/transcodeTarget';
import { createTransition, type Preload } from '$lib/features/player/playback/transition';
import { followsOnAlbum } from '$lib/features/player/playback/albumOrder';
import { edgesOf } from '$lib/features/player/playback/fadeWindow';
import { playEndFrom } from '$lib/features/player/playback/playEnd';
import {
	getPlaybackConversionQueryOptions,
	type Conversion
} from '$lib/features/player/queries/conversion';
import { queryClient } from '$lib/queries/QueryClient';
import { radioSession } from '$lib/features/player/state/radioSession.svelte';
import { getStoredVolume, stampSharedList, storeVolume } from './playerUtils';
import { performCleanup, type Step } from './playerQueueOps';
import { buildNowPlayingMetadata } from './playerSourceResolver';
import { repeat } from './repeat.svelte';
import { createServerWait } from './serverWait.svelte';
import { resumeAudioEngine, tryGetAudioEngine } from '$lib/features/player/playback/audioElement';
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
import { buildPlayQueueState, computeToggleShuffle } from './playerPlaybackMethods';
import { playbackTelemetry } from './playbackTelemetry.svelte';
import { createPreloader } from './preloader';
import {
	createRecovery,
	LOAD_PHASE,
	NOT_CONVERTING,
	type LoadKind,
	type RecoveryPhase
} from './recovery';
import { subscribePlaybackSource } from './sourceEvents';
import { audioFocus } from './audioFocus.svelte';

export { REPEAT_LABELS } from './repeat.svelte';
export type { UnplayableReason };

const MAX_HISTORY_LENGTH = 3;
const SESSION_REPORT_INTERVAL_MS = 10_000;
const MAX_SESSION_REPORT_FAILURES = 3;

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
	// The listener paused this song and has not played it since: a reload
	// after a failure waits for them to press play.
	let listenerPaused = false;
	// Monotonic counter bumped on every pausePlaying() so an async source-module
	// load cannot clobber a pause requested while the module was loading.
	let pauseRevision = 0;
	// Where the load under way starts playing, until it is there; until then
	// the source's own position is not the listener's.
	let landAt: number | null = null;
	let lastPersistTime = 0;

	const recoveryCtrl = createRecovery();
	const recovery = recoveryCtrl.state;

	/** Starts a load in the given phase and returns its generation. */
	function beginLoad(phase: RecoveryPhase): number {
		landAt = null;
		floorStopped = false;
		preloader.reset();
		return recoveryCtrl.beginLoad(phase);
	}

	const isCurrent = recoveryCtrl.isCurrent;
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
		audioFocus.interrupt();
		if (serverWait.held) serverWait.now();
		else if (hasQueue && !recovery.skipTimer && ['idle', 'failed'].includes(recovery.phase)) {
			// Nothing is loaded yet, or nothing skips on from this one and it is tried again.
			// A press starts the count over: three on one broken song are not three broken songs.
			recovery.failed = [];
			void loadQueueItem(currentIndex, 'resume');
		} else currentSource?.play();
	}

	function pausePlaying(): void {
		if (sharing.queue?.pause?.()) return;
		listenerPaused = true;
		pauseRevision += 1;
		if (serverWait.waiting) serverWait.rest();
		currentSource?.pause();
		// The browser says nothing when a song that ended, or is not loaded yet, is paused.
		if (sharing.queue && ['ended', 'loading'].includes(playbackState)) playbackState = 'paused';
		transition.interrupt();
		session.paused(progress);
		persist();
	}

	function syncFadeContext(): void {
		const cur = queue[currentIndex];
		const step = order.atEnd();
		const nextItem = step !== null ? queue[step.index] : null;
		const hasNext = Boolean(cur && nextItem && nextItem !== cur);
		const onAlbum = Boolean(cur && nextItem && followsOnAlbum(cur, nextItem));
		playbackTelemetry.setFadeContext(hasNext, onAlbum);
	}

	const readQueue = (): QueueState => ({ queue, currentIndex, shuffleEnabled, shuffleOrder });
	function setQueue(next: Partial<QueueState>): void {
		if (next.queue) queue = next.queue;
		if (next.currentIndex !== undefined) currentIndex = next.currentIndex;
		if (next.shuffleEnabled !== undefined) shuffleEnabled = next.shuffleEnabled;
		if (next.shuffleOrder) shuffleOrder = next.shuffleOrder;
		syncFadeContext();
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
		setQueue({
			queue: stampSharedList(items),
			currentIndex: index,
			shuffleEnabled: false,
			shuffleOrder: []
		});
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
		setPlaying(playing: boolean) {
			playbackState = playing ? 'playing' : 'paused';
		},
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

	const preloader = createPreloader({
		isCurrent,
		getGeneration: () => recovery.generation,
		getCurrentSource: () => currentSource,
		getQueue: () => queue,
		getCurrentIndex: () => currentIndex,
		getDuration: () => duration,
		getProgress: () => progress,
		getVolume: () => volume,
		getUpcoming: () => order.upcoming,
		pickEnd: (cb) => order.pick('end', cb),
		unplayableReasonFor,
		readConversion,
		sharedPasses: () => sharing.queue?.passes(),
		levels,
		transition
	});

	$effect.root(() => {
		$effect(() => {
			// A queue edit, a source switch or the rating floor changed what plays next.
			const next = order.upcoming;
			untrack(() => preloader.onUpcomingChanged(next));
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

	function syncMono(channels: number | null | undefined): void {
		const isMono = channels === 1;
		playbackTelemetry.setMonoSource(isMono);
		tryGetAudioEngine()?.setMonoBypass(isMono);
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
		preloader.reset();
		currentSource = null;
		nowPlaying = null;
		playbackState = 'idle';
		isSeekable = true;
		isPlayerVisible = false;
		progress = 0;
		duration = 0;
		setQueue({ queue: [], currentIndex: 0, shuffleEnabled: false, shuffleOrder: [] });
		recoveryCtrl.cancelSkip();
		serverWait.over();
		recovery.phase = 'idle';
		recovery.transcoded = false;
		recovery.failed = [];
		unplayable = {};
		converting = false;
		floorStopped = false;
		listenerPaused = false;
		syncMono(null);
		playbackTelemetry.reset();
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
			playbackTelemetry.setTranscodeBitrates(answer.bitrates ?? null);
		} catch {
			conversion = null;
			playbackTelemetry.setTranscodeBitrates(null);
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
		playbackTelemetry.setTranscodeFormat(built.format);
	}

	function handleTrackError(gen: number, reported?: { code: string; message: string }): void {
		recoveryCtrl.handleTrackError(gen, reported, {
			getCurrentIndex: () => currentIndex,
			getQueue: () => queue,
			setQueue: (next) => (queue = next),
			getNowPlaying: () => nowPlaying,
			getConversion: () => conversion,
			getListenerPaused: () => listenerPaused,
			setListenerPaused: (paused) => (listenerPaused = paused),
			setPlaybackState: (state) => (playbackState = state),
			markUnplayable: (key, reason) => (unplayable = { ...unplayable, [key]: reason }),
			serverWait,
			sharing,
			nextStep: () => order.next(),
			enterLap,
			loadQueueItem: (index, kind) => void loadQueueItem(index, kind),
			applyResetState
		});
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
		const pausesAtStart = pauseRevision;
		const focusAtStart = audioFocus.claimSeq;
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
			recovery.restored = false;
			if (pauseRevision === pausesAtStart && audioFocus.claimSeq === focusAtStart) {
				listenerPaused = false;
			} else {
				listenerPaused = true;
			}
			progress = at;
			duration = 0;
			playbackTelemetry.clearTrack();
		}
		// Any other load is of the same track: it picks up where the listener was.
		landAt = progress;
		const read = levels.read(item);
		const level = levels.forPlay(playId, item, prevItem, read);
		currentIndex = index;
		playbackState = 'loading';
		if (recovery.directFailed || needsConversion(item)) {
			const state = await readConversion();
			if (!isCurrent(gen)) return;
			if (state === 'off' || state === 'unavailable') {
				converting = false;
				playbackTelemetry.setTranscodeFormat(null);
				nowPlaying = buildNowPlayingMetadata(item);
				syncMono(nowPlaying.audioChannels);
				handleTrackError(gen, { code: NOT_CONVERTING, message: state });
				return;
			}
		}
		const deck = transition.waitForDeck(kind === 'rejoin');
		if (deck) {
			await deck;
			if (!isCurrent(gen)) return;
		}
		let built: BuiltSource;
		try {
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
		syncMono(nowPlaying.audioChannels);
		syncFadeContext();
		if (item.duration && item.duration > 0) playbackTelemetry.setDuration(item.duration);
		if (kind !== 'resume') persist();
		transition.follow({ source, item, transcoded: built.format !== null });
		void read.then((loudness) => {
			if (!isCurrent(gen)) return;
			const edges = edgesOf(loudness);
			transition.timed(source, edges);
			playbackTelemetry.setLoudness(loudness, edges);
		});
		subscribeToSource(source, gen);
		source.setVolume(volume);
		try {
			const loadPromise = source.load({
				trackSourceId: item.trackSourceId,
				url: built.url,
				format: item.format
			});
			loadPromise.catch(() => {});
			if (kind !== 'rejoin') session.begin(sessionKeyFor(item));
			const decision = await level;
			if (!isLive(gen)) return;
			levels.set(source, decision);
			playbackTelemetry.setReplayGain(levels.started(playId, source));
			const deferredPlay = item.sourceType === 'youtube' || item.sourceType === 'preview';
			if (!deferredPlay && !listenerPaused) {
				audioFocus.interrupt();
				source.play();
			}
			await loadPromise;
			if (!isLive(gen)) return;
			const spot = landAt ?? built.start;
			landAt = null;
			if (spot !== built.start) source.seekTo(spot);
			progress = spot;
			if (listenerPaused) playbackState = 'paused';
			else if (deferredPlay) {
				audioFocus.interrupt();
				source.play();
			}
		} catch (e) {
			handleTrackError(
				gen,
				e instanceof Error ? { code: 'LOAD_ERROR', message: e.message } : undefined
			);
		}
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
		syncMono(nowPlaying.audioChannels);
		syncFadeContext();
		playbackState = 'playing';
		progress = 0;
		duration = next.source.getDuration();
		playbackTelemetry.setDuration(duration || next.item.duration || 0);
		playbackTelemetry.setLoudness(next.loudness ?? null, next.edges ?? null);
		newPlay('finished', outgoingProgress);
		playbackTelemetry.setReplayGain(levels.started(playId, next.source));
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
		subscribePlaybackSource(source, gen, {
			isCurrent,
			getPlaybackState: () => playbackState,
			setPlaybackState: (state) => (playbackState = state),
			getListenerPaused: () => listenerPaused,
			setListenerPaused: (paused) => (listenerPaused = paused),
			setUnheard: (next) => (unheard = next),
			setFloorStopped: (stopped) => (floorStopped = stopped),
			clearRestoredAndFailed: () => {
				recovery.restored = false;
				recovery.failed = [];
			},
			getProgress: () => progress,
			setProgressIfLanded: (t) => {
				if (landAt === null) progress = t;
			},
			setDuration: (d) => {
				duration = d;
				playbackTelemetry.setDuration(d);
			},
			getVolume: () => volume,
			getCurrentItem: () => queue[currentIndex],
			getLastPersistTime: () => lastPersistTime,
			setLastPersistTime: (ts) => (lastPersistTime = ts),
			persist,
			noteHeard: recoveryCtrl.noteHeard,
			onPreloadProgress: preloader.onProgress,
			serverWait,
			session,
			transition,
			pickEnd: (cb) => order.pick('end', cb),
			advance,
			hasSharedQueue: () => sharing.queue !== null,
			applyResetState,
			handleTrackError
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
		const gen = beginLoad('idle');
		transition.reset();
		currentSource = null;
		newPlay(playEndFrom(playbackState, 'stopped'), outgoingProgress);
		applyBuilt({ format: null, seekable: true });
		isPlayerVisible = true;
		recovery.failed = [];
		nowPlaying = shown;
		syncMono(shown.audioChannels);
		syncFadeContext();
		progress = seconds;
		duration = queue[currentIndex]?.duration ?? 0;
		playbackTelemetry.clearTrack();
		playbackTelemetry.setDuration(duration);
		playbackState = 'paused';
		listenerPaused = recovery.restored = true;
		const heldItem = queue[currentIndex];
		if (heldItem) {
			void levels.read(heldItem).then((loudness) => {
				if (!isCurrent(gen) || !loudness) return;
				playbackTelemetry.setLoudness(loudness, edgesOf(loudness));
			});
		}
	}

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
			const remote = sharing.queue?.remoteOutput;
			if (remote) return remote.muted ? 0 : remote.volume;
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
			playbackTelemetry.clearTrack();
			currentSource = source;
			transition.follow({ source, item: null, transcoded: false });
			nowPlaying = metadata;
			syncMono(metadata.audioChannels);
			playbackState = 'loading';
			isPlayerVisible = true;
			setQueue({ queue: [], currentIndex: 0, shuffleOrder: [] });
			subscribeToSource(source, gen);
			source.setVolume(volume);
			persist();
			return true;
		},

		playQueue,

		nextTrack: sharing.choosing(() => {
			if (sharing.queue?.next?.()) return;
			order.pick('next', ({ step }) => {
				if (step !== null) advance(step);
			});
		}),

		previousTrack: sharing.choosing(() => {
			if (sharing.queue?.previous?.()) return;
			order.pick('previous', ({ step }) => {
				if (step !== null) void loadQueueItem(step.index);
			});
		}),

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

		jumpToTrack(index: number): void {
			if (sharing.queue) {
				sharing.queue.jumpTrack?.(index);
				return;
			}
			if (index >= 0 && index < queue.length) void loadQueueItem(index);
		},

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
		seekTo: sharing.choosing((seconds: number) => {
			if (sharing.queue?.seek?.(seconds)) return;
			jump(seconds);
		}),
		setVolume(level: number): void {
			if (!Number.isFinite(level)) return;
			const clamped = Math.max(0, Math.min(100, level));
			if (sharing.queue?.setVolume?.(clamped)) return;
			if (clamped) unmutedVolume = clamped;
			volume = clamped;
			currentSource?.setVolume(clamped);
			transition.setVolume(clamped);
			storeVolume(clamped);
		},
		toggleMute(): void {
			if (sharing.queue?.toggleMute?.()) return;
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
			hold(buildNowPlayingMetadata(resume.currentItem), resume.progress);
			if (queue.some(needsConversion)) void readConversion();
		})
	};
}

export const playerStore = createPlayerStore();
