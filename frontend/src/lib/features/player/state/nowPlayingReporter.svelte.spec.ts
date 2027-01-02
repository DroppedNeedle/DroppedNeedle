import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { userEvent } from 'vitest/browser';

import type { QueueItem } from '$lib/features/player/playback/types';
import { queryClient } from '$lib/queries/QueryClient';
import { apiError, fakeApi, type FakeApi } from '$lib/test/api';
import { fakeAudio } from '$lib/test/audio';
import { nowPlayingReporter } from './nowPlayingReporter.svelte';
import { playerStore } from './player.svelte';

function localItem(id: string): QueueItem {
	return {
		trackSourceId: id,
		trackName: `Track ${id}`,
		artistName: 'Artist',
		trackNumber: 1,
		albumId: 'album-1',
		albumName: 'Album',
		coverUrl: null,
		sourceType: 'local',
		format: 'mp3',
		duration: 240,
		availableSources: ['local'],
		sourceIds: { local: id }
	};
}

describe('nowPlayingReporter pace', () => {
	let server: FakeApi;
	let visibility: DocumentVisibilityState = 'visible';

	beforeEach(async () => {
		const button = document.createElement('button');
		button.textContent = 'play';
		document.body.append(button);
		await userEvent.click(button);
		button.remove();

		queryClient.clear();
		visibility = 'visible';
		vi.spyOn(document, 'visibilityState', 'get').mockImplementation(() => visibility);
		vi.spyOn(document, 'hidden', 'get').mockImplementation(() => visibility === 'hidden');
		vi.spyOn(HTMLMediaElement.prototype, 'canPlayType').mockReturnValue('probably');

		server = fakeApi({
			'GET /api/v3/library/tracks/{id}/loudness': {
				track_gain_db: null,
				track_peak: null,
				album_gain_db: null,
				album_peak: null
			},
			'POST /api/v3/now-playing': () => ({ epoch: 'e1', seq: 1, now_ms: Date.now() }),
			'DELETE /api/v3/now-playing': undefined
		});
		fakeAudio(() => null);
		vi.useFakeTimers();
	});

	afterEach(() => {
		nowPlayingReporter.stop();
		playerStore.stop();
		queryClient.clear();
		vi.useRealTimers();
		vi.restoreAllMocks();
	});

	async function startPlayingTrack(): Promise<void> {
		nowPlayingReporter.start();
		playerStore.playQueue([localItem('t1')]);
		await vi.advanceTimersByTimeAsync(20);
		expect(playerStore.playbackState).toBe('playing');
	}

	it('slows paused heartbeats to 30s for 5 minutes, then clears presence and stops beating', async () => {
		await startPlayingTrack();
		const playingBeats = server.calls('POST /api/v3/now-playing').length;
		expect(playingBeats).toBeGreaterThan(0);

		// Pause: sends one immediate paused:true heartbeat.
		playerStore.pause();
		await vi.advanceTimersByTimeAsync(10);
		const afterPause = server.calls('POST /api/v3/now-playing');
		expect(afterPause.length).toBe(playingBeats + 1);
		expect(afterPause.at(-1)?.body).toMatchObject({ is_paused: true });

		// No 5s beats: 29s later, zero extra POSTs.
		await vi.advanceTimersByTimeAsync(29_000);
		expect(server.calls('POST /api/v3/now-playing').length).toBe(playingBeats + 1);

		// At 30s, one paused hold heartbeat fires.
		await vi.advanceTimersByTimeAsync(1_500);
		expect(server.calls('POST /api/v3/now-playing').length).toBe(playingBeats + 2);
		expect(server.calls('DELETE /api/v3/now-playing')).toHaveLength(0);

		// Advance past the 5-minute paused hold window: presence clears once, then stays silent forever.
		await vi.advanceTimersByTimeAsync(5 * 60_000);
		const beatsAtCap = server.calls('POST /api/v3/now-playing').length;
		expect(server.calls('DELETE /api/v3/now-playing')).toHaveLength(1);

		// An hour later while still paused: zero additional POSTs.
		await vi.advanceTimersByTimeAsync(60 * 60_000);
		expect(server.calls('POST /api/v3/now-playing').length).toBe(beatsAtCap);

		// Resuming playback restarts active 5s heartbeats immediately.
		playerStore.play();
		await vi.advanceTimersByTimeAsync(20);
		const resumed = server.calls('POST /api/v3/now-playing');
		expect(resumed.length).toBeGreaterThan(beatsAtCap);
		expect(resumed.at(-1)?.body).toMatchObject({ is_paused: false });
		const atResume = resumed.length;
		await vi.advanceTimersByTimeAsync(5_000);
		expect(server.calls('POST /api/v3/now-playing').length).toBe(atResume + 1);
	});

	// A refused page that keeps its pace gets its address banned by tools like CrowdSec.
	it.each([
		{ status: 403, inFiveMinutes: 6 },
		{ status: 502, inFiveMinutes: 12 }
	])('spaces its beats out while they fail with $status', async ({ status, inFiveMinutes }) => {
		const BEAT = 'POST /api/v3/now-playing';
		server.use({ [BEAT]: apiError(status, 'REFUSED') });
		const beats = () => server.calls(BEAT).length;
		await startPlayingTrack();
		await vi.advanceTimersByTimeAsync(59 * 5_000);
		expect(beats()).toBe(inFiveMinutes);

		server.use({ [BEAT]: () => ({ epoch: 'e1', seq: 1, now_ms: Date.now() }) });
		await vi.advanceTimersByTimeAsync(5 * 60_000);
		const answered = beats();
		await vi.advanceTimersByTimeAsync(4 * 5_000);
		expect(beats()).toBe(answered + 4);
	});

	it('keeps the paused pace while a refused server is left alone', async () => {
		await startPlayingTrack();
		server.use({ 'POST /api/v3/now-playing': apiError(403, 'FORBIDDEN') });
		await vi.advanceTimersByTimeAsync(2 * 60_000);
		playerStore.pause();
		await vi.advanceTimersByTimeAsync(10);
		const timers = vi.spyOn(window, 'setTimeout');
		const beats = server.calls('POST /api/v3/now-playing').length;

		await vi.advanceTimersByTimeAsync(4 * 60_000);
		expect(server.calls('POST /api/v3/now-playing').length - beats).toBeLessThanOrEqual(2);
		expect(timers.mock.calls.length).toBeLessThan(50);
	});

	it('stops paused heartbeats immediately when the tab is hidden', async () => {
		await startPlayingTrack();
		playerStore.pause();
		await vi.advanceTimersByTimeAsync(10);
		const beatsOnPause = server.calls('POST /api/v3/now-playing').length;

		// Hide the tab while paused: zero paused beats while hidden.
		visibility = 'hidden';
		document.dispatchEvent(new Event('visibilitychange'));
		await vi.advanceTimersByTimeAsync(10_000);
		// Returning briefly inside the 30s cadence does not spam an extra beat.
		visibility = 'visible';
		document.dispatchEvent(new Event('visibilitychange'));
		expect(server.calls('POST /api/v3/now-playing').length).toBe(beatsOnPause);

		// Hiding again stops beats for the entire hidden duration.
		visibility = 'hidden';
		document.dispatchEvent(new Event('visibilitychange'));
		await vi.advanceTimersByTimeAsync(10 * 60_000);
		expect(server.calls('POST /api/v3/now-playing').length).toBe(beatsOnPause);
	});
});
