import type { PlaybackSource, PlaybackState } from './types';
import type { StreamRefusal } from './streamRefusal';
import {
	clearAudioElement,
	resumeAudioEngine,
	tryGetAudioEngine,
	type DeckLease
} from './audioElement';
import { claimPlaybackSession, volumePercentToGain } from './audioEngine';

const LOAD_TIMEOUT_MS = 15_000;
const STALL_TIMEOUT_MS = 15_000;
const MEDIA_ERR_DECODE = 3;
const MEDIA_ERR_SRC_NOT_SUPPORTED = 4;
const HAVE_FUTURE_DATA = 3;

/** The browser could not read what the server sent. */
export const UNPLAYABLE_ERROR = 'UNPLAYABLE';
/** The server would not send the stream; the error's message is the StreamRefusal. */
export const STREAM_REFUSED = 'STREAM_REFUSED';
/** The browser wants a press before it plays sound; the stream itself is fine. */
export const AUTOPLAY_BLOCKED = 'AUTOPLAY_BLOCKED';

type NativeSourceType = 'jellyfin' | 'local' | 'navidrome' | 'plex';

/**
 * A transcode is a live pipe: no ranges, and no length until it ends (the
 * browser reports Infinity meanwhile). So the track's known length stands in,
 * and a seek asks the server for a new pipe starting at that point.
 */
export interface LiveTranscode {
	/** The track's length in seconds, 0 when it is not known. */
	duration: number;
	/** Where in the track the first pipe starts, in seconds. */
	start: number;
	urlAt(seconds: number): string;
}

export class NativeAudioSource implements PlaybackSource {
	readonly type: NativeSourceType;

	/** The deck this source plays on. */
	readonly lease: DeckLease;
	private readonly audio: HTMLAudioElement;
	private readonly url: string;
	private readonly seekable: boolean;
	private readonly transcode?: LiveTranscode;
	private readonly whyRefused?: (url: string) => Promise<StreamRefusal | null>;
	/** Where in the track the current pipe started. */
	private pipeStart = 0;

	private stateCallbacks: ((state: PlaybackState) => void)[] = [];
	private readyCallbacks: (() => void)[] = [];
	private errorCallbacks: ((error: { code: string; message: string }) => void)[] = [];
	private progressCallbacks: ((currentTime: number, duration: number) => void)[] = [];

	private listeners: Array<{ event: string; handler: EventListener }> = [];
	private loadTimeout: ReturnType<typeof setTimeout> | null = null;
	private pendingLoadCancel: (() => void) | null = null;
	private stallTimeoutHandle: ReturnType<typeof setTimeout> | null = null;
	private pendingVolume = 75;
	private destroyed = false;
	// Asked to play since the last load: only then can it stall.
	private started = false;
	// The last load is done.
	private loaded = false;
	// The failure the server is being asked about, until it is reported.
	private asking: symbol | null = null;
	private rejectLoad: ((reason: Error) => void) | null = null;
	private currentState: PlaybackState = 'idle';

	constructor(
		type: NativeSourceType,
		opts: {
			deck: DeckLease;
			url: string;
			seekable: boolean;
			transcode?: LiveTranscode;
			/** Asks the server why it refused the address the element failed on. */
			whyRefused?: (url: string) => Promise<StreamRefusal | null>;
		}
	) {
		this.type = type;
		this.url = opts.url;
		// A pipe of unknown length has no scale to seek on.
		this.seekable = opts.seekable && !(opts.transcode && !opts.transcode.duration);
		this.transcode = opts.transcode;
		this.whyRefused = opts.whyRefused;
		this.lease = opts.deck;
		this.audio = opts.deck.element;
	}

