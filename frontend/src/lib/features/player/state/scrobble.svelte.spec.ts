import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushSync } from 'svelte';
import type {
	LocalTrackInfo,
	NowPlaying,
	PlayEnd,
	PlaybackSource,
	PlaybackState
} from '$lib/features/player/playback/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { NativeAudioSource } from '$lib/features/player/playback/NativeAudioSource';
import type { ScrobbleSubmitRequest } from '$lib/features/player/playback/playbackGateway';
import { buildQueueItemsFromLocal } from '$lib/features/player/playback/queueHelpers';
import { queryClient } from '$lib/queries/QueryClient';
import { buildNowPlayingMetadata } from './playerSourceResolver';
import type { scrobbleManager as ScrobbleManager } from './scrobble.svelte';

const h = vi.hoisted(() => ({
	settings: vi.fn(),
	submit: vi.fn(),
	event: vi.fn(),
	nowPlaying: vi.fn()
}));

const player = $state<{
	now: NowPlaying | null;
	playing: boolean;
	playId: number;
	playbackState: PlaybackState;
	currentSource: PlaybackSource | null;
}>({
	now: null,
	playing: false,
	playId: 0,
	playbackState: 'playing',
	currentSource: null
});
let progress = 0;
let playEnd: PlayEnd = 'stopped';
let playEndProgress: number | null = null;

vi.mock('$lib/api/client', () => ({ api: { v3: { GET: h.settings } } }));
vi.mock('$lib/features/player/playback/playbackGateway', () => ({
	submitScrobble: h.submit,
	reportPlaybackEvent: h.event,
	sendScrobbleNowPlaying: h.nowPlaying
}));
vi.mock('$lib/utils/userSessionCleanup', () => ({ registerUserSessionReset: () => () => {} }));
vi.mock('$lib/features/player/state/player.svelte', () => ({
	playerStore: {
		get nowPlaying() {
			return player.now;
		},
		get isPlaying() {
			return player.playing;
		},
		get playId() {
			return player.playId;
		},
		get playEnd() {
			return playEnd;
		},
		get playEndProgress() {
			return playEndProgress;
		},
		get currentSource() {
			return player.currentSource;
		},
		get playbackState() {
			return player.playbackState;
		},
		get progress() {
			return progress;
		},
		currentPosition() {
			const t = player.currentSource?.getCurrentTime();
			return t !== undefined && Number.isFinite(t) && t > 0 ? t : progress;
		},
		get duration() {
			return 200;
		}
	}
}));

const localPlay: NowPlaying = {
	albumId: 'album-1',
	albumName: 'Album',
	artistName: 'Artist',
	coverUrl: null,
	sourceType: 'local',
	trackSourceId: 'track-1',
	trackName: 'Song'
};

let manager: typeof ScrobbleManager;

async function listen(seconds: number): Promise<void> {
	for (let second = 0; second < seconds; second++) {
		progress += 1;
		await vi.advanceTimersByTimeAsync(1000);
	}
}

