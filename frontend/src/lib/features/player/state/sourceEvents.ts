/**
 * Per-source event subscription wiring for `player.svelte.ts`.
 *
 * Bridges a `PlaybackSource`'s state, progress, and error callbacks into
 * playback state, session reporting, recovery hearing tracker, preloading,
 * crossfade transitions, and telemetry duration updates.
 */
import type { PlaybackSource, PlaybackState, QueueItem } from '$lib/features/player/playback/types';
import type { Step } from './playerQueueOps';

const PREVIEW_FADE_S = 2;
const SESSION_PERSIST_INTERVAL_MS = 5000;

export interface SourceSubscriptionDeps {
	isCurrent(gen: number): boolean;
	getPlaybackState(): PlaybackState;
	setPlaybackState(state: PlaybackState): void;
	getListenerPaused(): boolean;
	setListenerPaused(paused: boolean): void;
	setUnheard(unheard: boolean): void;
	setFloorStopped(stopped: boolean): void;
	clearRestoredAndFailed(): void;
	getProgress(): number;
	setProgressIfLanded(t: number): void;
	setDuration(d: number): void;
	getVolume(): number;
	getCurrentItem(): QueueItem | undefined;
	getLastPersistTime(): number;
	setLastPersistTime(ts: number): void;
	persist(): void;
	noteHeard(t: number): void;
	onPreloadProgress(t: number, d: number, gen: number): void;
	serverWait: {
		readonly overdue: boolean;
		over(): void;
		failed(paused: boolean): void;
	};
	session: {
		playing(): void;
		paused(progress: number): void;
		end(progress: number): Promise<unknown>;
	};
	transition: {
		interrupt(): void;
		hold(): void;
		ended(): boolean;
		progress(t: number, d: number): void;
	};
	pickEnd(cb: (next: { step: Step | null; floorStopped: boolean }) => void): void;
	advance(step: Step): void;
	hasSharedQueue(): boolean;
	applyResetState(): void;
	handleTrackError(gen: number, error: { code: string; message: string }): void;
}

export function subscribePlaybackSource(
	source: PlaybackSource,
	gen: number,
	deps: SourceSubscriptionDeps
): void {
	source.onStateChange((state) => {
		if (!deps.isCurrent(gen)) return;
		if (state === 'playing' && deps.serverWait.overdue) return deps.serverWait.failed(false);
		if (state !== 'error') deps.setPlaybackState(state);
		else if (!deps.getListenerPaused()) deps.setPlaybackState('loading');
		if (state === 'playing') {
			deps.serverWait.over();
			deps.setUnheard(false);
			deps.setListenerPaused(false);
			deps.setFloorStopped(false);
			deps.clearRestoredAndFailed();
			deps.session.playing();
		}
		if (state === 'paused') {
			deps.setListenerPaused(true);
			deps.session.paused(deps.getProgress());
			deps.transition.interrupt();
		}
		if (state === 'buffering') deps.transition.hold();
		if (state === 'ended') {
			if (deps.transition.ended()) return;
			void deps.session.end(deps.getProgress());
			deps.pickEnd((next) => {
				if (!deps.isCurrent(gen)) return;
				if (next.step !== null) {
					deps.advance(next.step);
				} else if (next.floorStopped) {
					deps.setFloorStopped(true);
				} else if (!deps.hasSharedQueue()) {
					deps.applyResetState();
				}
			});
		}
	});

	source.onProgress((t, d) => {
		if (!deps.isCurrent(gen)) return;
		deps.setProgressIfLanded(t);
		if (d > 0) deps.setDuration(d);
		deps.noteHeard(t);
		deps.onPreloadProgress(t, d, gen);
		deps.transition.progress(t, d);
		const item = deps.getCurrentItem();
		if (item?.isPreview && source.type !== 'preview' && d > 0) {
			const remaining = d - t;
			const vol = deps.getVolume();
			if (remaining <= PREVIEW_FADE_S && remaining >= 0) {
				source.setVolume(vol * Math.max(0, remaining / PREVIEW_FADE_S));
			} else {
				source.setVolume(vol);
			}
		}
		const now = Date.now();
		if (
			deps.getPlaybackState() === 'playing' &&
			now - deps.getLastPersistTime() >= SESSION_PERSIST_INTERVAL_MS
		) {
			deps.setLastPersistTime(now);
			deps.persist();
		}
	});

	source.onError((error) => {
		if (!deps.isCurrent(gen)) return;
		deps.handleTrackError(gen, error);
	});
}