	async load(_info?: unknown): Promise<void> {
		this.pendingLoadCancel?.();
		this.pendingLoadCancel = null;
		this.destroyed = false;
		this.started = this.loaded = false;
		this.asking = null;
		this.cleanupListeners();
		this.clearLoadTimeout();
		this.clearStallTimeout();
		this.emitStateChange('loading');

		await new Promise<void>((resolve, reject) => {
			let settled = false;
			const finishOk = () => {
				if (settled) return;
				settled = true;
				this.pendingLoadCancel = null;
				this.rejectLoad = null;
				this.clearLoadTimeout();
				resolve();
			};
			this.rejectLoad = (reason: Error) => {
				if (settled) return;
				settled = true;
				this.pendingLoadCancel = null;
				this.rejectLoad = null;
				this.clearLoadTimeout();
				reject(reason);
			};
			this.pendingLoadCancel = () => {
				if (settled) return;
				settled = true;
				this.pendingLoadCancel = null;
				this.rejectLoad = null;
				this.clearLoadTimeout();
				resolve();
			};

			const emitProgress = () => {
				const currentTime = this.getCurrentTime();
				const duration = this.getDuration();
				this.progressCallbacks.forEach((cb) => cb(currentTime, duration));
			};

			const onPlaying = () => {
				this.clearStallTimeout();
				// Sound came back while the server was asked: nothing failed after all.
				this.asking = null;
				if (this.currentState !== 'playing') {
					this.emitStateChange('playing');
				}
			};

			const onPause = () => {
				// A paused deck waits for its listener: data it stops fetching is not a stall.
				this.clearStallTimeout();
				// The browser also says `pause` when a song ends or fails while it plays.
				// Nobody paused that one; a press, a headset or a phone call comes with neither.
				if (this.audio.ended || this.audio.error) return;
				this.emitStateChange('paused');
			};

			const onEnded = () => {
				this.emitStateChange('ended');
			};

			const onWaiting = () => {
				this.emitStateChange('buffering');
				this.startStallTimeout();
			};

			const onTimeUpdate = () => {
				this.clearStallTimeout();
				if (this.currentState === 'buffering') {
					this.emitStateChange('playing');
				}
				emitProgress();
			};

			const onError = () => {
				const code = this.audio.error?.code ?? 0;
				const unreadable = code === MEDIA_ERR_DECODE || code === MEDIA_ERR_SRC_NOT_SUPPORTED;
				void this.fail(
					unreadable ? UNPLAYABLE_ERROR : 'LOAD_ERROR',
					this.getMediaErrorMessage(code)
				);
			};

			const onStalled = () => {
				this.startStallTimeout();
			};

			this.loadTimeout = setTimeout(() => {
				this.loadTimeout = null;
				if (this.destroyed) return;
				void this.fail(
					'LOAD_TIMEOUT',
					`Native audio source load timed out after ${LOAD_TIMEOUT_MS}ms`
				);
				this.cleanupListeners();
				if (this.lease.held()) clearAudioElement(this.audio);
			}, LOAD_TIMEOUT_MS);

			const readyEvents = ['canplay', 'loadedmetadata', 'loadeddata'];
			const handleReady = () => {
				this.clearLoadTimeout();
				// Single-shot: detach all ready listeners on first fire so the other
				// two events never say it is ready again.
				for (const event of readyEvents) {
					this.unregisterListener(event, handleReady);
				}
				this.loaded = true;
				emitProgress();
				this.readyCallbacks.forEach((cb) => cb());
				finishOk();
			};
			for (const event of readyEvents) {
				this.registerListener(event, handleReady);
			}
			this.registerListener('durationchange', emitProgress);
			this.registerListener('playing', onPlaying);
			this.registerListener('pause', onPause);
			this.registerListener('ended', onEnded);
			this.registerListener('waiting', onWaiting);
			this.registerListener('timeupdate', onTimeUpdate);
			this.registerListener('error', () => {
				this.clearLoadTimeout();
				onError();
			});
			this.registerListener('stalled', onStalled);

			this.audio.src = this.transcode
				? this.pipeFrom(this.transcode, this.transcode.start)
				: this.url;
			this.applyDeckVolume();
			this.audio.load();
		});
	}

