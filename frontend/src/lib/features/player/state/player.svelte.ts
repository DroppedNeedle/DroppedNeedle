import type {
	PlaybackSource,
	PlaybackState,
	NowPlaying,
	PlayEnd,
	QueueItem,
	SourceType
} from '$lib/features/player/playback/types';
import { untrack } from 'svelte';
import { createPlaybackSource } from '$lib/features/player/playback/createSource';
import {
	createPlaybackSession,
	sessionKeyFor
} from '$lib/features/player/playback/playbackSession';
import { streamUrlFor } from '$lib/features/player/playback/streamUrl';
import {
	browserPlays,
	transcodeTarget,
	type TranscodeFormat
} from '$lib/features/player/playback/transcodeTarget';
import {
	NativeAudioSource,
	STREAM_REFUSED,
	UNPLAYABLE_ERROR
} from '$lib/features/player/playback/NativeAudioSource';
import { createTransition, type Preload } from '$lib/features/player/playback/transition';
import { edgesOf } from '$lib/features/player/playback/fadeWindow';
import { playEndFrom } from '$lib/features/player/playback/playEnd';
import { crossfade } from './crossfade.svelte';
import {
	REFUSAL_SAYS,
	askWhyRefused,
	isSaidRefusal
} from '$lib/features/player/playback/streamRefusal';
import {
	getPlaybackConversionQueryOptions,
	type Conversion
} from '$lib/features/player/queries/conversion';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { withBasePath } from '$lib/utils/basePath';
import { goto } from '$app/navigation';
import { toastStore } from '$lib/stores/toast';
import { radioSession } from '$lib/features/player/state/radioSession.svelte';
import {
	jamItemId,
	jamQueue,
	jamQueueCalls,
	jamSession,
	type JamView
} from '$lib/features/player/state/jamSession.svelte';
import {
	getStoredVolume,
	storeVolume,
	storeSessionData,
	stampOrigin,
	dealLap,
	stampSingleOrigin,
	showQueueMutationToast,
	type StoredSession
} from './playerUtils';
import {
	nextStep,
	previousStep,
	upcomingIndexes,
	type Step,
	computeNextAlbumIndex,
	computePreviousAlbumIndex,
	queueHasAlbums,
	performCleanup
} from './playerQueueOps';
import { buildNowPlayingMetadata } from './playerSourceResolver';
import { libraryTrackId, skipByRating, skippedRating } from './skipByRating.svelte';
import { repeat, type RepeatMode } from './repeat.svelte';
import {
	cachedTrackRatings,
	readTrackRatings,
	warmTrackRatings,
	type TrackRatings
} from '$lib/features/library/queries/ratings.svelte';
import { resumeAudioEngine, tryGetAudioEngine } from '$lib/features/player/playback/audioElement';
import { inAlbumOrder, levelFor } from '$lib/features/player/playback/levelling';
import {
	getTrackLoudnessQueryOptions,
	type TrackLoudness
} from '$lib/features/player/queries/loudness';
import { registerUserSessionReset } from '$lib/utils/userSessionCleanup';
import {
	persistSession as doPersistSession,
	restoreSessionData,
	buildResumeState
} from './playerSessionManager';
import {
	addItemToQueue,
	addMultipleItems,
	insertPlayNext,
	insertMultipleNext,
	removeAtIndex,
	performReorder,
	performShuffleReorder,
	clearQueueKeepCurrent
} from './playerQueueMethods';
import {
	buildPlayQueueState,
	computeToggleShuffle,
	changeItemSource,
	updateItemByPlaylistTrackId
} from './playerPlaybackMethods';

export { REPEAT_LABELS } from './repeat.svelte';

const MAX_CONSECUTIVE_ERRORS = 3;
const PREVIEW_FADE_S = 2;
const ERROR_SKIP_DELAY_MS = 2000;
const MAX_HISTORY_LENGTH = 3;
const SESSION_PERSIST_INTERVAL_MS = 5000;
const SESSION_REPORT_INTERVAL_MS = 10_000;
/** How far a listening member's device may stray from the host's before it moves, in seconds. */
const FOLLOW_SLACK_S = 1;
const MAX_SESSION_REPORT_FAILURES = 3;
const REARM_AFTER_PLAYED_S = 30;
// Progress arrives a few times a second; a bigger jump is a seek, not listening.
const MAX_PROGRESS_STEP_S = 5;
// How long a pick waits for the queue's ratings before it plays on without them.
const RATINGS_WAIT_MS = 5000;
// The next track loads this long before the current one ends, or this long
// before a crossfade that starts earlier.
const PRELOAD_LEAD_S = 30;
// A song loaded now waits this long for its loudness, a song loaded ahead
// this long, else it plays unlevelled.
const LOUDNESS_WAIT_MS = 1000;
const PRELOAD_LOUDNESS_WAIT_MS = 5000;
// How fast a switch of "Even out volume" moves the songs heard now.
const LEVEL_RAMP_S = 0.25;

const delay = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));
const PRELOAD_BEFORE_FADE_S = 15;
// Sought back this far past the preload's time, the preload is dropped.
const PRELOAD_RELEASE_S = 15;

/**
 * How the current item is recovering. A failed item is reloaded once (as a transcode when the
 * browser could not read it, and not at all when it already was one), then moved to another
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
 */
type RecoveryPhase = 'idle' | 'loading' | 'retrying' | 'fallingBack' | 'failed';
// A rejoin loads the same track again after the browser refused it at a join:
// not a failure, so it spends no recovery step and keeps what recovery knows.
type LoadKind = 'fresh' | 'retry' | 'fallback' | 'rejoin';

interface Recovery {
	phase: RecoveryPhase;
	/** Bumped by every load: a callback from an older load is ignored. */
	generation: number;
	/** The tracks that failed in a row and why; its length is the error count. */
	failed: { track: string; why: string }[];
	/** The current load asked the server for a transcode. */
	transcoded: boolean;
	/** The browser could not read this track's original, so its reloads stay transcodes. */
	directFailed: boolean;
	/** The item moved to another source once already. */
	fellBack: boolean;
	/** Seconds heard since the last load, counted from the player's own progress. */
	heard: number;
	lastPosition: number;
	skipTimer: ReturnType<typeof setTimeout> | null;
}

const LOAD_PHASE: Record<LoadKind, RecoveryPhase> = {
	fresh: 'loading',
	retry: 'retrying',
	fallback: 'fallingBack',
	rejoin: 'loading'
};

