import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import { outsideLink } from '$lib/ui/outsideLink';
import type { PreviewLease } from './audioElement';
import { claimPlaybackSession } from './audioEngine';
import { AUTOPLAY_BLOCKED, UNPLAYABLE_ERROR } from './NativeAudioSource';
import { PREVIEW_UNAVAILABLE, type PlaybackSource, type PlaybackState } from './types';
import { audioFocus } from '../state/audioFocus.svelte';

const LOAD_TIMEOUT_MS = 15_000;
const MEDIA_ERR_DECODE = 3;
const MEDIA_ERR_SRC_NOT_SUPPORTED = 4;
const FADE_TICK_MS = 100;

/** Length of the gentle end fade-out on 30-second previews. */
export const PREVIEW_FADE_S = 2;
export { PREVIEW_UNAVAILABLE };

export interface PreviewSourceInit {
	deck: PreviewLease;
	query: { artist: string; title: string };
	url?: string;
}

/**
 * Plays a single 30-second Discover preview on the shell's unrouted `<audio>`
 * element so cross-origin preview CDNs play without Web Audio CORS silence.
 * Resolves the clip URL lazily at play time via `GET /api/v3/discover/track-preview`
 * (backed by the server's 10-minute singleflight cache) and applies an idempotent
 * 2-second end fade-out that restores full volume if the listener seeks backward.
 */
export class PreviewAudioSource implements PlaybackSource {
	readonly type = 'preview' as const;

	private readonly lease: PreviewLease;
	private readonly audio: HTMLAudioElement;
	private readonly query: { artist: string; title: string };
	private resolvedUrl: string | null;

	private stateCallbacks: ((state: PlaybackState) => void)[] = [];
	private readyCallbacks: (() => void)[] = [];
	private errorCallbacks: ((error: { code: string; message: string }) => void)[] = [];
	private progressCallbacks: ((currentTime: number, duration: number) => void)[] = [];

	private listeners: Array<{ event: string; handler: EventListener }> = [];
	private fetchAbort: AbortController | null = null;
	private fadeTimer: ReturnType<typeof setInterval> | null = null;
	private loadTimeout: ReturnType<typeof setTimeout> | null = null;
	private pendingLoadCancel: (() => void) | null = null;
	private baseVolume = 75;
	private fallbackDuration = 30;
	private destroyed = false;
	private ready = false;
	private wantPlay = false;
	private playStarted = false;
	private currentState: PlaybackState = 'idle';

	constructor(opts: PreviewSourceInit) {
		this.lease = opts.deck;
		this.audio = opts.deck.element;
		this.query = opts.query;
		this.resolvedUrl = opts.url ? (outsideLink(opts.url) ?? null) : null;
	}