describe('web player plays with forwarding off', () => {
	beforeAll(async () => {
		// Imported here so the player mock's state exists before the manager's effect reads it.
		({ scrobbleManager: manager } = await import('./scrobble.svelte'));
	});

	beforeEach(async () => {
		vi.useFakeTimers();
		h.settings.mockResolvedValue({ scrobble_to_lastfm: false, scrobble_to_listenbrainz: false });
		h.submit.mockResolvedValue({ accepted: true, services: {} });
		await manager.refreshSettings();
		progress = 0;
		playEnd = 'stopped';
		playEndProgress = null;
		player.currentSource = null;
		player.now = { ...localPlay };
		player.playing = true;
		player.playbackState = 'playing';
		flushSync();
	});

	afterEach(() => {
		player.now = null;
		player.playing = false;
		player.currentSource = null;
		playEndProgress = null;
		manager.reset();
		authStore.clear();
		queryClient.clear();
		flushSync();
		vi.useRealTimers();
		vi.clearAllMocks();
	});

	it('records a local play past the threshold once, under its track', async () => {
		expect(manager.enabled).toBe(false);
		await listen(150);
		expect(h.submit).toHaveBeenCalledTimes(1);
		expect(h.submit.mock.calls[0][0]).toMatchObject({ track_id: 'track-1', source: 'local' });
		expect(h.nowPlaying).not.toHaveBeenCalled();
	});

	it('retries a failed submit three times with growing pauses, not every second', async () => {
		h.submit.mockRejectedValue(new Error('server unreachable'));
		await listen(200);
		expect(h.submit).toHaveBeenCalledTimes(4);
		// Each names the same start, and what this clock says as it goes: the server counts
		// them as one play, and files it by its own clock.
		const tries: ScrobbleSubmitRequest[] = h.submit.mock.calls.map(([body]) => body);
		const [{ timestamp, sent_at_ms: first }] = tries;
		expect(tries.map((body) => body.timestamp)).toEqual(Array(4).fill(timestamp));
		expect(tries.map((body) => body.sent_at_ms! - first!)).toEqual([0, 5_000, 15_000, 35_000]);
	});

	it('records the same song played again straight after as a second play', async () => {
		// A crossfade leaves the first play before its end, so only the player's new play tells them apart.
		await listen(150);
		player.playId += 1;
		progress = 0;
		flushSync();
		await listen(150);
		expect(h.submit).toHaveBeenCalledTimes(2);
	});

	it('drops the play when the user signs out mid-play', async () => {
		await listen(50);
		manager.reset();
		authStore.clear();
		queryClient.clear();
		flushSync();
		await listen(150);
		expect(h.submit).not.toHaveBeenCalled();
	});

	it('accumulates background-throttled listening via wall clock and flushes on visibilitychange and pause, while rejecting true seeks', async () => {
		// Simulate a backgrounded / locked-phone tab where setInterval did not fire for 45s,
		// then wakes on visibilitychange after 45s of continuous playback.
		vi.setSystemTime(Date.now() + 45_000);
		progress = 45;
		document.dispatchEvent(new Event('visibilitychange'));

		// Another 45s throttled interval flushed by locking/pausing from the lock screen.
		vi.setSystemTime(Date.now() + 45_000);
		progress = 90;
		player.playing = false;
		player.playbackState = 'paused';
		flushSync();
		expect(h.submit).not.toHaveBeenCalled();

		// Sit paused for 2 minutes, then resume and listen 15s (throttled) -> crosses 100s threshold!
		vi.setSystemTime(Date.now() + 120_000);
		player.playing = true;
		player.playbackState = 'playing';
		flushSync();

		// A true seek forward of 80s in 1s must NOT count toward scrobbling.
		progress = 170;
		await vi.advanceTimersByTimeAsync(1000);
		expect(h.submit).not.toHaveBeenCalled();

		// Continuous throttled listening of 15s after the seek reaches 105s total -> scrobbles!
		vi.setSystemTime(Date.now() + 15_000);
		progress = 185;
		document.dispatchEvent(new Event('visibilitychange'));
		await Promise.resolve();
		expect(h.submit).toHaveBeenCalledTimes(1);
	});

	it('flushes remaining throttled listening when a backgrounded track finishes and advances', async () => {
		// Listen 60s (under the 100s threshold for a 200s track), then tab is throttled for the last 140s
		// until the track finishes and advances straight to the next playId.
		vi.setSystemTime(Date.now() + 60_000);
		progress = 60;
		document.dispatchEvent(new Event('visibilitychange'));
		expect(h.submit).not.toHaveBeenCalled();

		vi.setSystemTime(Date.now() + 140_000);
		playEnd = 'finished';
		player.playId += 1;
		progress = 0;
		flushSync();
		await Promise.resolve();

		expect(h.submit).toHaveBeenCalledTimes(1);
	});

	it('flushes throttled listening across a 6 s crossfade handover and a background skip via playEndProgress', async () => {
		// 6 s crossfade handover at 194 s of a 200 s track after 134 s throttled in background.
		vi.setSystemTime(Date.now() + 60_000);
		progress = 60;
		document.dispatchEvent(new Event('visibilitychange'));
		expect(h.submit).not.toHaveBeenCalled();

		vi.setSystemTime(Date.now() + 134_000);
		playEnd = 'finished';
		playEndProgress = 194;
		player.playId += 1;
		progress = 0;
		flushSync();
		await Promise.resolve();

		expect(h.submit).toHaveBeenCalledTimes(1);
		expect(h.event).toHaveBeenLastCalledWith(
			expect.objectContaining({ listened_ms: 194_000, ended_by: 'finished' })
		);

		// Background lock-screen skip at 110 s after 50 s throttled in background.
		vi.setSystemTime(Date.now() + 60_000);
		progress = 60;
		document.dispatchEvent(new Event('visibilitychange'));

		vi.setSystemTime(Date.now() + 50_000);
		playEnd = 'skipped';
		playEndProgress = 110;
		player.playId += 1;
		progress = 0;
		flushSync();
		await Promise.resolve();

		expect(h.submit).toHaveBeenCalledTimes(2);
		expect(h.event).toHaveBeenLastCalledWith(
			expect.objectContaining({ listened_ms: 110_000, ended_by: 'skipped' })
		);
	});

	it('re-anchors wall clock after loading and error outages without crediting offline downtime', async () => {
		// Listen 20 s, then stall in loading (serverWait) for 5 minutes.
		vi.setSystemTime(Date.now() + 20_000);
		progress = 20;
		document.dispatchEvent(new Event('visibilitychange'));

		player.playing = false;
		player.playbackState = 'loading';
		flushSync();
		vi.setSystemTime(Date.now() + 300_000);

		// Resume playing and listen 10 s -> must count 10 s, not 310 s (nor reject it).
		player.playing = true;
		player.playbackState = 'playing';
		flushSync();
		vi.setSystemTime(Date.now() + 10_000);
		progress = 30;
		document.dispatchEvent(new Event('visibilitychange'));

		// Drop into error for 2 minutes, then resume and listen 10 s more (total 40 s).
		player.playing = false;
		player.playbackState = 'error';
		flushSync();
		vi.setSystemTime(Date.now() + 120_000);

		player.playing = true;
		player.playbackState = 'playing';
		flushSync();
		vi.setSystemTime(Date.now() + 10_000);
		progress = 40;
		document.dispatchEvent(new Event('visibilitychange'));

		playEnd = 'skipped';
		playEndProgress = 40;
		player.playId += 1;
		progress = 0;
		flushSync();

		expect(h.submit).not.toHaveBeenCalled();
		expect(h.event).toHaveBeenLastCalledWith(
			expect.objectContaining({ listened_ms: 40_000, ended_by: 'skipped', counted: false })
		);
	});

	it('ignores DOM pause fired with audio.error near track end so it never fakes a loop reset', async () => {
		const el = document.createElement('audio');
		let mediaError: MediaError | null = null;
		Object.defineProperty(el, 'error', { get: () => mediaError });
		player.currentSource = new NativeAudioSource('local', {
			deck: { element: el, deck: 0, held: () => true, played: () => {}, release: () => {} },
			url: '/api/v3/stream/local/track-1',
			seekable: true
		});
		flushSync();

		// Listen near the end of the 200 s track (198 s).
		vi.setSystemTime(Date.now() + 198_000);
		progress = 198;
		document.dispatchEvent(new Event('visibilitychange'));
		await Promise.resolve();
		expect(h.submit).toHaveBeenCalledTimes(1);

		// Simulate Chromium mid-play error resetting currentTime = 0 and dispatching pause.
		mediaError = { code: 2 } as MediaError;
		progress = 0;
		el.dispatchEvent(new Event('pause'));
		expect(h.event).not.toHaveBeenCalled();
	});

	it('reads live audio.currentTime on visibilitychange and pause when playerStore.progress is stale', async () => {
		const el = document.createElement('audio');
		let liveTime = 0;
		Object.defineProperty(el, 'currentTime', { get: () => liveTime });
		player.currentSource = new NativeAudioSource('local', {
			deck: { element: el, deck: 0, held: () => true, played: () => {}, release: () => {} },
			url: '/api/v3/stream/local/track-1',
			seekable: true
		});
		flushSync();

		// Suspended timeupdate leaves progress stuck at 0 while audio.currentTime advances to 50 s.
		vi.setSystemTime(Date.now() + 50_000);
		liveTime = 50;
		document.dispatchEvent(new Event('visibilitychange'));
		expect(h.submit).not.toHaveBeenCalled();

		// Another 55 s pass with progress still stale at 0, then lock-screen pause fires.
		vi.setSystemTime(Date.now() + 55_000);
		liveTime = 105;
		el.dispatchEvent(new Event('pause'));
		await Promise.resolve();
		expect(h.submit).toHaveBeenCalledTimes(1);
	});

	it('ignores DOM pause when audio.ended is true and never sends stale nowPlaying on outgoing flushes', async () => {
		// Sign in and enable forwarding so any stale now-playing submission would fire.
		authStore.setUser({
			id: 'user-1',
			display_name: 'User',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'user',
			username_display: 'User',
			providers: ['local']
		});
		h.settings.mockResolvedValue({ scrobble_to_lastfm: true, scrobble_to_listenbrainz: false });
		await manager.refreshSettings();
		expect(manager.enabled).toBe(true);

		const el = document.createElement('audio');
		let liveTime = 0;
		let audioEnded = false;
		Object.defineProperty(el, 'currentTime', { get: () => liveTime });
		Object.defineProperty(el, 'ended', { get: () => audioEnded });
		player.currentSource = new NativeAudioSource('local', {
			deck: { element: el, deck: 0, held: () => true, played: () => {}, release: () => {} },
			url: '/api/v3/stream/local/track-1',
			seekable: true
		});
		flushSync();

		// Track plays 200 s in background with no interval ticks; browser dispatches pause(ended=true)
		// right before ended/handover.
		vi.setSystemTime(Date.now() + 200_000);
		liveTime = 200;
		audioEnded = true;
		el.dispatchEvent(new Event('pause'));
		expect(h.submit).not.toHaveBeenCalled();

		// Outgoing handover flushes the full 200 s play and submits the scrobble without nowPlaying.
		playEnd = 'finished';
		playEndProgress = 200;
		player.playId += 1;
		liveTime = 0;
		audioEnded = false;
		progress = 0;
		flushSync();
		await Promise.resolve();

		expect(h.submit).toHaveBeenCalledTimes(1);
		expect(h.nowPlaying).not.toHaveBeenCalled();
		expect(h.event).toHaveBeenLastCalledWith(
			expect.objectContaining({ listened_ms: 200_000, ended_by: 'finished' })
		);

		// pagehide flush also skips stale nowPlaying while still submitting the scrobble.
		vi.setSystemTime(Date.now() + 120_000);
		liveTime = 120;
		window.dispatchEvent(new PageTransitionEvent('pagehide', { persisted: false }));
		await Promise.resolve();

		expect(h.submit).toHaveBeenCalledTimes(2);
		expect(h.nowPlaying).not.toHaveBeenCalled();

		// DOM ended flush on a fresh play skips stale nowPlaying too.
		player.playId += 1;
		liveTime = 0;
		progress = 0;
		flushSync();
		vi.setSystemTime(Date.now() + 120_000);
		liveTime = 120;
		el.dispatchEvent(new Event('ended'));
		await Promise.resolve();

		expect(h.submit).toHaveBeenCalledTimes(3);
		expect(h.nowPlaying).not.toHaveBeenCalled();

		// Reactive !isPlaying with playbackState === 'ended' also skips stale nowPlaying.
		player.playId += 1;
		liveTime = 0;
		progress = 0;
		player.playing = true;
		player.playbackState = 'playing';
		flushSync();
		vi.setSystemTime(Date.now() + 120_000);
		liveTime = 120;
		player.playing = false;
		player.playbackState = 'ended';
		flushSync();
		await Promise.resolve();

		expect(h.submit).toHaveBeenCalledTimes(4);
		expect(h.nowPlaying).not.toHaveBeenCalled();
	});
});

