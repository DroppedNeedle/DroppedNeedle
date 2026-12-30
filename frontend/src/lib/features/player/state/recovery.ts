/**
 * Playback error recovery state machine for `player.svelte.ts`.
 *
 * A failed item is reloaded once (as a transcode when the browser could not
 * read it, and not at all when that was one already), then moved to another
 * source once, where an original the browser could not read is reloaded once
 * more as a transcode. Then it is counted failed and skipped after a pause,
 * with one message; three failures in a row stop playback. Thirty seconds
 * heard since the last load earns the steps back, so a dropped connection on
 * a long track retries each time. A decode error after that point is the
 * file's, and is not retried.
 */
import {
	itemSourceKey,
	nextFallbackSource,
	type UnplayableReason
} from '$lib/features/player/playback/buildSource';
import {
	AUTOPLAY_BLOCKED,
	STREAM_REFUSED,
	UNPLAYABLE_ERROR
} from '$lib/features/player/playback/NativeAudioSource';
import { isSaidRefusal } from '$lib/features/player/playback/streamRefusal';
import {
	PREVIEW_UNAVAILABLE,
	type NowPlaying,
	type PlaybackState,
	type QueueItem
} from '$lib/features/player/playback/types';
import type { Conversion } from '$lib/features/player/queries/conversion';
import { sayFailed, sayStopped, whyFailed, type Failure } from './failureNotes';
import { changeItemSource } from './playerPlaybackMethods';
import type { Step } from './playerQueueOps';

export const MAX_CONSECUTIVE_ERRORS = 3;
export const ERROR_SKIP_DELAY_MS = 2000;
export const REARM_AFTER_PLAYED_S = 30;
// Progress arrives a few times a second; a bigger jump is a seek, not listening.
export const MAX_PROGRESS_STEP_S = 5;
// The load error for a track the server would not convert; its message is the Conversion.
export const NOT_CONVERTING = 'NOT_CONVERTING';

export type RecoveryPhase = 'idle' | 'loading' | 'retrying' | 'fallingBack' | 'failed';

// A rejoin loads the same track again, after the browser refused it at a join
// or the server could not send it: the same play goes on, so it spends no
// recovery step and keeps what recovery knows. A resume loads the track Play
// is pressed on, restored and not loaded yet, or failed for good.
export type LoadKind = 'fresh' | 'retry' | 'fallback' | 'rejoin' | 'resume';