	play(): void {
		this.started = true;
		void this.playWithEngineResume();
	}

	/** Enough is buffered to start now and keep going. */
	isReady(): boolean {
		return this.audio.readyState >= HAVE_FUTURE_DATA;
	}

	/** The element's own length, before a transcode's known length stands in; 0 while unknown. */
	elementDuration(): number {
		const total = this.audio.duration;
		return Number.isFinite(total) ? total : 0;
	}

	/** Sound is coming out of this source's deck. */
	isAudible(): boolean {
		return this.lease.held() && !this.audio.paused && !this.audio.ended;
	}

	pause(): void {
		this.audio.pause();
	}

	seekTo(seconds: number): void {
		if (!this.seekable) {
			return;
		}
		if (this.transcode) return this.restartPipe(this.transcode, seconds);
		const clamped = Math.max(0, seconds);
		const dur = this.getDuration();
		this.audio.currentTime = dur > 0 ? Math.min(clamped, dur) : clamped;
	}

	private applyDeckVolume(): void {
		const engine = tryGetAudioEngine();
		if (engine?.isConnected()) {
			// Keep the `<audio>` element at unity so pre-volume VU/phase meters
			// never drop when the listener lowers volume; attenuate post-meter instead.
			this.audio.volume = 1;
			engine.setMasterVolume(this.pendingVolume);
		} else {
			this.audio.volume = volumePercentToGain(this.pendingVolume);
		}
	}

	setVolume(level: number): void {
		const clamped = Math.max(0, Math.min(100, level));
		this.pendingVolume = clamped;
		if (this.audio.src || tryGetAudioEngine()?.isConnected()) {
			this.applyDeckVolume();
		}
	}

	/**
	 * A paused transcode gives up its pipe, so the server converts nothing for a song nobody hears.
	 * It stays where it is; the next seek, which has to come before it plays, starts a new one there.
	 */
	dropPipe(): void {
		if (!this.transcode || !this.seekable || !this.loaded || !this.audio.src) return;
		this.pipeStart = this.getCurrentTime();
		this.asking = null;
		this.clearStallTimeout();
		// No address, rather than an empty one, which the element would report as a failure.
		clearAudioElement(this.audio);
		this.emitStateChange('paused');
	}

	/** Whether the sound at this spot is here already: going there waits for nothing. Never a pipe's. */
	isLoaded(seconds: number): boolean {
		if (this.transcode) return false;
		const { buffered } = this.audio;
		for (let i = 0; i < buffered.length; i++) {
			if (seconds >= buffered.start(i) && seconds < buffered.end(i)) return true;
		}
		return false;
	}

	getCurrentTime(): number {
		const current = this.audio.currentTime;
		return this.pipeStart + (Number.isFinite(current) ? current : 0);
	}

	getDuration(): number {
		if (this.transcode?.duration) return this.transcode.duration;
		const total = this.audio.duration;
		// A pipe's own length is what was left of the track from where it started.
		return Number.isFinite(total) ? this.pipeStart + total : 0;
	}

