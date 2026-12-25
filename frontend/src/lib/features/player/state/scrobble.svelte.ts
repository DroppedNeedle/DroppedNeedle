import { playerStore } from '$lib/features/player/state/player.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { queryClient } from '$lib/queries/QueryClient';
import { applyEffectsIn, playbackRecorded } from '$lib/queries/effects';
import { getScrobblePreferencesQueryOptions } from '$lib/features/profile/queries/scrobble-preferences.svelte';
import type { components } from '$lib/api/v3/openapi';
import type { PlayEnd, PlayedFrom, ReportableSource } from '$lib/features/player/playback/types';
import { NativeAudioSource } from '$lib/features/player/playback/NativeAudioSource';
import {
	reportPlaybackEvent,
	sendScrobbleNowPlaying,
	submitScrobble,
	type PlaybackEventRequest,
	type ScrobbleNowPlayingRequest,
	type ScrobbleSubmitRequest
} from '$lib/features/player/playback/playbackGateway';
import { playEndFrom } from '$lib/features/player/playback/playEnd';
import {
	makeTrackKey,
	accumulateStepMs,
	isLoopReset,
	shouldSendNowPlaying,
	shouldScrobble,
	scrobbleRetryDelayMs,
	formatServiceTooltip
} from '$lib/features/player/state/scrobbleHelpers';
import { registerUserSessionReset } from '$lib/utils/userSessionCleanup';

export type NowPlayingSubmission = ScrobbleNowPlayingRequest;
export type ScrobbleSubmission = ScrobbleSubmitRequest;
export type ScrobbleResponse = components['schemas']['ScrobbleResponse'];

type ScrobbleStatus = 'idle' | 'tracking' | 'scrobbled' | 'error';

// A playback heard for less than this is not reported as ended.
const MIN_PLAYBACK_EVENT_MS = 1000;

interface TrackState {
	trackKey: string;
	/** The player's play this state counts, so a song played again starts afresh. */
	playId: number;
	accumulatedMs: number;
	lastProgressS: number;
	/** Wall-clock timestamp of the last progress sample while playing. */
	lastTickAtMs: number;
	/** Whether playback was active at the last sample (false while paused/buffering). */
	playing: boolean;
	nowPlayingSent: boolean;
	scrobbled: boolean;
	startedAt: number;
	durationMs: number;
	submitFailures: number;
	nextSubmitAt: number;
	/** What is playing, as the player knew it when the play started. */
	play: CompletedPlay;
	playedFrom?: PlayedFrom;
	/** The play's submit was accepted: it counted as a play. */
	counted: boolean;
	/** How the play ended was sent, or the play was too short to send. */
	ended: boolean;
}

export function makeNowPlayingSubmission(
	artistName: string,
	trackName: string,
	albumName: string,
	durationMs: number,
	source: ReportableSource
): NowPlayingSubmission {
	return {
		track_name: trackName,
		artist_name: artistName,
		album_name: albumName,
		duration_ms: durationMs,
		source
	};
}

/** The finished play, as the player knew it. */
export interface CompletedPlay {
	artistName: string;
	trackName: string;
	albumName: string;
	sourceType: ReportableSource;
	trackSourceId?: string;
	recordingMbid?: string;
}

/**
 * A play from the library names its track, which the server files it
 * under. A play through any other source sends the recording that source
 * gave for the file, when it gave one.
 */
export function makeScrobbleSubmission(
	play: CompletedPlay,
	durationMs: number,
	timestamp: number
): ScrobbleSubmission {
	const body: ScrobbleSubmission = {
		track_name: play.trackName,
		artist_name: play.artistName,
		album_name: play.albumName,
		duration_ms: durationMs,
		timestamp,
		source: play.sourceType
	};
	if (play.sourceType === 'local') {
		if (play.trackSourceId) body.track_id = play.trackSourceId;
	} else if (play.recordingMbid) {
		body.mbid = play.recordingMbid;
	}
	return body;
}

/** How a play ended, as the web player reports it once it is over. */
export function makePlaybackEvent(
	play: CompletedPlay,
	heard: { startedAt: number; listenedMs: number; durationMs: number; counted: boolean },
	endedBy: PlayEnd,
	playedFrom: PlayedFrom | undefined
): PlaybackEventRequest {
	const body: PlaybackEventRequest = {
		track_name: play.trackName,
		artist_name: play.artistName,
		source: play.sourceType,
		started_at: heard.startedAt,
		listened_ms: Math.round(heard.listenedMs),
		ended_by: endedBy,
		came_from: playedFrom?.kind ?? 'unknown',
		counted: heard.counted
	};
	if (heard.durationMs > 0) body.duration_ms = heard.durationMs;
	if (playedFrom?.id) body.came_from_id = playedFrom.id;
	if (play.sourceType === 'local') {
		if (play.trackSourceId) body.track_id = play.trackSourceId;
	} else if (play.recordingMbid) {
		body.recording_mbid = play.recordingMbid;
	}
	return body;
}