export interface RecoveryState {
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

export const LOAD_PHASE: Record<Exclude<LoadKind, 'rejoin'>, RecoveryPhase> = {
	fresh: 'loading',
	retry: 'retrying',
	fallback: 'fallingBack',
	resume: 'loading'
};

export interface ErrorRecoveryDeps {
	getCurrentIndex(): number;
	getQueue(): QueueItem[];
	setQueue(next: QueueItem[]): void;
	getNowPlaying(): NowPlaying | null;
	getConversion(): Conversion | null;
	getListenerPaused(): boolean;
	setListenerPaused(paused: boolean): void;
	setPlaybackState(state: PlaybackState): void;
	markUnplayable(key: string, reason: UnplayableReason): void;
	serverWait: {
		readonly overdue: boolean;
		readonly waiting: boolean;
		over(): void;
		failed(paused: boolean): void;
	};
	sharing: {
		readonly locked: boolean;
		readonly queue: unknown;
	};
	nextStep(): Step | null;
	enterLap(step: Step): void;
	loadQueueItem(index: number, kind?: LoadKind): void;
	applyResetState(): void;
}

export function createRecovery() {
	const state: RecoveryState = {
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

	function cancelSkip(): void {
		if (state.skipTimer) clearTimeout(state.skipTimer);
		state.skipTimer = null;
	}

	function beginLoad(phase: RecoveryPhase): number {
		cancelSkip();
		state.phase = phase;
		state.heard = 0;
		state.lastPosition = 0;
		return ++state.generation;
	}

	const isCurrent = (gen: number) => gen === state.generation;

	function noteHeard(position: number): void {
		const step = position - state.lastPosition;
		state.lastPosition = position;
		if (step <= 0 || step > MAX_PROGRESS_STEP_S) return;
		state.heard += step;
		if (state.heard >= REARM_AFTER_PLAYED_S && state.phase !== 'failed') {
			state.phase = 'loading';
			state.fellBack = false;
		}
	}

	function handleTrackError(
		gen: number,
		reported: { code: string; message: string } | undefined,
		deps: ErrorRecoveryDeps
	): void {
		// A failed load reports twice, through the source and through its promise.
		if (!isCurrent(gen) || state.phase === 'failed') return;
		// The browser wants a press first: the song is loaded, and Play starts it.
		if (reported?.code === AUTOPLAY_BLOCKED) {
			deps.serverWait.over();
			deps.setListenerPaused(true);
			deps.setPlaybackState('paused');
			return;
		}
		// A conversion the server refused fails as one it was found not making before the load.
		const conversion = deps.getConversion();
		const error =
			reported?.code === STREAM_REFUSED && reported.message === 'not_converting'
				? { code: NOT_CONVERTING, message: conversion === 'off' ? 'off' : 'unavailable' }
				: reported;
		const index = deps.getCurrentIndex();
		const queue = deps.getQueue();
		const item = queue[index];
		const trackName = deps.getNowPlaying()?.trackName ?? item?.trackName ?? 'Unknown track';
		const { phase, transcoded } = state;
		const isPreview = item?.sourceType === 'preview';
		const undecodable = error?.code === UNPLAYABLE_ERROR && !isPreview;
		const notConverting = error?.code === NOT_CONVERTING;
		const previewUnavailable = error?.code === PREVIEW_UNAVAILABLE;
		const answer = error?.code === STREAM_REFUSED ? error.message : '';
		const refusal = isSaidRefusal(answer) ? answer : null;
		const fileBroke = undecodable && state.heard >= REARM_AFTER_PLAYED_S;
		if (answer === 'unreachable' || deps.serverWait.overdue) {
			return deps.serverWait.failed(deps.getListenerPaused());
		}
		// A first failure may be transient: reload once. An original the browser could
		// not read becomes a transcode, on the source it moved to as well.
		const reload = phase === 'loading' || (phase === 'fallingBack' && undecodable);
		const settled = transcoded && (undecodable || !!refusal) && !deps.serverWait.waiting;
		if (
			item &&
			reload &&
			!settled &&
			!fileBroke &&
			!notConverting &&
			!previewUnavailable &&
			answer !== 'busy'
		) {
			state.directFailed ||= undecodable;
			deps.loadQueueItem(index, 'retry');
			return;
		}
		// The same track may play from another source (Plex fails, the local copy works).
		if (item && !state.fellBack && (phase === 'retrying' || phase === 'loading')) {
			const next = nextFallbackSource(item);
			const switched = next ? changeItemSource(queue, index, next) : null;
			if (switched && !switched.error) {
				deps.setQueue(switched.newQueue);
				deps.loadQueueItem(index, 'fallback');
				return;
			}
		}
		// Busy, and there is no other source to play it from.
		if (answer === 'busy') return deps.serverWait.failed(deps.getListenerPaused());
		cancelSkip();
		deps.serverWait.over();
		state.phase = 'failed';
		deps.setPlaybackState('error');
		// A refusal is the server's, not the track's, so the queue does not mark it.
		const reason: UnplayableReason | null = notConverting
			? error?.message === 'off'
				? 'converting_off'
				: 'cannot_convert'
			: transcoded && !refusal
				? 'conversion_failed'
				: null;
		if (item && reason) deps.markUnplayable(itemSourceKey(item), reason);
		const why = previewUnavailable
			? 'no preview available'
			: whyFailed(item?.format, notConverting, refusal);
		state.failed.push({ track: trackName, why });
		// While the song can't be chosen here, its keeper moves on.
		const { locked } = deps.sharing;
		if (state.failed.length >= MAX_CONSECUTIVE_ERRORS && !locked) {
			sayStopped(state.failed, refusal);
			// A shared queue stays, on this song: Play tries it again.
			if (!deps.sharing.queue) deps.applyResetState();
			return;
		}
		const convertingOff = reason === 'converting_off';
		// With a song paused, or restored and not heard yet, nothing else starts by itself.
		if (!deps.getListenerPaused() && !state.restored && !locked && deps.nextStep() !== null) {
			sayFailed(`Skipped "${trackName}": ${why}`, 'warning', convertingOff);
			state.skipTimer = setTimeout(() => {
				state.skipTimer = null;
				if (!isCurrent(gen) || deps.getListenerPaused()) return;
				const next = deps.nextStep();
				if (next === null) return;
				deps.enterLap(next);
				deps.loadQueueItem(next.index);
			}, ERROR_SKIP_DELAY_MS);
		} else {
			const reasoned = notConverting || refusal || previewUnavailable;
			const note = `Can't play "${trackName}"${reasoned ? `: ${why}` : ''}`;
			sayFailed(note, 'error', convertingOff);
		}
	}

	return {
		state,
		cancelSkip,
		beginLoad,
		isCurrent,
		noteHeard,
		handleTrackError
	};
}