	async load(info?: { url?: string; duration?: number }): Promise<void> {
		this.pendingLoadCancel?.();
		this.pendingLoadCancel = null;
		this.destroyed = false;
		this.ready = false;
		this.playStarted = false;
		this.cleanupListeners();
		this.stopFadeTimer();
		this.clearLoadTimeout();
		this.fetchAbort?.abort();
		this.fetchAbort = null;
		this.emitStateChange('loading');

		if (info?.duration && info.duration > 0) this.fallbackDuration = info.duration;

		let previewUrl = info?.url ? (outsideLink(info.url) ?? null) : this.resolvedUrl;
		if (!previewUrl) {
			const ac = new AbortController();
			this.fetchAbort = ac;
			try {
				const data = await api.v3.GET(
					v3('/api/v3/discover/track-preview', {
						query: { artist: this.query.artist, track: this.query.title }
					}),
					{ signal: ac.signal }
				);
				if (this.destroyed || ac.signal.aborted) return;
				if (data.duration_s && data.duration_s > 0) this.fallbackDuration = data.duration_s;
				previewUrl = outsideLink(data.preview_url) ?? null;
			} catch (err) {
				if (this.destroyed || ac.signal.aborted) return;
				const message = err instanceof Error ? err.message : 'Preview lookup failed';
				this.emitStateChange('error');
				this.emitError('LOAD_ERROR', message);
				throw err instanceof Error ? err : new Error(message);
			} finally {
				if (this.fetchAbort === ac) this.fetchAbort = null;
			}
		}

		if (this.destroyed || !this.lease.held()) return;
		if (!previewUrl) {
			const message = 'No 30s preview available for this track';
			this.emitStateChange('error');
			this.emitError(PREVIEW_UNAVAILABLE, message);
			throw new Error(message);
		}
		this.resolvedUrl = previewUrl;

		await new Promise<void>((resolve, reject) => {
			let settled = false;
			const finishOk = () => {
				if (settled) return;
				settled = true;
				this.pendingLoadCancel = null;
				this.clearLoadTimeout();
				resolve();
			};
			const reportError = (code: string, message: string) => {
				this.clearLoadTimeout();
				this.stopFadeTimer();
				this.playStarted = false;
				this.emitStateChange('error');
				this.emitError(code, message);
				if (!settled) {
					settled = true;
					this.pendingLoadCancel = null;
					reject(new Error(message));
				}
			};
			this.pendingLoadCancel = () => {
				if (settled) return;
				settled = true;
				this.clearLoadTimeout();
				resolve();
			};

			const emitProgress = () => {
				const pos = this.getCurrentTime();
				const dur = this.getDuration();
				this.applyEffectiveVolume();
				this.syncFadeTimer();
				this.progressCallbacks.forEach((cb) => cb(pos, dur));
			};

			const onPlaying = () => {
				this.playStarted = true;
				this.applyEffectiveVolume();
				this.syncFadeTimer();
				if (this.currentState !== 'playing') this.emitStateChange('playing');
			};

			const onPause = () => {
				this.playStarted = false;
				this.stopFadeTimer();
				if (this.audio.ended || this.audio.error) return;
				this.emitStateChange('paused');
			};

			const onEnded = () => {
				this.playStarted = false;
				this.stopFadeTimer();
				this.emitStateChange('ended');
			};

			const onWaiting = () => {
				this.emitStateChange('buffering');
			};

			const onTimeUpdate = () => {
				if (this.currentState === 'buffering') this.emitStateChange('playing');
				emitProgress();
			};

			const onError = () => {
				if (this.destroyed) return;
				const code = this.audio.error?.code ?? 0;
				const unreadable = code === MEDIA_ERR_DECODE || code === MEDIA_ERR_SRC_NOT_SUPPORTED;
				reportError(unreadable ? UNPLAYABLE_ERROR : 'LOAD_ERROR', 'Preview stream failed to load');
			};

			const readyEvents = ['canplay', 'loadedmetadata', 'loadeddata'];
			const handleReady = () => {
				for (const event of readyEvents) this.unregisterListener(event, handleReady);
				const autoStart = this.wantPlay && !this.playStarted;
				this.ready = true;
				emitProgress();
				this.readyCallbacks.forEach((cb) => cb());
				finishOk();
				if (
					autoStart &&
					this.wantPlay &&
					!this.playStarted &&
					!this.destroyed &&
					this.lease.held()
				) {
					void this.startElement();
				}
			};

			this.loadTimeout = setTimeout(() => {
				if (this.destroyed) return;
				this.cleanupListeners();
				if (this.lease.held()) {
					this.audio.removeAttribute('src');
					this.audio.load();
				}
				reportError('LOAD_TIMEOUT', `Preview load timed out after ${LOAD_TIMEOUT_MS}ms`);
			}, LOAD_TIMEOUT_MS);

			for (const event of readyEvents) this.registerListener(event, handleReady);
			this.registerListener('durationchange', emitProgress);
			this.registerListener('playing', onPlaying);
			this.registerListener('pause', onPause);
			this.registerListener('ended', onEnded);
			this.registerListener('waiting', onWaiting);
			this.registerListener('timeupdate', onTimeUpdate);
			this.registerListener('seeked', emitProgress);
			this.registerListener('error', onError);

			this.audio.muted = false;
			this.audio.src = previewUrl;
			this.applyEffectiveVolume();
			this.audio.load();
		});
	}

	play(): void {
		this.wantPlay = true;
		audioFocus.interrupt();
		if (this.destroyed || !this.lease.held() || !this.ready || this.playStarted) return;
		void this.startElement();
	}

	pause(): void {
		this.wantPlay = false;
		this.playStarted = false;
		this.stopFadeTimer();
		if (this.lease.held()) this.audio.pause();
	}

	seekTo(seconds: number): void {
		if (!this.lease.held()) return;
		const clamped = Math.max(0, seconds);
		const dur = this.getDuration();
		this.audio.currentTime = dur > 0 ? Math.min(clamped, dur) : clamped;
		// Idempotently restore volume immediately when seeking backward before the 2s fade.
		this.applyEffectiveVolume();
		this.syncFadeTimer();
	}

	setVolume(level: number): void {
		this.baseVolume = Math.max(0, Math.min(100, level));
		this.applyEffectiveVolume();
	}

	getCurrentTime(): number {
		const t = this.audio.currentTime;
		return Number.isFinite(t) ? t : 0;
	}

	getDuration(): number {
		const d = this.audio.duration;
		return Number.isFinite(d) && d > 0 ? d : this.fallbackDuration;
	}

