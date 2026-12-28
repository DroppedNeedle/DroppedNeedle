/**
 * Live playback telemetry for the currently playing track and Web Audio
 * context: transcode target format, ReplayGain decision, AudioContext sample
 * rate & state, Smart Fade window, and 80-bin waveform peak envelope.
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

function extractPeaks(loudness: TrackLoudness | null): readonly number[] | null {
	const peaks = loudness?.waveform_peaks;
	return Array.isArray(peaks) && peaks.length > 0 ? peaks : null;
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
	let unsubscribeEngine: (() => void) | null = null;

	const waveformPeaks = $derived<readonly number[] | null>(extractPeaks(currentLoudness));

	const activeFadeZone = $derived.by<ActiveFadeZone | null>(() => {
		const { seconds, smart } = crossfade.inForce;
		if (!smart || seconds <= 0 || !currentEdges || currentDuration <= 0) return null;
		const end = Math.min(currentEdges.soundEnd, currentDuration);
		const start = Math.max(currentEdges.fadeStart, end - seconds, end - currentDuration / 3);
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

		attachEngine(engine: AudioEngine | null): void {
			unsubscribeEngine?.();
			unsubscribeEngine = null;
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
		}
	};
}

export const playbackTelemetry = createPlaybackTelemetry();