/** Why a track cannot play here: the note the player shows and the queue marks it with. */
export type UnplayableReason = 'converting_off' | 'cannot_convert' | 'conversion_failed';

// The load error for a track the server would not convert; its message is the Conversion.
const NOT_CONVERTING = 'NOT_CONVERTING';

const CONNECT_APPS_SETTINGS = '/settings?tab=connect-apps';

function withinTime<T>(promise: Promise<T>, ms: number): Promise<T> {
	let timer: ReturnType<typeof setTimeout> | undefined;
	const late = new Promise<never>((_, reject) => {
		timer = setTimeout(() => reject(new Error('timed out')), ms);
	});
	return Promise.race([promise, late]).finally(() => clearTimeout(timer));
}

/** A track's source as built, before any of it is the player's. */
interface BuiltSource {
	source: PlaybackSource;
	url: string | undefined;
	format: TranscodeFormat | null;
	seekable: boolean;
}

function itemKey(item: QueueItem): string {
	return `${item.sourceType}:${item.trackSourceId}`;
}

/** The format as a person reads it: `ALAC`, or "this format" when nobody named it. */
export function formatLabel(format: string | undefined): string {
	return format ? format.toUpperCase() : 'this format';
}

function createPlayerStore() {
	let currentSource = $state<PlaybackSource | null>(null);
	let nowPlaying = $state<NowPlaying | null>(null);
	let playbackState = $state<PlaybackState>('idle');
	let isSeekable = $state(true);
	let volume = $state(getStoredVolume());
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
	// A failed ratings read was told once; the next good read clears it.
	let ratingsReadFailed = false;
	// Bumped by every new play of a track (a fresh load or a move to the next),
	// so the same song twice in a row counts twice.
	let playId = $state(0);
	// Why the last play ended, set wherever one ends; the scrobble manager
	// reads it when it sees that play go.
	let playEnd: PlayEnd = 'stopped';
	// The load whose next track was asked for, so each play preloads once;
	// null lets the next position ask again.
	let preloadFor: number | null = null;
	// The listener paused this song and has not played it since: a reload
	// after a failure waits for them to press play.
	let listenerPaused = false;
	// Each deck's level with "Even out volume" on, as set when its song loaded,
	// and the level of the song playing, by its play, which a reload keeps.
	const deckLevels: number[] = [];
	let currentLevel: { playId: number; factor: number } | null = null;
	const recovery: Recovery = {
		phase: 'idle',
		generation: 0,
		failed: [],
		transcoded: false,
		directFailed: false,
		fellBack: false,
		heard: 0,
		lastPosition: 0,
		skipTimer: null
	};
	let lastPersistTime = 0;
	// A repeating shuffled queue's next lap, dealt once for the queue's length
	// and last track, so what plays next holds still until the lap starts.
	let lap: { key: string; order: number[] } | null = null;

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
		floorStopped = false;
		preloadFor = null;
		return ++recovery.generation;
	}

	function isCurrent(gen: number): boolean {
		return gen === recovery.generation;
	}

	// A station never runs out, so Repeat waits while one plays.
	const repeatMode = $derived<RepeatMode>(radioSession.active ? 'off' : repeat.mode);
	const isPlaying = $derived(playbackState === 'playing');
	const isBuffering = $derived(playbackState === 'buffering' || playbackState === 'loading');
	const hasQueue = $derived(queue.length > 0);
	// The library tracks the rating floor judges; none while it is off.
	const floorTrackIds = $derived(
		skipByRating.on ? queue.map(libraryTrackId).filter((id): id is string => id !== null) : []
	);
	// What the cache holds of their ratings, followed as it changes.
	const cachedRatings = $derived(
		floorTrackIds.length > 0 ? cachedTrackRatings(floorTrackIds) : null
	);
	const hasNext = $derived(getNextStep() !== null);
	// The track that plays when this one ends, by what the cache holds of the ratings.
	const upcoming = $derived.by(() => {
		const step = getEndStep();
		return step === null ? null : (queue[step.index] ?? null);
	});
	const hasPrevious = $derived(getPreviousStep() !== null);
	const upcomingLength = $derived.by(() => {
		const indexes = upcomingIndexes(
			queue.length,
			currentIndex,
			shuffleEnabled,
			shuffleOrder,
			nextLap()
		);
		return cachedRatings === null ? indexes.length : indexes.filter(plays(cachedRatings)).length;
	});
	const currentQueueItem = $derived(queue.length > 0 ? queue[currentIndex] : null);
	const queueLength = $derived(queue.length);
	// Album-skip is disabled under shuffle, which has no album boundaries.
	const hasAlbumsInQueue = $derived(queueHasAlbums(queue));
	const hasNextAlbum = $derived(
		!shuffleEnabled && hasAlbumsInQueue && computeNextAlbumIndex(queue, currentIndex) !== null
	);
	const hasPreviousAlbum = $derived(
		!shuffleEnabled && hasAlbumsInQueue && computePreviousAlbumIndex(queue, currentIndex) !== null
	);
	const currentTrackNumber = $derived(
		shuffleEnabled && shuffleOrder.length > 0
			? shuffleOrder.indexOf(currentIndex) + 1 || currentIndex + 1
			: currentIndex + 1
	);

	const session = createPlaybackSession({
		intervalMs: SESSION_REPORT_INTERVAL_MS,
		maxFailures: MAX_SESSION_REPORT_FAILURES,
		position: () => ({ seconds: progress, isPaused: playbackState !== 'playing' }),
		duration: () => duration
	});

	const transition = createTransition({ handover, refused });

	$effect.root(() => {
		$effect(() => {
			// Reads only what no lookup holds, again after the cache lets one go.
			if (cachedRatings !== null) warmTrackRatings(floorTrackIds);
		});
		$effect(() => {
			// A queue edit, a source switch or the rating floor changed what plays next.
			const next = upcoming;
			untrack(() => {
				if (transition.preload?.item === next) return;
				transition.drop();
				preloadFor = null;
			});
		});
	});

	/** The song after the one at `index`, in play order. */
	function nextAfter(index: number): QueueItem | null {
		const next = nextStep(
			index,
			queue.length,
			shuffleEnabled,
			shuffleOrder,
			nextLap(),
			plays(cachedRatings)
		);
		return next === null ? null : (queue[next.index] ?? null);
	}

	/**
	 * A library song's loudness; null for any other, or when it cannot be read.
	 * With no engine nothing is levelled or faded, so nothing is read.
	 */
	async function readLoudness(item: QueueItem): Promise<TrackLoudness | null> {
		if (!tryGetAudioEngine() || item.sourceType !== 'local' || !item.trackSourceId) return null;
		try {
			return await queryClient.fetchQuery(getTrackLoudnessQueryOptions(item.trackSourceId));
		} catch (e) {
			console.warn('A track plays unlevelled: its loudness could not be read', e);
			return null;
		}
	}

	/**
	 * The level `item` plays at, between `previous` (played before it) and what
	 * follows it, from its loudness `read` when that answers before `wait`, with
	 * that answer (null when none came).
	 */
	async function levelOf(
		item: QueueItem,
		previous: QueueItem | null,
		index: number,
		read: Promise<TrackLoudness | null>,
		wait?: Promise<void>
	): Promise<{ factor: number; loudness: TrackLoudness | null }> {
		const loudness = await (wait ? Promise.race([read, wait.then(() => null)]) : read);
		const factor = levelFor(item, loudness, inAlbumOrder(previous, item, nextAfter(index)));
		return { factor, loudness };
	}

	/** Sets a deck's level before its song plays, or ramps it while it plays. */
	function levelDeck(source: PlaybackSource, factor: number, rampSeconds = 0): void {
		if (!(source instanceof NativeAudioSource)) return;
		const deck = source.lease.deck;
		deckLevels[deck] = factor;
		tryGetAudioEngine()?.setLevel(deck, crossfade.evenOutVolume ? factor : 1, rampSeconds);
	}

	/** Whether the queue item at an index plays under the floor, given these ratings. */
	function plays(ratings: TrackRatings | null): (index: number) => boolean {
		const floor = skipByRating.floor;
		return (index) => skippedRating(floor, ratings, queue[index]) === null;
	}

	/**
	 * The order the queue plays in again once it runs out, or null when it
	 * stops at its end. A shuffled queue deals a fresh order for each lap.
	 */
	function nextLap(): number[] | null {
		if (repeatMode !== 'queue' || queue.length === 0) return null;
		if (!shuffleEnabled) return Array.from({ length: queue.length }, (_, i) => i);
		const last = shuffleOrder.at(-1);
		const key = `${queue.length}:${last}`;
		if (lap?.key !== key) lap = { key, order: dealLap(queue.length, last) };
		return lap.order;
	}

	// Next and previous pass over the tracks the rating floor skips, by the
	// ratings given, else by what the cache holds.
	function getNextStep(ratings: TrackRatings | null = cachedRatings): Step | null {
		return nextStep(
			currentIndex,
			queue.length,
			shuffleEnabled,
			shuffleOrder,
			nextLap(),
			plays(ratings)
		);
	}
	function getPreviousStep(ratings: TrackRatings | null = cachedRatings): Step | null {
		return previousStep(
			currentIndex,
			queue.length,
			shuffleEnabled,
			shuffleOrder,
			repeatMode === 'queue',
			plays(ratings)
		);
	}
	/** What plays when the current track ends by itself: itself again under "Repeat: this track". */
	function getEndStep(ratings: TrackRatings | null = cachedRatings): Step | null {
		if (repeatMode === 'one' && queue[currentIndex]) return { index: currentIndex, lap: null };
		return getNextStep(ratings);
	}

	/** A step past the end of a shuffled queue starts its next lap's order. */
	function enterLap(step: Step): void {
		if (!step.lap || !shuffleEnabled || step.lap.length !== queue.length) return;
		shuffleOrder = [...step.lap];
		lap = null;
	}

	/**
	 * The queue's ratings for a pick, waiting for a read the cache lacks. A
	 * read that fails or is slow lets everything play, with one note.
	 */
	async function ratingsForPick(): Promise<TrackRatings | null> {
		if (floorTrackIds.length === 0) return null;
		try {
			const ratings = await withinTime(readTrackRatings(floorTrackIds), RATINGS_WAIT_MS);
			ratingsReadFailed = false;
			return ratings;
		} catch {
			if (!ratingsReadFailed) {
				toastStore.notify("Couldn't read your ratings, so nothing was skipped.", 'warning');
			}
			ratingsReadFailed = true;
			return null;
		}
	}

	interface Pick {
		step: Step | null;
		/** Tracks are left that the floor passes over. */
		floorStopped: boolean;
	}

	/**
	 * Hands `use` the next or previous track, or the one that follows the
	 * current one's end: at once while the floor is off, else once the
	 * ratings are read, and never when another track loaded meanwhile.
	 */
	function pick(move: 'next' | 'previous' | 'end', use: (picked: Pick) => void): void {
		const find = { next: getNextStep, previous: getPreviousStep, end: getEndStep }[move];
		const any = find(null);
		if (any === null || floorTrackIds.length === 0) {
			use({ step: any, floorStopped: false });
			return;
		}
		const gen = recovery.generation;
		void ratingsForPick().then((ratings) => {
			if (!isCurrent(gen)) return;
			const step = find(ratings);
			use({ step, floorStopped: step === null });
		});
	}

	// A repeating queue keeps what it played, to come back to it.
	function tidy(): void {
		if (repeatMode !== 'queue') {
			const c = performCleanup(
				queue,
				currentIndex,
				shuffleEnabled,
				shuffleOrder,
				MAX_HISTORY_LENGTH
			);
			queue = c.newQueue;
			currentIndex = c.newIndex;
			shuffleOrder = c.newShuffleOrder;
		}
		persist();
	}

	/** Plays the track a forward step lands on. */
	function advance(step: Step): void {
		enterLap(step);
		void loadQueueItem(step.index).then(tidy);
	}
	function persist(): void {
		doPersistSession(nowPlaying, queue, currentIndex, progress, shuffleEnabled, shuffleOrder);
	}

	/**
	 * Shows a Jam's queued songs as the queue, with shuffle off: the Jam's
	 * order is everyone's. The host's device carries on with the song it
	 * plays while that song is still in the Jam, and moves on to the song
	 * after it when it left. A member's device, and a host's that is not
	 * playing, waits on the Jam's song without playing it.
	 */
	function mirrorJam(view: JamView): void {
		const items = jamQueue(view, queue);
		shuffleEnabled = false;
		shuffleOrder = [];
		if (items.length === 0) {
			void session.end(progress);
			recovery.generation++;
			applyResetState();
			return;
		}
		const remote = !view.you_host && !jamSession.listening;
		const current = currentSource ? queue[currentIndex] : undefined;
		let kept = current
			? items.findIndex((item) => item.playlistTrackId === current.playlistTrackId)
			: -1;
		const named = items.findIndex((item) => jamItemId(item) === view.playing_item_id);
		// A queue that just became a Jam: the song it plays is the Jam's song playing.
		if (!remote && current && kept < 0 && items[named]?.trackSourceId === current.trackSourceId) {
			items[named] = { ...current, playlistTrackId: items[named].playlistTrackId };
			kept = named;
		}
		if (!remote && kept >= 0) {
			queue = items;
			currentIndex = kept;
			persist();
			return;
		}
		const last = items.length - 1;
		if (!remote && currentSource) {
			queue = items;
			void loadQueueItem(Math.min(currentIndex, last));
			return;
		}
		const index = named >= 0 ? named : 0;
		if (currentSource) {
			currentSource.pause();
			void session.end(progress);
		}
		transition.reset();
		currentSource = null;
		queue = items;
		currentIndex = index;
		nowPlaying = buildNowPlayingMetadata(items[index]);
		playbackState = 'paused';
		listenerPaused = true;
		isPlayerVisible = true;
		progress = 0;
		duration = items[index].duration ?? 0;
		persist();
	}

	/** Sends a queue change to the Jam and shows the Jam it answers. */
	function toJam(call: Promise<JamView | null>, then?: () => void): void {
		void call.then((view) => {
			if (!view) return;
			mirrorJam(view);
			then?.();
		});
	}

	/**
	 * A member's player plays nothing while the host's device plays the Jam.
	 * A member the host lets steer sends `action` to the host's device.
	 */
	function hostPlays(action?: Parameters<typeof jamQueueCalls.control>): boolean {
		if (!jamSession.remote) return false;
		if (action && jamSession.steers) void jamQueueCalls.control(...action);
		else toastStore.notify("The host's device plays this Jam", 'info');
		return true;
	}

	function applyResetState(): void {
		playEnd = playEndFrom(playbackState, 'stopped');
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
		queue = [];
		currentIndex = 0;
		shuffleOrder = [];
		shuffleEnabled = false;
		cancelSkip();
		recovery.phase = 'idle';
		recovery.failed = [];
		unplayable = {};
		converting = false;
		floorStopped = false;
		listenerPaused = false;
		session.clear();
		// Through the session manager, so a closed queue never saves.
		persist();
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

	/** The browser cannot play this item's original, so it plays only as a conversion. */
	function needsConversion(item: QueueItem): boolean {
		return item.sourceType !== 'youtube' && !browserPlays(item.format);
	}

	/**
	 * Why this item cannot play here, or null: it failed already, or the browser
	 * cannot play its format, the server is not converting and no other source has it.
	 */
	function unplayableReasonFor(item: QueueItem): UnplayableReason | null {
		const known = unplayable[itemKey(item)];
		if (known) return known;
		if (!needsConversion(item) || nextFallbackSource(item)) return null;
		if (conversion === 'off') return 'converting_off';
		if (conversion === 'unavailable') return 'cannot_convert';
		return null;
	}

	/**
	 * Builds the source for an item on a free deck, touching none of the
	 * player's state: the load that plays it applies what it says.
	 */
	function buildSource(item: QueueItem, directFailed: boolean): BuiltSource {
		const format =
			item.sourceType === 'youtube' ? null : transcodeTarget(item.format, directFailed);
		const url = streamUrlFor(item, format ? { format } : undefined);
		if (item.sourceType === 'youtube') {
			return { source: createPlaybackSource('youtube'), url, format: null, seekable: true };
		}
		const sourceType = item.sourceType;
		const source = createPlaybackSource(item.sourceType, {
			url: url!,
			seekable: true,
			whyRefused: async (failed) => {
				const why = await askWhyRefused(failed, sourceType !== 'local');
				// Converting stopped since it was read: whether it is off or cannot is read again.
				if (why === 'not_converting') await readConversion(true);
				return why;
			},
			transcode: format
				? {
						duration: item.duration ?? 0,
						urlAt: (seconds) =>
							streamUrlFor(
								{ sourceType, trackSourceId: item.trackSourceId },
								{ format, start_seconds: seconds }
							)
					}
				: undefined
		});
		return { source, url, format, seekable: source.isSeekable?.() ?? true };
	}

	/** What a built source says about the current track becomes the player's. */
	function applyBuilt(built: { format: TranscodeFormat | null; seekable: boolean }): void {
		isSeekable = built.seekable;
		recovery.transcoded = built.format !== null;
		converting = built.format !== null;
	}

	async function loadQueueItem(index: number, kind: LoadKind = 'fresh'): Promise<void> {
		const item = queue[index];
		if (!item) return;
		const gen = beginLoad(LOAD_PHASE[kind]);
		if (kind === 'fresh' || kind === 'fallback') recovery.directFailed = false;
		if (kind === 'fresh') recovery.fellBack = false;
		if (kind === 'fallback') recovery.fellBack = true;
		const prevProgress = progress,
			prevItem = currentSource ? (queue[currentIndex] ?? null) : null;
		// A reload of the same track picks up where the listener was.
		const resumeAt = kind === 'fresh' ? 0 : prevProgress;
		if (kind === 'fresh') listenerPaused = false;
		const stayPaused = (kind === 'retry' || kind === 'fallback') && listenerPaused;
		transition.reset();
		currentSource = null;
		if (kind === 'fresh') {
			playEnd = playEndFrom(playbackState, 'skipped');
			playId++;
		}
		// A reload of the song playing (a retry, another source) keeps the level it
		// started at; a new play waits for its loudness beside the stream, for a
		// moment. Its sound edges are taken whenever the loudness answers.
		const read = readLoudness(item);
		const level =
			kind !== 'fresh' && currentLevel?.playId === playId
				? Promise.resolve(currentLevel.factor)
				: levelOf(item, prevItem, index, read, delay(LOUDNESS_WAIT_MS)).then((l) => l.factor);
		currentIndex = index;
		playbackState = 'loading';
		progress = 0;
		duration = 0;
		if (prevItem) {
			await session.end(prevProgress);
		} else {
			session.clear();
		}
		if (!isCurrent(gen)) return;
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
			built = buildSource(item, recovery.directFailed);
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
		nowPlaying = buildNowPlayingMetadata(queue[index] ?? item);
		persist();
		transition.follow({ source, item: queue[index] ?? item, transcoded: built.format !== null });
		void read.then((loudness) => transition.timed(source, edgesOf(loudness)));
		subscribeToSource(source, gen);
		source.setVolume(volume);
		try {
			const activeItem = queue[index] ?? item;
			const loadPromise = source.load({
				trackSourceId: activeItem.trackSourceId,
				url: built.url,
				format: activeItem.format
			});
			// A failure while the level is awaited is heard below, not as unhandled.
			loadPromise.catch(() => {});
			void session.begin(sessionKeyFor(activeItem));
			// The level is in place before anything is heard, and stays for the song.
			const factor = await level;
			if (!isCurrent(gen)) return;
			currentLevel = { playId, factor };
			levelDeck(source, factor);
			if (activeItem.sourceType !== 'youtube' && !stayPaused) {
				source.play();
			}
			await loadPromise;
			if (isCurrent(gen) && resumeAt > 0) {
				source.seekTo(resumeAt);
				progress = resumeAt;
			}
			if (isCurrent(gen) && stayPaused) {
				playbackState = 'paused';
			} else if (isCurrent(gen) && activeItem.sourceType === 'youtube') {
				source.play();
			}
		} catch (e) {
			handleTrackError(
				gen,
				e instanceof Error ? { code: 'LOAD_ERROR', message: e.message } : undefined
			);
		}
	}

	function nextFallbackSource(item: QueueItem): SourceType | null {
		const alternates = (item.availableSources ?? []).filter(
			(s) => s !== item.sourceType && item.sourceIds?.[s]
		);
		return alternates[0] ?? null;
	}

	function handleTrackError(gen: number, reported?: { code: string; message: string }): void {
		// A failed load reports twice, through the source and through its promise.
		if (!isCurrent(gen) || recovery.phase === 'failed') return;
		// A conversion the server refused fails as one it was found not making before the load.
		const error =
			reported?.code === STREAM_REFUSED && reported.message === 'not_converting'
				? { code: NOT_CONVERTING, message: conversion === 'off' ? 'off' : 'unavailable' }
				: reported;
		const index = currentIndex;
		const item = queue[index];
		const trackName = nowPlaying?.trackName ?? item?.trackName ?? 'Unknown track';
		const { phase, transcoded } = recovery;
		const undecodable = error?.code === UNPLAYABLE_ERROR;
		const notConverting = error?.code === NOT_CONVERTING;
		const refusal =
			error?.code === STREAM_REFUSED && isSaidRefusal(error.message) ? error.message : null;
		const fileBroke = undecodable && recovery.heard >= REARM_AFTER_PLAYED_S;
		// A first failure may be transient: reload once. A transcode that failed is
		// not one to repeat, and an original the browser could not read becomes one,
		// on the source it moved to as well.
		const reload = phase === 'loading' || (phase === 'fallingBack' && undecodable);
		if (item && reload && !transcoded && !fileBroke && !notConverting) {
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
		cancelSkip();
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
		if (item && reason) unplayable = { ...unplayable, [itemKey(item)]: reason };
		const why = notConverting
			? `this browser can't play ${formatLabel(item?.format)}`
			: refusal
				? REFUSAL_SAYS[refusal]
				: "can't play it";
		recovery.failed.push({ track: trackName, why });
		if (recovery.failed.length >= MAX_CONSECUTIVE_ERRORS) {
			const named = recovery.failed.map((failure) => `"${failure.track}"`).join(', ');
			const shared = recovery.failed.every((failure) => failure.why === why);
			toastStore.notify(
				!shared
					? "Stopped after three tracks in a row couldn't play"
					: refusal
						? `Stopped: ${why}`
						: `Stopped: can't play ${named}`,
				'error'
			);
			applyResetState();
			return;
		}
		// An admin can turn transcoding on; the note says where.
		const action =
			reason === 'converting_off' && authStore.isAdmin
				? {
						label: 'Turn on transcoding',
						run: () => goto(withBasePath(CONNECT_APPS_SETTINGS))
					}
				: undefined;
		const say = (message: string, type: 'warning' | 'error') =>
			action ? toastStore.show({ message, type, action }) : toastStore.notify(message, type);
		const next = getNextStep();
		if (next !== null) {
			say(`Skipped "${trackName}": ${why}`, 'warning');
			recovery.skipTimer = setTimeout(() => {
				recovery.skipTimer = null;
				if (!isCurrent(gen)) return;
				enterLap(next);
				void loadQueueItem(next.index);
			}, ERROR_SKIP_DELAY_MS);
		} else {
			say(
				notConverting || refusal
					? `Can't play "${trackName}": ${why}`
					: `Can't play "${trackName}"`,
				'error'
			);
		}
	}

	function noteHeard(position: number): void {
		const step = position - recovery.lastPosition;
		recovery.lastPosition = position;
		if (step <= 0 || step > MAX_PROGRESS_STEP_S) return;
		recovery.heard += step;
		if (recovery.heard >= REARM_AFTER_PLAYED_S && recovery.phase !== 'failed') {
			recovery.phase = 'loading';
			recovery.transcoded = false;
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
		pick('end', ({ step }) => {
			if (!isCurrent(gen) || preloadFor !== gen || step === null) return;
			const item = queue[step.index];
			if (!item || item.sourceType === 'youtube' || unplayableReasonFor(item)) return;
			void preload(item, gen);
		});
	}

	async function preload(item: QueueItem, gen: number): Promise<void> {
		if (needsConversion(item)) {
			const state = await readConversion();
			if (state === 'off' || state === 'unavailable') return;
			if (!isCurrent(gen) || preloadFor !== gen || upcoming !== item) return;
		}
		const { factor, loudness } = await levelOf(
			item,
			queue[currentIndex] ?? null,
			queue.indexOf(item),
			readLoudness(item),
			delay(PRELOAD_LOUDNESS_WAIT_MS)
		);
		if (!isCurrent(gen) || preloadFor !== gen || upcoming !== item) return;
		let built: BuiltSource;
		try {
			built = buildSource(item, false);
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
		levelDeck(source, factor);
		// A failure reaches the transition, which drops the preload.
		source
			.load({ trackSourceId: item.trackSourceId, url: built.url, format: item.format })
			.catch(() => {});
	}

	/** The preloaded track takes over, just before it plays: A's session ends, B's begins. */
	function handover(next: Preload): boolean {
		const step = getEndStep();
		if (step === null || queue[step.index] !== next.item) return false;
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
		playEnd = 'finished';
		playId++;
		currentLevel = { playId, factor: deckLevels[next.source.lease.deck] ?? 1 };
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
			playbackState = state;
			if (state === 'playing') {
				listenerPaused = false;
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
				pick('end', (next) => {
					if (!isCurrent(gen)) return;
					if (next.step !== null) {
						advance(next.step);
					} else if (next.floorStopped) {
						// The rest of the queue stays, for the floor to be lowered or a track picked.
						floorStopped = true;
					} else {
						applyResetState();
					}
				});
			}
		});
		source.onProgress((t, d) => {
			if (!isCurrent(gen)) return;
			progress = t;
			duration = d;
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
			// preview tier: DJ-style fade over the last 2s so 30s clips blend
			// instead of stopping dead
			const item = queue[currentIndex];
			if (item?.isPreview && d > 0) {
				const remaining = d - t;
				if (remaining <= PREVIEW_FADE_S && remaining >= 0) {
					source.setVolume(volume * Math.max(0, remaining / PREVIEW_FADE_S));
				}
			}
			const now = Date.now();
			// Only playing moves the spot: a load's own ticks start at 0:00, before a
			// resume puts it back where it was.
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
			return hasNext;
		},
		get hasPrevious() {
			return hasPrevious;
		},
		get hasNextAlbum() {
			return hasNextAlbum;
		},
		get hasPreviousAlbum() {
			return hasPreviousAlbum;
		},
		get shuffleEnabled() {
			return shuffleEnabled;
		},
		/** What happens at the queue's end, or a track's; off while a station plays. */
		get repeatMode() {
			return repeatMode;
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
		get queueLength() {
			return queueLength;
		},
		/** The tracks still to play, less those the rating floor passes over. */
		get upcomingQueueLength() {
			return upcomingLength;
		},
		/** The library tracks the rating floor judges; empty while it is off. */
		get floorTrackIds() {
			return floorTrackIds;
		},
		/** What the cache holds of the queue's ratings while the floor is on, else null. */
		get floorRatings() {
			return cachedRatings;
		},
		/** Playback stopped because the rating floor passes over the rest of the queue. */
		get floorStopped() {
			return floorStopped;
		},
		get currentTrackNumber() {
			return currentTrackNumber;
		},
		get shuffleOrder() {
			return shuffleOrder;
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

		unplayableReasonFor,

		/** Shows the Jam this person is in as the queue. */
		mirrorJam,

		/**
		 * A listening member's device: plays the Jam's song `itemId` from
		 * `seconds`, or holds it paused, and moves to where the host's device is
		 * when it strayed further than a little.
		 */
		followJam(itemId: number, seconds: number, playing: boolean): void {
			if (playbackState === 'loading') return;
			const index = queue.findIndex((item) => jamItemId(item) === itemId);
			if (index < 0) return;
			if (index !== currentIndex || !currentSource) {
				if (!playing) return;
				void loadQueueItem(index).then(() => {
					if (currentSource && seconds > FOLLOW_SLACK_S) currentSource.seekTo(seconds);
				});
				return;
			}
			if (playing && !isPlaying) {
				listenerPaused = false;
				currentSource.play();
			} else if (!playing && isPlaying) {
				listenerPaused = true;
				currentSource.pause();
			}
			const length = duration || queue[index].duration || 0;
			if (Math.abs(progress - seconds) > FOLLOW_SLACK_S && seconds < length - 1) {
				currentSource.seekTo(seconds);
				progress = seconds;
			}
		},

		playAlbum(source: PlaybackSource, metadata: NowPlaying): void {
			radioSession.end();
			void resumeAudioEngine();
			void session.end(progress);
			transition.reset();
			const gen = beginLoad('loading');
			playEnd = playEndFrom(playbackState, 'skipped');
			playId++;
			recovery.failed = [];
			currentSource = source;
			transition.follow({ source, item: null, transcoded: false });
			nowPlaying = metadata;
			playbackState = 'loading';
			isSeekable = true;
			isPlayerVisible = true;
			queue = [];
			currentIndex = 0;
			shuffleOrder = [];
			subscribeToSource(source, gen);
			source.setVolume(volume);
			persist();
		},

		playQueue(items: QueueItem[], startIndex: number = 0, shuffle: boolean = false): void {
			if (items.length === 0) return;
			if (jamSession.active) {
				// In a Jam, playing something puts it in the Jam: the host plays it now,
				// a member's goes to the end.
				const hosting = jamSession.hosting;
				toJam(jamQueueCalls.add(items.slice(startIndex), hosting), () => {
					if (hosting) this.nextTrack();
				});
				return;
			}
			if (!items.some((item) => item.playlistTrackId?.startsWith('radio:'))) {
				radioSession.end();
			}
			void resumeAudioEngine();
			const s = buildPlayQueueState(items, startIndex, shuffle);
			queue = s.queue;
			shuffleEnabled = s.shuffleEnabled;
			shuffleOrder = s.shuffleOrder;
			isPlayerVisible = s.isPlayerVisible;
			recovery.failed = [];
			unplayable = {};
			// So the queue can mark what will not play before it is reached.
			if (items.some(needsConversion)) void readConversion();
			void loadQueueItem(s.startIndex);
		},

		nextTrack(): void {
			if (hostPlays(['next'])) return;
			pick('next', ({ step }) => {
				if (step !== null) advance(step);
			});
		},

		previousTrack(): void {
			if (hostPlays(['previous'])) return;
			pick('previous', ({ step }) => {
				if (step !== null) void loadQueueItem(step.index);
			});
		},

		nextAlbum(): void {
			if (!hasNextAlbum || hostPlays()) return;
			const idx = computeNextAlbumIndex(queue, currentIndex);
			if (idx !== null) advance({ index: idx, lap: null });
		},

		previousAlbum(): void {
			if (!hasPreviousAlbum || hostPlays()) return;
			const idx = computePreviousAlbumIndex(queue, currentIndex);
			if (idx !== null) void loadQueueItem(idx);
		},

		/** Off, then the whole queue, then this track. */
		cycleRepeat(): void {
			if (!radioSession.active) repeat.cycle();
		},

		toggleShuffle(): void {
			if (jamSession.active) {
				toastStore.notify("A Jam plays in everyone's order", 'info');
				return;
			}
			const r = computeToggleShuffle(queue.length, currentIndex, shuffleEnabled);
			shuffleEnabled = r.shuffleEnabled;
			shuffleOrder = r.shuffleOrder;
		},

		jumpToTrack(index: number): void {
			if (hostPlays()) return;
			if (index >= 0 && index < queue.length) void loadQueueItem(index);
		},

		addToQueue(item: QueueItem): void {
			if (jamSession.active) return toJam(jamQueueCalls.add([item], false));
			if (queue.length === 0) {
				this.playQueue([stampSingleOrigin(item, 'manual')], 0, false);
				showQueueMutationToast('queue', 1);
				return;
			}
			const r = addItemToQueue(queue, item, shuffleEnabled, shuffleOrder);
			queue = r.newQueue;
			shuffleOrder = r.newShuffleOrder;
			persist();
			showQueueMutationToast('queue', 1);
		},

		addMultipleToQueue(items: QueueItem[]): void {
			if (items.length === 0) return;
			if (jamSession.active) return toJam(jamQueueCalls.add(items, false));
			if (queue.length === 0) {
				this.playQueue(stampOrigin(items, 'manual'), 0, false);
				showQueueMutationToast('queue', items.length);
				return;
			}
			const r = addMultipleItems(queue, items, shuffleEnabled, shuffleOrder);
			queue = r.newQueue;
			shuffleOrder = r.newShuffleOrder;
			persist();
			showQueueMutationToast('queue', items.length);
		},

		appendQueueSilent(items: QueueItem[]): void {
			if (items.length === 0 || jamSession.active) return;
			const r = addMultipleItems(queue, items, shuffleEnabled, shuffleOrder);
			queue = r.newQueue;
			shuffleOrder = r.newShuffleOrder;
			persist();
		},

		regenerateShuffleOrder(): void {
			if (!shuffleEnabled || queue.length === 0) return;

			// Find current position in shuffle order (not raw queue index)
			const currentShufflePos = shuffleOrder.indexOf(currentIndex);

			// Keep everything up to and including current position (played + now playing)
			const kept =
				currentShufflePos >= 0 ? shuffleOrder.slice(0, currentShufflePos + 1) : [currentIndex];
			const keptSet = new Set(kept);

			// Everything else (including newly-appended indices) gets reshuffled
			const remaining = Array.from({ length: queue.length }, (_, i) => i).filter(
				(i) => !keptSet.has(i)
			);
			for (let i = remaining.length - 1; i > 0; i--) {
				const j = Math.floor(Math.random() * (i + 1));
				[remaining[i], remaining[j]] = [remaining[j], remaining[i]];
			}

			shuffleOrder = [...kept, ...remaining];
			persist();
		},

		playNext(item: QueueItem): void {
			if (jamSession.active) return toJam(jamQueueCalls.add([item], true));
			if (queue.length === 0) {
				this.playQueue([stampSingleOrigin(item, 'manual')], 0, false);
				showQueueMutationToast('next', 1);
				return;
			}
			const r = insertPlayNext(queue, item, currentIndex, shuffleEnabled, shuffleOrder);
			queue = r.newQueue;
			shuffleOrder = r.newShuffleOrder;
			persist();
			showQueueMutationToast('next', 1);
		},

		playMultipleNext(items: QueueItem[]): void {
			if (items.length === 0) return;
			if (jamSession.active) return toJam(jamQueueCalls.add(items, true));
			if (queue.length === 0) {
				this.playQueue(stampOrigin(items, 'manual'), 0, false);
				showQueueMutationToast('next', items.length);
				return;
			}
			const r = insertMultipleNext(queue, items, currentIndex, shuffleEnabled, shuffleOrder);
			queue = r.newQueue;
			shuffleOrder = r.newShuffleOrder;
			persist();
			showQueueMutationToast('next', items.length);
		},

		/** Takes library tracks a removal took out of the library out of the queue. */
		dropTracks(trackIds: readonly string[]): void {
			const gone = new Set(trackIds);
			const isGone = (item: QueueItem | undefined) =>
				item?.sourceType === 'local' && gone.has(item.trackSourceId);
			// From the end, so every index still names its item; the current one goes last.
			for (let index = queue.length - 1; index >= 0; index--) {
				if (index === currentIndex || !isGone(queue[index])) continue;
				const r = removeAtIndex(queue, index, currentIndex, shuffleEnabled, shuffleOrder);
				queue = r.newQueue;
				currentIndex = r.newIndex;
				shuffleOrder = r.newShuffleOrder;
			}
			if (isGone(queue[currentIndex])) {
				this.removeFromQueue(currentIndex);
			} else {
				persist();
			}
		},

		removeFromQueue(index: number): void {
			if (index < 0 || index >= queue.length) return;
			const itemId = jamItemId(queue[index]);
			if (jamSession.active && itemId !== null) {
				return toJam(jamQueueCalls.remove(itemId));
			}
			if (queue.length <= 1) {
				this.stop();
				return;
			}
			const r = removeAtIndex(queue, index, currentIndex, shuffleEnabled, shuffleOrder);
			queue = r.newQueue;
			currentIndex = r.newIndex;
			shuffleOrder = r.newShuffleOrder;
			if (r.wasPlaying) {
				void loadQueueItem(r.newIndex);
			} else {
				persist();
			}
		},

		reorderQueue(fromIndex: number, toIndex: number): void {
			if (jamSession.active) {
				const r = performReorder(queue, fromIndex, toIndex, currentIndex);
				const moved = jamItemId(queue[fromIndex]);
				const at = r.newQueue.findIndex((item) => jamItemId(item) === moved);
				// Right after the song playing is the Jam's "no song before it".
				const after = at - 1 <= r.newCurrentIndex ? null : jamItemId(r.newQueue[at - 1]);
				if (moved !== null && at >= 0) toJam(jamQueueCalls.move(moved, after));
				return;
			}
			const r = performReorder(queue, fromIndex, toIndex, currentIndex);
			queue = r.newQueue;
			currentIndex = r.newCurrentIndex;
			persist();
		},

		reorderShuffleOrder(fromPos: number, toPos: number): void {
			shuffleOrder = performShuffleReorder(shuffleOrder, fromPos, toPos);
			persist();
		},

		clearQueue(): void {
			if (jamSession.active) return toJam(jamQueueCalls.clear());
			radioSession.end();
			if (queue.length === 0 || !queue[currentIndex]) {
				this.stop();
				return;
			}
			const r = clearQueueKeepCurrent(queue, currentIndex);
			queue = r.newQueue;
			currentIndex = r.newIndex;
			shuffleEnabled = false;
			shuffleOrder = [];
			persist();
		},

		changeTrackSource(index: number, newSourceType: SourceType): void {
			if (index < 0 || index >= queue.length) return;
			if (index === currentIndex) {
				toastStore.notify('Cannot change source for the currently playing track', 'warning');
				return;
			}
			const r = changeItemSource(queue, index, newSourceType);
			if (r.error) {
				toastStore.notify(r.error, 'warning');
				return;
			}
			queue = r.newQueue;
			persist();
		},

		/** Radio hydration: patch a not-yet-playing item (video id / preview URL)
		 * without touching the current track. */
		patchQueueItemByPlaylistTrackId(playlistTrackId: string, patch: Partial<QueueItem>): boolean {
			const index = queue.findIndex((q) => q.playlistTrackId === playlistTrackId);
			if (index < 0 || index === currentIndex) return false;
			const uq = [...queue];
			uq[index] = { ...uq[index], ...patch };
			queue = uq;
			persist();
			return true;
		},

		updateQueueItemByPlaylistTrackId(
			playlistTrackId: string,
			newSourceType: SourceType,
			newTrackSourceId: string,
			newFormat?: string,
			plexRatingKey?: string
		): void {
			const r = updateItemByPlaylistTrackId(
				queue,
				playlistTrackId,
				currentIndex,
				newSourceType,
				newTrackSourceId,
				newFormat,
				plexRatingKey
			);
			if (r) {
				queue = r;
				persist();
			}
		},

		play(): void {
			// A member's Play listens along: their device plays the Jam with the host's.
			if (jamSession.remote && !jamSession.listening) {
				void jamSession.setListening(true);
				return;
			}
			// The Jam's song waits on a host's device that has not played it yet.
			if (!currentSource && playbackState === 'paused' && queue[currentIndex]) {
				void loadQueueItem(currentIndex);
				return;
			}
			listenerPaused = false;
			void resumeAudioEngine();
			currentSource?.play();
		},

		pause(): void {
			if (jamSession.listening) void jamSession.setListening(false);
			listenerPaused = true;
			currentSource?.pause();
			transition.interrupt();
			session.paused(progress);
			persist();
		},

		togglePlay(): void {
			if (!isPlaying) return this.play();
			if (jamSession.listening) void jamSession.setListening(false);
			listenerPaused = isPlaying;
			if (isPlaying) {
				currentSource?.pause();
				transition.interrupt();
				session.paused(progress);
				persist();
			} else {
				void resumeAudioEngine();
				currentSource?.play();
			}
		},
		seekTo(seconds: number): void {
			if (!isSeekable || hostPlays(['seek', Math.round(seconds * 1000)])) return;
			transition.interrupt();
			currentSource?.seekTo(seconds);
			progress = seconds;
			persist();
		},

		setVolume(level: number): void {
			const clamped = Math.max(0, Math.min(100, level));
			volume = clamped;
			currentSource?.setVolume(clamped);
			transition.setVolume(clamped);
			storeVolume(clamped);
		},

		/** Turns "Even out volume" on or off; the songs heard now move to it over a moment. */
		setEvenOutVolume(on: boolean): void {
			crossfade.setEvenOutVolume(on);
			const engine = tryGetAudioEngine();
			deckLevels.forEach((factor, deck) => engine?.setLevel(deck, on ? factor : 1, LEVEL_RAMP_S));
		},

		stop(): void {
			void session.end(progress);
			recovery.generation++;
			applyResetState();
		},

		restoreSession(): StoredSession | null {
			return restoreSessionData();
		},

		resumeSession(): void {
			const stored = restoreSessionData();
			if (!stored) return;
			const resume = buildResumeState(stored);
			if (!resume) return;

			queue = resume.queue;
			shuffleEnabled = resume.shuffleEnabled;
			shuffleOrder = resume.shuffleOrder;
			isPlayerVisible = true;
			recovery.failed = [];
			void session.end(progress);
			transition.reset();
			currentSource = null;
			currentIndex = resume.currentIndex;
			playbackState = 'loading';
			isSeekable = true;
			progress = 0;
			duration = 0;
			const gen = beginLoad('loading');
			playEnd = 'stopped';
			playId++;
			// A restored song waits for play, as one the listener paused.
			listenerPaused = true;

			void (async () => {
				try {
					const deck = transition.waitForDeck();
					if (deck) {
						await deck;
						if (!isCurrent(gen)) return;
					}
					const read = readLoudness(resume.currentItem);
					const level = levelOf(
						resume.currentItem,
						null,
						resume.currentIndex,
						read,
						delay(LOUDNESS_WAIT_MS)
					);
					const built = buildSource(resume.currentItem, false);
					const { source } = built;
					applyBuilt(built);
					currentSource = source;
					transition.follow({
						source,
						item: resume.currentItem,
						transcoded: built.format !== null
					});
					void read.then((loudness) => transition.timed(source, edgesOf(loudness)));
					nowPlaying = resume.nowPlaying;
					subscribeToSource(source, gen);
					source.setVolume(volume);
					void session.begin(sessionKeyFor(resume.currentItem));
					await source.load({
						trackSourceId: resume.currentItem.trackSourceId,
						url: built.url,
						format: resume.currentItem.format
					});
					if (!isCurrent(gen)) return;
					const { factor } = await level;
					if (!isCurrent(gen)) return;
					currentLevel = { playId, factor };
					levelDeck(source, factor);
					playbackState = 'paused';
					duration = source.getDuration();
					if (resume.progress > 0) {
						source.seekTo(resume.progress);
						progress = resume.progress;
					}
				} catch {
					if (!isCurrent(gen)) return;
					playbackState = 'error';
					storeSessionData(null);
				}
			})();
		}
	};
}

export const playerStore = createPlayerStore();

// The next person on this browser never resumes the last one's listening.
registerUserSessionReset(() => playerStore.stop());
