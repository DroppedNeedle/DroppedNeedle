import { untrack } from 'svelte';
import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import { playerStore } from '$lib/features/player/state/player.svelte';

// The web player reports presence only for native content. jellyfin/navidrome/plex
// playback is surfaced to other users by the server-side poll of those upstream
// servers, so reporting it here too would show a duplicate card.
const REPORTED_SOURCES = new Set(['local', 'youtube']);
const HEARTBEAT_MS = 5_000;

export function createNowPlayingReporter() {
	let stopRoot: (() => void) | null = null;
	let timer: ReturnType<typeof setInterval> | undefined;
	let cleared = true;

	function reportable(): boolean {
		const np = playerStore.nowPlaying;
		const state = playerStore.playbackState;
		return (
			!!np &&
			!np.isPreview &&
			!!np.trackName &&
			REPORTED_SOURCES.has(np.sourceType) &&
			state !== 'idle' &&
			state !== 'error'
		);
	}

	function stopTimer(): void {
		if (timer !== undefined) {
			clearInterval(timer);
			timer = undefined;
		}
	}

	async function report(): Promise<void> {
		const np = playerStore.nowPlaying;
		if (!np) return;
		const state = playerStore.playbackState;
		try {
			await api.v3.POST(v3('/api/v3/now-playing'), {
				track_name: np.trackName ?? '',
				artist_name: np.artistName ?? '',
				album_name: np.albumName ?? null,
				cover_url: np.coverUrl ?? '',
				source: np.sourceType,
				device: 'web',
				is_paused: state === 'paused' || state === 'buffering' || state === 'loading',
				progress_ms: Math.round(playerStore.progress * 1000),
				duration_ms: Math.round(playerStore.duration * 1000),
				// A library song names its track, so a Jam's timeline can follow it.
				track_id: np.sourceType === 'local' ? (np.trackSourceId ?? null) : null
			});
			cleared = false;
		} catch {
			// presence is best-effort; a dropped heartbeat just lets the entry TTL out
		}
	}

	async function clear(): Promise<void> {
		if (cleared) return;
		cleared = true;
		try {
			await api.v3.DELETE(v3('/api/v3/now-playing'));
		} catch {
			// best-effort
		}
	}

	function start(): void {
		if (stopRoot) return;
		cleared = true;
		stopRoot = $effect.root(() => {
			$effect(() => {
				if (reportable()) {
					untrack(() => {
						void report();
						if (timer === undefined) {
							timer = setInterval(() => {
								if (reportable()) {
									void report();
								} else {
									stopTimer();
									void clear();
								}
							}, HEARTBEAT_MS);
						}
					});
				} else {
					stopTimer();
					void clear();
				}
			});
		});
	}

	function stop(): void {
		stopRoot?.();
		stopRoot = null;
		stopTimer();
		if (!cleared) void clear();
	}

	/** Reports at once, rather than at the next beat, while reporting at all. */
	function reportNow(): void {
		if (timer !== undefined && reportable()) void report();
	}

	return { start, stop, reportNow };
}

export const nowPlayingReporter = createNowPlayingReporter();