function createScrobbleManager() {
	let status = $state<ScrobbleStatus>('idle');
	// A user is signed in: plays are tracked and recorded in their history.
	let active = $state(false);
	// Forwarding to Last.fm or ListenBrainz is on.
	let enabled = $state(false);
	let lastServiceDetail = $state<Record<string, { queued: boolean }> | null>(null);
	let track: TrackState | null = null;
	let progressInterval: ReturnType<typeof setInterval> | null = null;

	/** Reads the forwarding flag from the signed-in user's preferences query. */
	async function loadSettings(fresh: boolean): Promise<void> {
		active = true;
		const userId = authStore.user?.id;
		if (!userId) return;
		const options = getScrobblePreferencesQueryOptions(userId);
		let settings: components['schemas']['ScrobblePreferences'];
		try {
			settings = await queryClient.fetchQuery(fresh ? { ...options, staleTime: 0 } : options);
		} catch {
			return;
		}
		// A sign-out or another sign-in while this was in flight leaves the answer unused.
		if (!active || authStore.user?.id !== userId) return;
		enabled = !!(
			settings.scrobble_to_lastfm ||
			settings.scrobble_to_listenbrainz ||
			settings.scrobble_to_servers
		);
	}

	function stopInterval(): void {
		if (progressInterval) {
			clearInterval(progressInterval);
			progressInterval = null;
		}
	}

	async function sendNowPlaying(
		artistName: string,
		trackName: string,
		albumName: string,
		durationMs: number,
		source: ReportableSource
	): Promise<void> {
		try {
			const body = makeNowPlayingSubmission(artistName, trackName, albumName, durationMs, source);
			await sendScrobbleNowPlaying(body);
		} catch {
			status = 'error';
		}
	}

	async function sendScrobble(
		play: CompletedPlay,
		durationMs: number,
		timestamp: number
	): Promise<void> {
		try {
			const body = makeScrobbleSubmission(play, durationMs, timestamp);
			// This clock may be wrong: the server puts the start right by what it says now.
			const data = await submitScrobble({ ...body, sent_at_ms: Date.now() });
			lastServiceDetail = Object.fromEntries(
				Object.entries(data.services ?? {}).map(([k, v]) => [k, { queued: v.queued }])
			);
			if (data.accepted) {
				status = 'scrobbled';
				const uid = authStore.user?.id;
				if (uid) {
					void applyEffectsIn(queryClient, [playbackRecorded(uid)]).catch(() => {});
				}
			} else {
				status = 'error';
				throw new Error('Scrobble not accepted');
			}
		} catch (e) {
			status = 'error';
			lastServiceDetail = lastServiceDetail ?? null;
			throw e;
		}
	}

	/**
	 * Reports how the tracked play ended, once and with no retry. A play heard for under a
	 * second is not reported.
	 */
	function endPlay(endedBy: PlayEnd): void {
		const t = track;
		if (!t || t.ended) return;
		t.ended = true;
		if (t.accumulatedMs < MIN_PLAYBACK_EVENT_MS) return;
		const body = makePlaybackEvent(
			t.play,
			{
				startedAt: t.startedAt,
				listenedMs: t.accumulatedMs,
				durationMs: t.durationMs,
				counted: t.counted
			},
			endedBy,
			t.playedFrom
		);
		void (async () => {
			try {
				await reportPlaybackEvent({ ...body, sent_at_ms: Date.now() });
			} catch {
				// Sent once: a report that does not go is not tried again.
			}
		})();
	}

	function checkThresholds(play: CompletedPlay, sendNowPlayingFlag = true): void {
		if (!track) return;
		if (
			sendNowPlayingFlag &&
			enabled &&
			shouldSendNowPlaying(track.accumulatedMs, track.nowPlayingSent)
		) {
			track.nowPlayingSent = true;
			void sendNowPlaying(
				play.artistName,
				play.trackName,
				play.albumName,
				track.durationMs,
				play.sourceType
			);
		}

		if (
			Date.now() >= track.nextSubmitAt &&
			shouldScrobble(track.accumulatedMs, track.durationMs, track.scrobbled)
		) {
			track.scrobbled = true;
			const t = track;
			sendScrobble(play, t.durationMs, t.startedAt)
				.then(() => {
					t.counted = true;
				})
				.catch(() => {
					// Retried after a growing pause, a few times per play; then it stays failed.
					t.submitFailures += 1;
					const delay = scrobbleRetryDelayMs(t.submitFailures);
					if (delay === null) return;
					t.nextSubmitAt = Date.now() + delay;
					t.scrobbled = false;
				});
		}
	}

	/**
	 * Samples player progress against wall-clock elapsed time so throttled
	 * background/locked-phone intervals still count continuous listening while
	 * true seeks are rejected.
	 */
	function flushTick(requirePlaying = true, sendNowPlayingFlag = true): void {
		if (!track) return;
		const currentNp = playerStore.nowPlaying;
		if (
			!currentNp ||
			!currentNp.trackName ||
			currentNp.isPreview ||
			currentNp.sourceType === 'preview' ||
			track.playId !== playerStore.playId
		) {
			return;
		}
		if (requirePlaying && !playerStore.isPlaying) return;

		const progressS = playerStore.currentPosition();
		const currentDurationMs = Math.round(playerStore.duration * 1000);
		if (currentDurationMs > 0 && track.durationMs === 0) {
			track.durationMs = currentDurationMs;
		}

		const nowMs = Date.now();
		const wallElapsedS = (nowMs - track.lastTickAtMs) / 1000;
		const prevProgressS = track.lastProgressS;
		const deltaS = progressS - prevProgressS;
		track.lastProgressS = progressS;
		track.lastTickAtMs = nowMs;

		if (isLoopReset(prevProgressS, progressS, track.durationMs)) {
			endPlay('finished');
			track.counted = false;
			track.ended = false;
			track.accumulatedMs = 0;
			track.scrobbled = false;
			track.nowPlayingSent = false;
			track.startedAt = Math.floor(nowMs / 1000);
			track.submitFailures = 0;
			track.nextSubmitAt = 0;
			status = 'tracking';
			lastServiceDetail = null;
			return;
		}

		track.accumulatedMs += accumulateStepMs(
			deltaS,
			wallElapsedS,
			track.accumulatedMs,
			track.durationMs
		);

		checkThresholds(
			{
				artistName: currentNp.artistName,
				trackName: currentNp.trackName,
				albumName: currentNp.albumName,
				sourceType: currentNp.sourceType,
				trackSourceId: currentNp.trackSourceId,
				recordingMbid: currentNp.recordingMbid
			},
			sendNowPlayingFlag
		);
	}

	/**
	 * Flushes listening remaining on an outgoing play when the player moves on
	 * or stops before the throttled interval fires. Uses the outgoing track's
	 * real final position (preserving crossfades, Smart Fades, and skips) and
	 * falls back to track duration only when finished with no captured position.
	 */
	function flushOutgoingTrack(t: TrackState, endedBy: PlayEnd): void {
		if (!t.playing) return;
		const captured = playerStore.playEndProgress;
		const endS =
			typeof captured === 'number' && Number.isFinite(captured)
				? captured
				: endedBy === 'finished' && t.durationMs > 0
					? t.durationMs / 1000
					: null;
		t.playing = false;
		if (endS === null) return;
		const nowMs = Date.now();
		const wallElapsedS = (nowMs - t.lastTickAtMs) / 1000;
		const deltaS = endS - t.lastProgressS;
		t.lastProgressS = endS;
		t.lastTickAtMs = nowMs;
		t.accumulatedMs += accumulateStepMs(deltaS, wallElapsedS, t.accumulatedMs, t.durationMs);
		checkThresholds(t.play, false);
	}

	if (typeof window !== 'undefined') {
		// Leaving the page ends what plays. A page kept to come back to keeps its play,
		// which goes on, and is reported, when the page returns.
		window.addEventListener('pagehide', (event) => {
			if (event.persisted) return;
			if (track?.playing && track.playId === playerStore.playId) {
				flushTick(false, false);
				track.playing = false;
			}
			endPlay(playEndFrom(playerStore.playbackState, 'stopped'));
		});
	}

	if (typeof document !== 'undefined') {
		document.addEventListener('visibilitychange', () => {
			if (track?.playing && track.playId === playerStore.playId) {
				flushTick(true);
			}
		});
	}

	$effect.root(() => {
		$effect(() => {
			const source = playerStore.currentSource;
			if (!active || !(source instanceof NativeAudioSource)) return;
			const audio = source.lease.element;
			const onSeeked = () => {
				if (audio.error) return;
				if (track?.playing && track.playId === playerStore.playId) flushTick(true);
			};
			const onPause = () => {
				if (audio.ended) return;
				if (!track?.playing || track.playId !== playerStore.playId) return;
				if (audio.error) {
					track.playing = false;
					return;
				}
				flushTick(false);
				track.playing = false;
			};
			const onEnded = () => {
				if (track?.playing && track.playId === playerStore.playId) {
					flushTick(false, false);
					track.playing = false;
				}
			};
			audio.addEventListener('seeked', onSeeked);
			audio.addEventListener('pause', onPause);
			audio.addEventListener('ended', onEnded);
			return () => {
				audio.removeEventListener('seeked', onSeeked);
				audio.removeEventListener('pause', onPause);
				audio.removeEventListener('ended', onEnded);
			};
		});

		$effect(() => {
			const np = playerStore.nowPlaying;
			const isPlaying = playerStore.isPlaying;
			const playbackState = playerStore.playbackState;
			// Read on every run, so a new play ends the one before at once.
			const playId = playerStore.playId;

			if (!active) {
				track = null;
				if (status !== 'idle') status = 'idle';
				stopInterval();
				return;
			}

			// The player moved on to another play, or has none.
			const isPreview = Boolean(np?.isPreview || np?.sourceType === 'preview');
			if (track && (track.playId !== playId || !np?.trackName || isPreview)) {
				flushOutgoingTrack(track, playerStore.playEnd);
				endPlay(playerStore.playEnd);
			}

			if (!np || isPreview || np.sourceType === 'preview') {
				// 30s previews are tastes, not listens: never scrobbled or recorded as plays.
				track = null;
				if (status !== 'idle') {
					status = 'idle';
					if (!np) lastServiceDetail = null;
				}
				stopInterval();
				return;
			}

			if (!np.trackName || !np.artistName) {
				if (!np.trackName) {
					track = null;
					if (status !== 'idle') {
						status = 'idle';
						lastServiceDetail = null;
					}
				}
				stopInterval();
				return;
			}

			if (!isPlaying) {
				if (track && track.playing && track.playId === playId) {
					if (
						playbackState === 'paused' ||
						playbackState === 'ended' ||
						playbackState === 'buffering'
					) {
						flushTick(false, playbackState !== 'ended');
					} else if (
						playbackState === 'loading' &&
						playerStore.currentPosition() > track.lastProgressS
					) {
						flushTick(false);
					}
					track.playing = false;
				}
				stopInterval();
				return;
			}

			const currentKey = makeTrackKey(np.artistName, np.trackName);
			const durationMs = Math.round(playerStore.duration * 1000);
			const nowMs = Date.now();

			if (!track || track.trackKey !== currentKey || track.playId !== playId) {
				// The same play under other names: it moved to another source, which only a failed
				// source does.
				endPlay('failed');
				track = {
					trackKey: currentKey,
					playId,
					accumulatedMs: 0,
					lastProgressS: playerStore.currentPosition(),
					lastTickAtMs: nowMs,
					playing: true,
					nowPlayingSent: false,
					scrobbled: false,
					startedAt: Math.floor(nowMs / 1000),
					durationMs,
					submitFailures: 0,
					nextSubmitAt: 0,
					play: {
						artistName: np.artistName,
						trackName: np.trackName,
						albumName: np.albumName,
						sourceType: np.sourceType,
						trackSourceId: np.trackSourceId,
						recordingMbid: np.recordingMbid
					},
					playedFrom: np.playedFrom,
					counted: false,
					ended: false
				};
				status = 'tracking';
				lastServiceDetail = null;
			} else if (!track.playing) {
				// Resuming after pause/buffering: anchor wall-clock ticking to the resume moment.
				track.playing = true;
				track.lastProgressS = playerStore.currentPosition();
				track.lastTickAtMs = nowMs;
			}

			if (progressInterval) {
				clearInterval(progressInterval);
			}

			progressInterval = setInterval(() => {
				flushTick(true);
			}, 1000);

			return stopInterval;
		});
	});

	return {
		get status() {
			return status;
		},
		get enabled() {
			return enabled;
		},
		get tooltip() {
			return formatServiceTooltip(status, lastServiceDetail);
		},
		init: () => loadSettings(false),
		refreshSettings: () => loadSettings(true),
		reset(): void {
			// clear per-user scrobble state on user switch/logout so the client gate +
			// tooltip never reflect the wrong user. A play started before
			// sign-out is dropped, never submitted under the next session.
			active = false;
			track = null;
			stopInterval();
			enabled = false;
			status = 'idle';
			lastServiceDetail = null;
		}
	};
}

export const scrobbleManager = createScrobbleManager();
registerUserSessionReset(() => scrobbleManager.reset());

export { formatServiceTooltip };