	destroy(): void {
		this.destroyed = true;
		this.clearLoadTimeout();
		this.clearStallTimeout();
		this.pendingLoadCancel?.();
		this.pendingLoadCancel = null;
		this.rejectLoad = null;
		this.cleanupListeners();
		// A deck another source holds now is left alone.
		if (this.lease.held()) {
			clearAudioElement(this.audio);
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

	isSeekable(): boolean {
		return this.seekable;
	}

	/**
	 * Every failure ends here: the server is asked why, then it is reported,
	 * once. The element reads a refused stream as one it cannot decode, and a
	 * stall or a load that never came say nothing of the server at all.
	 */
	private async fail(code: string, message: string): Promise<void> {
		if (this.asking) return;
		const asking = (this.asking = Symbol());
		const failed = this.audio.src;
		this.clearStallTimeout();
		this.emitStateChange('error');
		const refusal = failed ? await this.whyRefused?.(failed) : null;
		if (this.destroyed || this.asking !== asking) return;
		this.emitError(refusal ? STREAM_REFUSED : code, refusal ?? message);
		this.rejectLoad?.(new Error(message));
	}

	/** The address of a pipe that starts at `seconds`, which the position then counts from. */
	private pipeFrom(transcode: LiveTranscode, seconds: number): string {
		// A pipe started at the very end would answer nothing and read as a failure.
		const last = transcode.duration > 1 ? transcode.duration - 1 : Infinity;
		this.pipeStart = Math.min(Math.max(0, seconds), last);
		return transcode.urlAt(this.pipeStart);
	}

	private restartPipe(transcode: LiveTranscode, seconds: number): void {
		const wasPlaying = !this.audio.paused;
		this.asking = null;
		this.audio.src = this.pipeFrom(transcode, seconds);
		this.applyDeckVolume();
		this.audio.load();
		if (wasPlaying) this.play();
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

	private startStallTimeout(): void {
		// A preloaded deck waits for its turn and a paused one for its listener;
		// neither has stalled, and a stall's retry would play it.
		if (!this.started || this.audio.paused) return;
		this.clearStallTimeout();
		this.stallTimeoutHandle = setTimeout(() => {
			if (this.destroyed || this.audio.paused) return;
			void this.fail('NETWORK_STALL', `Playback stalled for ${STALL_TIMEOUT_MS}ms`);
		}, STALL_TIMEOUT_MS);
	}

	private clearLoadTimeout(): void {
		if (!this.loadTimeout) return;
		clearTimeout(this.loadTimeout);
		this.loadTimeout = null;
	}

	private clearStallTimeout(): void {
		if (!this.stallTimeoutHandle) return;
		clearTimeout(this.stallTimeoutHandle);
		this.stallTimeoutHandle = null;
	}

	private async playWithEngineResume(): Promise<void> {
		claimPlaybackSession();
		// Waits only for a context that is not running, so a deck started on time plays at once.
		const engine = tryGetAudioEngine();
		if (engine && !engine.running) {
			try {
				await resumeAudioEngine();
			} catch {
				// Keep native playback attempt alive even if Web Audio resume fails.
			}
		}
		try {
			await this.audio.play();
			this.lease.played();
		} catch (err: unknown) {
			const name = err instanceof DOMException || err instanceof Error ? err.name : '';
			// A new load interrupted this play: a seek or a track change, not a failure.
			if (name === 'AbortError') return;
			if (name === 'NotAllowedError') {
				this.emitStateChange('error');
				this.emitError(AUTOPLAY_BLOCKED, 'Playback failed. Browser may be blocking autoplay.');
				return;
			}
			// A load that failed rejects this too, in the same moment: its own error says more.
			if (this.destroyed || this.audio.error) return;
			void this.fail('PLAY_FAILED', `Playback failed (${name || 'unknown error'}).`);
		}
	}

	private emitStateChange(state: PlaybackState): void {
		this.currentState = state;
		this.stateCallbacks.forEach((cb) => cb(state));
	}

	private emitError(code: string, message: string): void {
		this.errorCallbacks.forEach((cb) => cb({ code, message }));
	}

	private getMediaErrorMessage(code: number): string {
		switch (code) {
			case 1:
				return 'MEDIA_ERR_ABORTED: Playback was aborted';
			case 2:
				return 'MEDIA_ERR_NETWORK: A network error occurred';
			case 3:
				return 'MEDIA_ERR_DECODE: Decoding failed due to corruption or unsupported features';
			case 4:
				return 'MEDIA_ERR_SRC_NOT_SUPPORTED: Audio source is not supported';
			default:
				return 'Unknown media error';
		}
	}
}