describe('how a web player play ended', () => {
	beforeAll(async () => {
		({ scrobbleManager: manager } = await import('./scrobble.svelte'));
	});

	beforeEach(async () => {
		vi.useFakeTimers();
		h.settings.mockResolvedValue({ scrobble_to_lastfm: false, scrobble_to_listenbrainz: false });
		h.submit.mockResolvedValue({ accepted: true, services: {} });
		h.event.mockResolvedValue(undefined);
		await manager.refreshSettings();
		progress = 0;
		playEnd = 'stopped';
		playEndProgress = null;
		player.currentSource = null;
		player.playbackState = 'playing';
	});

	afterEach(() => {
		player.now = null;
		player.playing = false;
		player.currentSource = null;
		playEndProgress = null;
		manager.reset();
		authStore.clear();
		queryClient.clear();
		flushSync();
		vi.useRealTimers();
		vi.clearAllMocks();
	});

	function startPlay(now: NowPlaying): void {
		player.now = now;
		player.playing = true;
		flushSync();
	}

	/** The player moves on to another play, for this reason. */
	function moveOn(why: PlayEnd): void {
		playEnd = why;
		player.playId += 1;
		progress = 0;
		flushSync();
	}

	it('reports a track left at 20 seconds once, as skipped and not counted, with no scrobble', async () => {
		startPlay({ ...localPlay });
		await listen(20);
		moveOn('skipped');
		expect(h.submit).not.toHaveBeenCalled();
		expect(h.event).toHaveBeenCalledTimes(1);
		expect(h.event.mock.calls[0][0]).toMatchObject({
			track_id: 'track-1',
			source: 'local',
			listened_ms: 20_000,
			ended_by: 'skipped',
			came_from: 'unknown',
			counted: false
		});
	});

	it('scrobbles a track played through at the threshold, then reports it finished and counted', async () => {
		startPlay({ ...localPlay });
		await listen(99);
		expect(h.submit).not.toHaveBeenCalled();
		await listen(1);
		expect(h.submit).toHaveBeenCalledTimes(1);
		await listen(100);
		expect(h.event).not.toHaveBeenCalled();
		moveOn('finished');
		expect(h.submit).toHaveBeenCalledTimes(1);
		expect(h.event).toHaveBeenCalledTimes(1);
		expect(h.event.mock.calls[0][0]).toMatchObject({
			listened_ms: 200_000,
			duration_ms: 200_000,
			ended_by: 'finished',
			counted: true
		});
	});

	it('reports a play that failed as failed when the page is left', async () => {
		startPlay({ ...localPlay });
		await listen(20);
		player.playbackState = 'error';
		window.dispatchEvent(new PageTransitionEvent('pagehide', { persisted: false }));
		expect(h.event).toHaveBeenCalledTimes(1);
		expect(h.event.mock.calls[0][0]).toMatchObject({ listened_ms: 20_000, ended_by: 'failed' });
	});

	it('reports nothing for a preview', async () => {
		startPlay({ ...localPlay, isPreview: true });
		await listen(30);
		moveOn('finished');
		player.now = null;
		flushSync();
		expect(h.event).not.toHaveBeenCalled();
		expect(h.submit).not.toHaveBeenCalled();
	});

	it('names the album a queue was started from', async () => {
		const track: LocalTrackInfo = {
			track_file_id: 'track-1',
			title: 'Song',
			track_number: 1,
			size_bytes: 1,
			format: 'FLAC'
		};
		const [item] = buildQueueItemsFromLocal([track], {
			albumId: 'album-1',
			albumName: 'Album',
			artistName: 'Artist',
			coverUrl: null
		});
		startPlay(buildNowPlayingMetadata(item));
		await listen(5);
		moveOn('skipped');
		expect(h.event).toHaveBeenCalledTimes(1);
		expect(h.event.mock.calls[0][0]).toMatchObject({
			track_id: 'track-1',
			came_from: 'album',
			came_from_id: 'album-1'
		});
	});
});
