import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { userEvent } from 'vitest/browser';

import { launchLocalPlayback } from '$lib/features/player/playback/launchLocalPlayback';
import { launchRemotePlayback } from '$lib/features/player/playback/launchRemotePlayback';
import type { PlaybackMeta, QueueItem } from '$lib/features/player/playback/types';
import { queryClient } from '$lib/queries/QueryClient';
import { toastStore } from '$lib/stores/toast';
import { apiError, fakeApi, textReply, type FakeApi } from '$lib/test/api';
import { fakeAudio, playsOnly } from '$lib/test/audio';
import { playerStore } from './player.svelte';

const ALAC = 'audio/mp4; codecs="alac"';
const OGG_VORBIS = 'audio/ogg; codecs="vorbis"';

// The real store and source over an element that plays only what `plays` says.
const fakeElement = (plays: (url: string) => boolean) => fakeAudio(playsOnly(plays));

const META: PlaybackMeta = {
	albumId: 'album',
	albumName: 'Album',
	artistName: 'Artist',
	coverUrl: null
};

function item(id: string, format: string): QueueItem {
	return {
		trackSourceId: id,
		trackName: id,
		artistName: 'Artist',
		trackNumber: 1,
		albumId: 'album',
		albumName: 'Album',
		coverUrl: null,
		sourceType: 'local',
		format,
		duration: 200,
		availableSources: ['local'],
		sourceIds: { local: id }
	};
}

function onJellyfin(id: string): QueueItem {
	return {
		...item(id, 'mp3'),
		sourceType: 'jellyfin',
		availableSources: ['jellyfin'],
		sourceIds: { jellyfin: id }
	};
}

