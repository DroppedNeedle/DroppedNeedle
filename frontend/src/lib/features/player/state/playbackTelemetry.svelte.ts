/**
 * Live playback telemetry for the currently playing track and Web Audio
 * context: transcode target format, ReplayGain decision, AudioContext sample
 * rate & state, Smart Fade window, and 80-bin peak + 80-bin perceptual RMS
 * dual-envelope waveform (packed as 160 bins when RMS is present so SeekBar
 * callers render dual-envelope automatically).
 *
 * Rides entirely on data the player already fetches (`/loudness`, `/conversion`,
 * `AudioEngine`) with zero extra network requests.
 */
import type { AudioEngine } from '$lib/features/player/playback/audioEngine';
import { MIN_FADE_S, type SoundEdges } from '$lib/features/player/playback/fadeWindow';
import type { LevelDecision } from '$lib/features/player/playback/levelling';
import type { TranscodeFormat } from '$lib/features/player/playback/transcodeTarget';
import type { EffectiveTranscodeBitrates } from '$lib/features/player/queries/conversion';
import type { TrackLoudness } from '$lib/features/player/queries/loudness';
import { crossfade } from './crossfade.svelte';

export interface ActiveFadeZone {
	readonly start: number;
	readonly end: number;
}

function extractDualEnvelope(loudness: TrackLoudness | null): readonly number[] | null {
	const peaks = loudness?.waveform_peaks;
	if (!Array.isArray(peaks) || peaks.length === 0) return null;
	const rms = loudness?.waveform_rms;
	if (Array.isArray(rms) && rms.length === peaks.length) {
		return [...peaks, ...rms];
	}
	return peaks;
}

function createPlaybackTelemetry() {
	let transcodeFormat = $state<TranscodeFormat | null>(null);
	let transcodeBitrates = $state<EffectiveTranscodeBitrates | null>(null);
	let replayGain = $state<LevelDecision | null>(null);
	let audioContextSampleRate = $state<number | null>(null);
	let audioContextState = $state<AudioContextState | null>(null);
	let currentLoudness = $state.raw<TrackLoudness | null>(null);
	let currentEdges = $state.raw<SoundEdges | null>(null);
	let currentDuration = $state(0);
	let monoSource = $state(false);
	let hasNextTrack = $state(false);
	let nextFollowsOnAlbum = $state(false);
	let engineGeneration = $state(0);
	let unsubscribeEngine: (() => void) | null = null;

	const waveformPeaks = $derived<readonly number[] | null>(extractDualEnvelope(currentLoudness));

	const activeFadeZone = $derived.by<ActiveFadeZone | null>(() => {
		const { seconds, smart, insideAlbums } = crossfade.inForce;
		if (!smart || seconds <= 0 || currentDuration <= 0) return null;
		// Never paint a Smart Fade zone on the last track of the queue or between
		// consecutive tracks on an album when `Crossfade inside albums` is off.
		if (!hasNextTrack || (nextFollowsOnAlbum && !insideAlbums)) return null;
		const end = currentEdges ? Math.min(currentEdges.soundEnd, currentDuration) : currentDuration;
		const fadeFloor = currentEdges ? currentEdges.fadeStart : 0;
		const start = Math.max(fadeFloor, end - seconds, end - currentDuration / 3);
		return end - start >= MIN_FADE_S ? { start, end } : null;
	});

	return {
		get transcodeFormat(): TranscodeFormat | null {
			return transcodeFormat;
		},
		get transcodeBitrates(): EffectiveTranscodeBitrates | null {
			return transcodeBitrates;
		},
		get replayGain(): LevelDecision | null {
			return replayGain;
		},
		get audioContextSampleRate(): number | null {
			return audioContextSampleRate;
		},
		get audioContextState(): AudioContextState | null {
			return audioContextState;
		},
		get engineGeneration(): number {
			return engineGeneration;
		},
		get activeFadeZone(): ActiveFadeZone | null {
			return activeFadeZone;
		},
		get waveformPeaks(): readonly number[] | null {
			return waveformPeaks;
		},
		get currentLoudness(): TrackLoudness | null {
			return currentLoudness;
		},
		get monoSource(): boolean {
			return monoSource;
		},
		get hasNextTrack(): boolean {
			return hasNextTrack;
		},
		get nextFollowsOnAlbum(): boolean {
			return nextFollowsOnAlbum;
		},

		attachEngine(engine: AudioEngine | null): void {
			unsubscribeEngine?.();
			unsubscribeEngine = null;
			engineGeneration += 1;
			if (!engine) {
				audioContextState = null;
				audioContextSampleRate = null;
				return;
			}
			audioContextState = engine.state;
			audioContextSampleRate = engine.sampleRate;
			unsubscribeEngine = engine.onStateChange((state, rate) => {
				audioContextState = state;
				audioContextSampleRate = rate;
			});
		},

		setTranscodeFormat(format: TranscodeFormat | null): void {
			transcodeFormat = format;
		},

		setTranscodeBitrates(bitrates: EffectiveTranscodeBitrates | null): void {
			transcodeBitrates = bitrates;
		},

		setLoudness(loudness: TrackLoudness | null, edges: SoundEdges | null): void {
			currentLoudness = loudness;
			currentEdges = edges;
		},

		setReplayGain(decision: LevelDecision | null): void {
			replayGain = decision;
		},

		setDuration(duration: number): void {
			currentDuration = duration > 0 ? duration : 0;
		},

		setMonoSource(isMono: boolean): void {
			monoSource = isMono;
		},

		setFadeContext(hasNext: boolean, followsOnAlbum: boolean): void {
			hasNextTrack = hasNext;
			nextFollowsOnAlbum = followsOnAlbum;
		},

		clearTrack(): void {
			currentLoudness = null;
			currentEdges = null;
			currentDuration = 0;
			replayGain = null;
		},

		reset(): void {
			transcodeFormat = null;
			transcodeBitrates = null;
			replayGain = null;
			currentLoudness = null;
			currentEdges = null;
			currentDuration = 0;
			monoSource = false;
			hasNextTrack = false;
			nextFollowsOnAlbum = false;
		}
	};
}

export const playbackTelemetry = createPlaybackTelemetry();
