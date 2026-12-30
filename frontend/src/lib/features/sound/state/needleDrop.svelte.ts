/**
 * 10-second non-destructive Needle-Drop audition for the 2D Sound Map.
 * Plays a short snippet directly from the local stream URL via an unrouted
 * HTMLAudioElement, claiming audioFocus without touching playerStore.queue,
 * scrobbles, or playback history. Zero blob: URLs, strict CSP safe.
 */
import { streamUrlFor } from '$lib/features/player/playback/streamUrl';
import { audioFocus } from '$lib/features/player/state/audioFocus.svelte';
import { registerUserSessionReset } from '$lib/utils/userSessionCleanup';

const FOCUS_ID = 'sound-needle-drop';
const AUDITION_SECONDS = 10;
const TICK_MS = 100;

export interface NeedleDropTrack {
	trackId: string;
	title: string;
	artistName: string;
	albumId: string;
	durationSeconds?: number | null;
}

function createNeedleDrop() {
	let active = $state<NeedleDropTrack | null>(null);
	let loading = $state(false);
	let progress = $state(0);

	let audio: HTMLAudioElement | null = null;
	let stopTimer: ReturnType<typeof setTimeout> | null = null;
	let tickTimer: ReturnType<typeof setInterval> | null = null;
	let startedAt = 0;
	let session = 0;

	function clearTimers(): void {
		if (stopTimer) {
			clearTimeout(stopTimer);
			stopTimer = null;
		}
		if (tickTimer) {
			clearInterval(tickTimer);
			tickTimer = null;
		}
	}

	function stopInternal(): void {
		session += 1;
		clearTimers();
		if (audio) {
			audio.onloadedmetadata = null;
			audio.onplaying = null;
			audio.onended = null;
			audio.onerror = null;
			audio.pause();
			audio.removeAttribute('src');
			audio.load();
		}
		active = null;
		loading = false;
		progress = 0;
	}

	function stop(): void {
		stopInternal();
		audioFocus.release(FOCUS_ID);
	}

	async function start(track: NeedleDropTrack): Promise<void> {
		if (!track.trackId) return;
		stopInternal();
		const mySession = session;
		audioFocus.claim(FOCUS_ID, stop);

		active = track;
		loading = true;
		progress = 0;

		if (!audio) {
			audio = new Audio();
			audio.preload = 'auto';
		}

		const url = streamUrlFor({ sourceType: 'local', trackSourceId: track.trackId });
		if (!url) {
			stop();
			return;
		}

		const el = audio;
		const targetStart =
			track.durationSeconds && track.durationSeconds > 24
				? Math.min(Math.round(track.durationSeconds * 0.3), track.durationSeconds - 14)
				: 0;

		el.volume = 0.78;
		el.src = url;
		el.onloadedmetadata = () => {
			if (mySession !== session) return;
			const dur = Number.isFinite(el.duration) && el.duration > 24 ? el.duration : 0;
			const seek = dur > 0 ? Math.min(Math.round(dur * 0.3), dur - 14) : targetStart;
			if (seek > 0) {
				try {
					el.currentTime = seek;
				} catch {
					// If not seekable yet, play from 0 cleanly.
				}
			}
		};
		el.onplaying = () => {
			if (mySession !== session) return;
			loading = false;
			startedAt = Date.now();
			clearTimers();
			tickTimer = setInterval(() => {
				if (mySession !== session) return;
				const elapsed = (Date.now() - startedAt) / 1000;
				progress = Math.min(1, elapsed / AUDITION_SECONDS);
				if (elapsed >= AUDITION_SECONDS - 1.2) {
					const left = Math.max(0, AUDITION_SECONDS - elapsed);
					el.volume = Math.max(0, 0.78 * (left / 1.2));
				}
			}, TICK_MS);
			stopTimer = setTimeout(() => {
				if (mySession === session) stop();
			}, AUDITION_SECONDS * 1000);
		};
		el.onended = () => {
			if (mySession === session) stop();
		};
		el.onerror = () => {
			if (mySession === session) stop();
		};

		try {
			await el.play();
		} catch {
			if (mySession === session) stop();
		}
	}

	return {
		get active(): NeedleDropTrack | null {
			return active;
		},
		get loading(): boolean {
			return loading;
		},
		get progress(): number {
			return progress;
		},
		start,
		stop
	};
}

export const soundNeedleDrop = createNeedleDrop();
registerUserSessionReset(() => soundNeedleDrop.stop());