describe('a track the browser cannot play', () => {
	let refused: string[];
	let server: FakeApi;

	beforeEach(async () => {
		// Playback starts from a person's click; the audio engine waits for one.
		const button = document.createElement('button');
		button.textContent = 'play';
		document.body.append(button);
		await userEvent.click(button);
		button.remove();
		queryClient.clear();
		server = fakeApi({
			'GET /api/v3/playback/conversion': { conversion: 'on' },
			// Library tracks are not measured yet.
			'GET /api/v3/library/tracks/{id}/loudness': {
				track_gain_db: null,
				track_peak: null,
				album_gain_db: null,
				album_peak: null
			},
			// A media server track reports its play session.
			'POST /api/v3/playback/start': { accepted: true, session: 's' },
			'POST /api/v3/playback/progress': { accepted: true },
			'POST /api/v3/playback/stop': { accepted: true, scrobbled: false },
			// A failed load asks the server again; it sends the stream.
			'HEAD /api/v3/stream/{source}/{*key}': undefined
		});
		refused = [ALAC];
		vi.spyOn(HTMLMediaElement.prototype, 'canPlayType').mockImplementation((type) =>
			refused.includes(type) ? '' : 'probably'
		);
		vi.spyOn(toastStore, 'notify').mockImplementation(() => {});
	});

	afterEach(() => {
		playerStore.stop();
		vi.restoreAllMocks();
	});

	it('plays a lossless file as FLAC, with its length and seeking', async () => {
		const { element, loads } = fakeElement(() => {
			// The third load is under way when the listener goes back to the start.
			if (loads.length === 3) playerStore.seekTo(0);
			return true;
		});

		playerStore.playQueue([item('alac-track', 'alac')]);
		await expect.poll(() => playerStore.playbackState).toBe('playing');

		expect(loads).toEqual(['/api/v3/stream/local/alac-track?format=flac']);
		// The pipe has no length of its own; the track's known length stands in.
		expect(playerStore.currentSource?.getDuration()).toBe(200);

		playerStore.seekTo(42);
		expect(loads.at(-1)).toBe('/api/v3/stream/local/alac-track?format=flac&start_seconds=42');
		expect(playerStore.currentSource?.getCurrentTime()).toBe(element.currentTime + 42);

		// It breaks off and loads again at 42; a seek to 0:00 made meanwhile is kept.
		element.dispatchEvent(new Event('error'));
		await expect
			.poll(() => loads.slice(2))
			.toEqual([
				'/api/v3/stream/local/alac-track?format=flac&start_seconds=42',
				'/api/v3/stream/local/alac-track?format=flac'
			]);
		expect(playerStore.progress).toBe(0);
		expect(toastStore.notify).not.toHaveBeenCalled();
	});

	it.each([
		{
			launcher: 'launchLocalPlayback',
			stream: '/api/v3/stream/local/7',
			launch: () =>
				launchLocalPlayback(
					[
						{
							track_file_id: '7',
							title: 'Seven',
							track_number: 1,
							duration_seconds: 200,
							size_bytes: 1,
							format: 'ALAC'
						}
					],
					0,
					false,
					META
				)
		},
		{
			launcher: 'launchRemotePlayback',
			stream: '/api/v3/stream/jellyfin/jf-7',
			launch: () =>
				launchRemotePlayback(
					[
						{
							id: 'jf-7',
							source: 'jellyfin',
							title: 'Seven',
							album_name: 'Album',
							artist_name: 'Artist',
							format: 'alac',
							duration_secs: 200
						}
					],
					0,
					false,
					META
				)
		}
	])(
		'a converted track played from its album page keeps its length and seeks ($launcher)',
		async ({ stream, launch }) => {
			const { loads } = fakeElement(() => true);

			launch();
			await expect.poll(() => playerStore.playbackState).toBe('playing');

			expect(playerStore.duration).toBe(200);
			playerStore.seekTo(42);
			expect(loads.at(-1)).toBe(`${stream}?format=flac&start_seconds=42`);
		}
	);

	it('a converted track with no known length cannot be seeked', async () => {
		const { loads } = fakeElement(() => true);

		playerStore.playQueue([{ ...item('unknown-length', 'alac'), duration: undefined }]);
		await expect.poll(() => playerStore.playbackState).toBe('playing');

		expect(playerStore.isSeekable).toBe(false);
		playerStore.seekTo(42);
		expect(loads).toEqual(['/api/v3/stream/local/unknown-length?format=flac']);
	});

	it('plays a lossy file as a lossy format the browser takes', async () => {
		const { loads } = fakeElement(() => true);
		refused = [OGG_VORBIS];

		playerStore.playQueue([item('vorbis-track', 'ogg')]);
		await expect.poll(() => playerStore.playbackState).toBe('playing');
		expect(loads).toEqual(['/api/v3/stream/local/vorbis-track?format=opus']);
	});

	it('turns an original that will not decode into a transcode, without a word', async () => {
		const { loads } = fakeElement((url) => url.includes('format='));

		playerStore.playQueue([item('labelled-m4a', 'm4a')]);
		await expect.poll(() => playerStore.playbackState).toBe('playing');

		expect(loads).toEqual([
			'/api/v3/stream/local/labelled-m4a',
			'/api/v3/stream/local/labelled-m4a?format=flac'
		]);
		expect(toastStore.notify).not.toHaveBeenCalled();
	});

	it('skips a failing one with one message and no second try', async () => {
		const { loads } = fakeElement((url) => !url.includes('/broken'));

		playerStore.playQueue([item('broken', 'alac'), item('next', 'mp3')]);
		await expect.poll(() => playerStore.currentIndex, { timeout: 4000 }).toBe(1);
		await expect.poll(() => playerStore.playbackState).toBe('playing');

		expect(loads).toEqual(['/api/v3/stream/local/broken?format=flac', '/api/v3/stream/local/next']);
		expect(toastStore.notify).toHaveBeenCalledTimes(1);
		expect(toastStore.notify).toHaveBeenCalledWith('Skipped "broken": can\'t play it', 'warning');
	});

	it.each([
		{ status: 502, code: 'REMOTE_UNAVAILABLE', says: "your media server isn't answering" },
		{ status: 404, code: 'STREAM_NOT_FOUND', says: "the file isn't there" }
	])(
		'says why the server refused a stream, and asks for no transcode ($status)',
		async ({ status, code, says }) => {
			// The element reads a refusal as a file it cannot decode.
			const { loads } = fakeElement(() => false);
			server.use({ 'HEAD /api/v3/stream/{source}/{*key}': apiError(status, code) });

			playerStore.playQueue([onJellyfin('refused')]);
			await expect
				.poll(() => vi.mocked(toastStore.notify).mock.calls)
				.toEqual([[`Can't play "refused": ${says}`, 'error']]);

			expect(loads).toEqual(['/api/v3/stream/jellyfin/refused', '/api/v3/stream/jellyfin/refused']);
		}
	);

	it.each([
		{
			answer: 'every conversion slot is taken',
			reply: apiError(429, 'STREAM_CAPACITY_EXHAUSTED'),
			there: true
		},
		{ answer: 'the server is busy', reply: apiError(503, 'SERVER_BUSY') },
		{ answer: 'a proxy finds no server', reply: textReply(502, 'Bad Gateway') },
		{ answer: 'a proxy has dropped its route', reply: textReply(404, '404 page not found') },
		{ answer: 'a proxy hides who says it is busy', reply: textReply(429, ''), there: true }
	])('holds the song and the queue while $answer', async ({ reply, there }) => {
		let down = true;
		let returning = false;
		const { loads } = fakeElement(() => !down);
		server.use({
			'HEAD /api/v3/stream/{source}/{*key}': () => {
				down &&= !returning;
				return down ? reply : undefined;
			},
			'GET /api/v3/version': () =>
				there || returning ? { version: 'v3.1.0', build_date: null, channel: 'stable' } : reply
		});

		playerStore.playQueue([item('held', 'alac'), item('next', 'mp3')]);
		await expect.poll(() => playerStore.serverNote).toBe('Waiting for the server');
		expect(loads).toEqual(['/api/v3/stream/local/held?format=flac']);
		playerStore.seekTo(42);

		// The server is back just after the next try failed: that try says nothing of the song.
		returning = true;
		window.dispatchEvent(new Event('online'));
		await expect.poll(() => playerStore.playbackState).toBe('playing');
		expect(playerStore.serverNote).toBeNull();
		expect(playerStore.queue.map((queued) => queued.trackSourceId)).toEqual(['held', 'next']);
		// Each try is one conversion, from where the listener went meanwhile.
		expect(loads).toEqual([
			'/api/v3/stream/local/held?format=flac',
			'/api/v3/stream/local/held?format=flac&start_seconds=42',
			'/api/v3/stream/local/held?format=flac&start_seconds=42'
		]);
		expect(playerStore.progress).toBe(42);
		expect(toastStore.notify).not.toHaveBeenCalled();
	});

	it('passes over a song whose file hangs while the server answers everything else', async () => {
		const { loads } = fakeElement(() => false);
		// The asked limit passes in a millisecond.
		const realTimeout = AbortSignal.timeout.bind(AbortSignal);
		const limit = vi.spyOn(AbortSignal, 'timeout').mockImplementation(() => realTimeout(1));
		server.use({
			'GET /api/v3/version': { version: 'v3.1.0', build_date: null, channel: 'stable' },
			// Never answers: only the request's own abort ends it.
			'HEAD /api/v3/stream/{source}/{*key}': ({ signal }) =>
				new Promise<never>((_, reject) => {
					if (signal?.aborted) reject(signal.reason);
					signal?.addEventListener('abort', () => reject(signal.reason));
				})
		});

		playerStore.playQueue([onJellyfin('silent')]);
		await expect
			.poll(() => vi.mocked(toastStore.notify).mock.calls)
			.toEqual([[`Can't play "silent": the server couldn't send it`, 'error']]);

		// Longer than the 5 s the server itself may wait for a free slot.
		expect(limit).toHaveBeenCalledWith(8_000);
		expect(loads).toEqual(['/api/v3/stream/jellyfin/silent', '/api/v3/stream/jellyfin/silent']);
	});
});
