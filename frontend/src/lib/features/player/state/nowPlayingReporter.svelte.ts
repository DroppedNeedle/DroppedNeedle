import { untrack } from 'svelte';
import { api } from '$lib/api/client';
import { ApiError } from '$lib/api/errors';
import { v3 } from '$lib/api/v3/endpoint';
import type { PlaybackState } from '$lib/features/player/playback/types';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { muxEventStream } from '$lib/queries/events/MuxEventStream';
import { heardServerTime } from '$lib/utils/serverClock';

// The web player reports presence only for native content. jellyfin/navidrome/plex
// playback is surfaced to other users by the server-side poll of those upstream
// servers, so reporting it here too would show a duplicate card.
const REPORTED_SOURCES = new Set(['local', 'youtube']);
const HEARTBEAT_MS = 5_000;
// While paused and visible, keep presence alive at 30 s (under the server's 45 s TTL)
// for at most 5 minutes, then clear presence so idle tabs send zero requests.
const PAUSED_HEARTBEAT_MS = 30_000;
const PAUSED_HOLD_MS = 5 * 60_000;
// A hung server must not be left holding a connection per beat: a browser
// has six to a host over HTTP/1.1, and then nothing else gets out.
const LIMIT = { timeoutMs: HEARTBEAT_MS };
// While beats fail, the wait between them doubles up to one of these. A server
// that is down is asked often, as an answered beat is what reopens the event
// stream. One that refuses is left alone: a page that keeps its pace looks like
// an attack to a tool that reads the proxy's log, and stays banned.
const LONGEST_WAIT_MS = 30_000;
const LONGEST_REFUSED_WAIT_MS = 5 * 60_000;

function isPausedState(state: PlaybackState): boolean {
	return state === 'paused' || state === 'ended';
}

function isTabHidden(): boolean {
	return typeof document !== 'undefined' && document.hidden;
}