	isSeekable(): boolean {
		return true;
	}

	destroy(): void {
		this.destroyed = true;
		this.wantPlay = false;
		this.ready = false;
		this.playStarted = false;
		this.pendingLoadCancel?.();
		this.pendingLoadCancel = null;
		this.fetchAbort?.abort();
		this.fetchAbort = null;
		this.clearLoadTimeout();
		this.stopFadeTimer();
		this.cleanupListeners();
		if (this.lease.held()) {
			this.audio.pause();
			this.audio.removeAttribute('src');
			this.audio.load();
			this.audio.volume = this.baseVolume / 100;
			this.lease.release();
		}
		this.stateCallbacks = [];
		this.readyCallbacks = [];
		this.errorCallbacks = [];
		this.progressCallbacks = [];
	}

	onStateChange(callback: (state: PlaybackState) => void): void {
		this.stateCallbacks.push(callback);
	}

	onReady(callback: () => void): void {
		this.readyCallbacks.push(callback);
	}

	onError(callback: (error: { code: string; message: string }) => void): void {
		this.errorCallbacks.push(callback);
	}

	onProgress(callback: (currentTime: number, duration: number) => void): void {
		this.progressCallbacks.push(callback);
	}

	private async startElement(): Promise<void> {
		if (this.playStarted) return;
		this.playStarted = true;
		claimPlaybackSession();
		audioFocus.interrupt();
		this.applyEffectiveVolume();
		try {
			await this.audio.play();
		} catch (err: unknown) {
			this.playStarted = false;
			const name = err instanceof DOMException || err instanceof Error ? err.name : '';
			if (name === 'AbortError' || this.destroyed) return;
			if (name === 'NotAllowedError') {
				this.emitStateChange('error');
				this.emitError(AUTOPLAY_BLOCKED, 'Playback failed. Browser may be blocking autoplay.');
				return;
			}
			if (this.audio.error) return;
			this.emitStateChange('error');
			this.emitError('PLAY_FAILED', `Preview playback failed (${name || 'unknown error'}).`);
		}
	}

	/**
	 * Applies user volume multiplied by an idempotent 2-second end fade factor.
	 * Seeking backward past the final 2 seconds immediately restores factor = 1.0.
	 */
	private applyEffectiveVolume(): void {
		if (!this.lease.held()) return;
		const dur = this.getDuration();
		const pos = this.getCurrentTime();
		let factor = 1;
		if (dur > PREVIEW_FADE_S && pos >= 0) {
			const remaining = dur - pos;
			if (remaining <= PREVIEW_FADE_S) {
				factor = Math.max(0, Math.min(1, remaining / PREVIEW_FADE_S));
			}
		}
		this.audio.volume = Math.max(0, Math.min(1, (this.baseVolume / 100) * factor));
	}

	private syncFadeTimer(): void {
		const dur = this.getDuration();
		const remaining = dur - this.getCurrentTime();
		const inWindow =
			!this.destroyed &&
			this.lease.held() &&
			!this.audio.paused &&
			dur > PREVIEW_FADE_S &&
			remaining <= PREVIEW_FADE_S + 0.5;
		if (inWindow && !this.fadeTimer) {
			this.fadeTimer = setInterval(() => {
				if (this.destroyed || !this.lease.held() || this.audio.paused) {
					this.stopFadeTimer();
					return;
				}
				this.applyEffectiveVolume();
			}, FADE_TICK_MS);
		} else if (!inWindow && this.fadeTimer) {
			this.stopFadeTimer();
		}
	}

	private stopFadeTimer(): void {
		if (!this.fadeTimer) return;
		clearInterval(this.fadeTimer);
		this.fadeTimer = null;
	}

	private clearLoadTimeout(): void {
		if (!this.loadTimeout) return;
		clearTimeout(this.loadTimeout);
		this.loadTimeout = null;
	}

	private registerListener(event: string, handler: EventListener): void {
		this.audio.addEventListener(event, handler);
		this.listeners.push({ event, handler });
	}

	private unregisterListener(event: string, handler: EventListener): void {
		this.audio.removeEventListener(event, handler);
		this.listeners = this.listeners.filter((l) => !(l.event === event && l.handler === handler));
	}

	private cleanupListeners(): void {
		for (const { event, handler } of this.listeners) {
			this.audio.removeEventListener(event, handler);
		}
		this.listeners = [];
	}

	private emitStateChange(state: PlaybackState): void {
		this.currentState = state;
		this.stateCallbacks.forEach((cb) => cb(state));
	}

	private emitError(code: string, message: string): void {
		this.errorCallbacks.forEach((cb) => cb({ code, message }));
	}
}