export function createNowPlayingReporter() {
	let stopRoot: (() => void) | null = null;
	let timer: ReturnType<typeof setTimeout> | undefined;
	let cleared = true;
	// A restored song this tab has not played says nothing: it would show the
	// person as paused, and fight the beats of the tab that is playing.
	let played = false;
	// Beats failed in a row, and when the next one may go out.
	let failures = 0;
	let nextBeatAt = 0;
	// Wall-clock start of the current paused hold window, and whether it expired.
	let pausedSince: number | null = null;
	let pausedCapped = false;
	// When a beat was last due, sent or held back: the paused schedule counts
	// from it, and would spin if a beat held back did not count.
	let lastBeatAt = 0;

	function reportable(): boolean {
		const np = playerStore.nowPlaying;
		const state = playerStore.playbackState;
		return (
			!!np &&
			!np.isPreview &&
			np.sourceType !== 'preview' &&
			!!np.trackName &&
			REPORTED_SOURCES.has(np.sourceType) &&
			state !== 'idle' &&
			// A shared queue goes on past a song that fails here, and its keeper has to
			// hear of it: without beats nobody would notice that the stream died.
			(state !== 'error' || !!playerStore.shared)
		);
	}

	function stopTimer(): void {
		if (timer !== undefined) {
			clearTimeout(timer);
			timer = undefined;
		}
	}

	function resetPauseWindow(): void {
		pausedSince = null;
		pausedCapped = false;
	}

	async function report(): Promise<void> {
		const np = playerStore.nowPlaying;
		if (!np || np.isPreview || np.sourceType === 'preview') return;
		const sentAt = Date.now();
		lastBeatAt = sentAt;
		if (sentAt < nextBeatAt) return;
		const state = playerStore.playbackState;
		// Set first: a beat that runs out of time may still have been taken.
		cleared = false;
		try {
			const newest = await api.v3.POST(
				v3('/api/v3/now-playing'),
				{
					track_name: np.trackName ?? '',
					artist_name: np.artistName ?? '',
					album_name: np.albumName ?? null,
					cover_url: np.coverUrl ?? '',
					source: np.sourceType,
					device: 'web',
					is_paused: isPausedState(state),
					progress_ms: Math.round(playerStore.progress * 1000),
					duration_ms: Math.round(playerStore.duration * 1000)
				},
				LIMIT
			);
			heardServerTime(newest.now_ms, sentAt);
			muxEventStream.heartbeatAnswered(newest);
			if (failures > 0) muxEventStream.serverBack();
			failures = nextBeatAt = 0;
		} catch (error) {
			// presence is best-effort; a dropped heartbeat just lets the entry TTL out
			const refused = error instanceof ApiError && error.status >= 400 && error.status < 500;
			const longest = refused ? LONGEST_REFUSED_WAIT_MS : LONGEST_WAIT_MS;
			nextBeatAt = sentAt + Math.min(HEARTBEAT_MS * 2 ** failures, longest);
			failures += 1;
		}
	}

	// Sent as the page goes away too, so it has to outlive the page. A page the
	// browser keeps and brings back goes on with its beats.
	async function clear(): Promise<void> {
		if (cleared) return;
		cleared = true;
		try {
			await api.v3.DELETE(v3('/api/v3/now-playing'), undefined, { ...LIMIT, keepalive: true });
		} catch {
			// best-effort
		}
	}

	function scheduleNext(): void {
		stopTimer();
		if (!reportable() || !played || playerStore.shared?.elsewhere) return;

		if (!isPausedState(playerStore.playbackState)) {
			timer = setTimeout(() => {
				timer = undefined;
				if (!reportable() || !played || playerStore.shared?.elsewhere) {
					void clear();
					return;
				}
				if (isPausedState(playerStore.playbackState)) {
					scheduleNext();
					return;
				}
				void report();
				scheduleNext();
			}, HEARTBEAT_MS);
			return;
		}

		// While hidden and paused, never send background presence heartbeats.
		if (pausedCapped || isTabHidden()) return;
		const since = pausedSince ?? Date.now();
		const remaining = PAUSED_HOLD_MS - (Date.now() - since);
		if (remaining <= 0) {
			pausedCapped = true;
			void clear();
			return;
		}

		const waitMs = Math.min(
			Math.max(0, PAUSED_HEARTBEAT_MS - Math.max(0, Date.now() - lastBeatAt)),
			remaining
		);
		timer = setTimeout(() => {
			timer = undefined;
			if (!reportable() || !played || playerStore.shared?.elsewhere) {
				void clear();
				return;
			}
			if (!isPausedState(playerStore.playbackState)) {
				resetPauseWindow();
				void report();
				scheduleNext();
				return;
			}
			if (isTabHidden()) return;
			if (pausedSince !== null && Date.now() - pausedSince >= PAUSED_HOLD_MS) {
				pausedCapped = true;
				void clear();
				return;
			}
			void report();
			scheduleNext();
		}, waitMs);
	}

	function onVisibilityChange(): void {
		if (!played || !reportable() || playerStore.shared?.elsewhere) return;
		if (!isPausedState(playerStore.playbackState)) return;
		if (isTabHidden()) {
			stopTimer();
			return;
		}
		if (pausedCapped) return;
		if (pausedSince !== null && Date.now() - pausedSince >= PAUSED_HOLD_MS) {
			pausedCapped = true;
			void clear();
			return;
		}
		if (timer === undefined) {
			if (Date.now() - lastBeatAt >= PAUSED_HEARTBEAT_MS) {
				void report();
			}
			scheduleNext();
		}
	}

	function start(): void {
		if (stopRoot) return;
		cleared = true;
		played = false;
		failures = nextBeatAt = 0;
		resetPauseWindow();
		window.addEventListener('pagehide', clear);
		if (typeof document !== 'undefined') {
			document.addEventListener('visibilitychange', onVisibilityChange);
		}
		stopRoot = $effect.root(() => {
			$effect(() => {
				if (playerStore.shared?.elsewhere) {
					// All of a person's pages share one card, and the page that plays keeps it.
					stopTimer();
					resetPauseWindow();
					cleared = true;
					played = false;
					return;
				}
				const hasSong = reportable();
				const paused = isPausedState(playerStore.playbackState);
				played ||= hasSong && playerStore.isPlaying;
				if (hasSong && played) {
					untrack(() => {
						if (!paused) {
							resetPauseWindow();
							void report();
							scheduleNext();
							return;
						}
						if (pausedSince === null) {
							pausedSince = Date.now();
							pausedCapped = false;
							// Send one final paused:true heartbeat immediately so live presence
							// flips out of playing, then hold on the slow bounded schedule.
							void report();
							scheduleNext();
							return;
						}
						if (!pausedCapped && !isTabHidden()) {
							if (Date.now() - pausedSince >= PAUSED_HOLD_MS) {
								pausedCapped = true;
								stopTimer();
								void clear();
							} else if (timer === undefined) {
								scheduleNext();
							}
						}
					});
				} else {
					stopTimer();
					resetPauseWindow();
					void clear();
				}
			});
		});
	}

	function stop(): void {
		stopRoot?.();
		stopRoot = null;
		window.removeEventListener('pagehide', clear);
		if (typeof document !== 'undefined') {
			document.removeEventListener('visibilitychange', onVisibilityChange);
		}
		stopTimer();
		resetPauseWindow();
		if (!cleared) void clear();
	}

	return { start, stop };
}

export const nowPlayingReporter = createNowPlayingReporter();
