import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { page, userEvent } from 'vitest/browser';

import QueueList from '$lib/features/player/components/QueueList.svelte';
import type { QueueItem, SourceType } from '$lib/features/player/playback/types';
import { queryClient } from '$lib/queries/QueryClient';
import { toastStore } from '$lib/stores/toast';
import { fakeApi } from '$lib/test/api';
import { fakeAudio } from '$lib/test/audio';
import { renderWithQuery } from '$lib/test/render';
import { playerStore } from './player.svelte';

const MEDIA_ERR_NETWORK = 2;
const MEDIA_ERR_SRC_NOT_SUPPORTED = 4;
const ALAC = 'audio/mp4; codecs="alac"';

// Four songs, the last one playing: the next one takes the first out of the
// queue, which keeps three played songs, so everything after it moves up.
const PLAYED = ['p1', 'p2', 'p3', 'p4'].map((id) => item(id, 'local', 'mp3'));

// The server: whether it converts, the session reports a media server track
// sends, and its answer when a failed load asks again (it sends the stream).
function server(conversion: 'on' | 'off') {
	return fakeApi({
		'GET /api/v3/playback/conversion': { conversion },
		// Library tracks are not measured yet.
		'GET /api/v3/library/tracks/{id}/loudness': {
			track_gain_db: null,
			track_peak: null,
			album_gain_db: null,
			album_peak: null
		},
		'POST /api/v3/playback/start': { accepted: true, session: 's' },
		'POST /api/v3/playback/progress': { accepted: true },
		'POST /api/v3/playback/stop': { accepted: true, scrobbled: false },
		'HEAD /api/v3/stream/{source}/{*key}': undefined
	});
}

function item(id: string, sourceType: SourceType, format: string | undefined): QueueItem {
	return {
		trackSourceId: id,
		trackName: id,
		artistName: 'Artist',
		trackNumber: 1,
		albumId: 'album',
		albumName: 'Album',
		coverUrl: null,
		sourceType,
		format,
		duration: 200,
		availableSources: [sourceType],
		sourceIds: { [sourceType]: id }
	};
}

describe('a media server track the browser cannot play', () => {
	beforeEach(async () => {
		// Playback starts from a person's click; the audio engine waits for one.
		const button = document.createElement('button');
		button.textContent = 'play';
		document.body.append(button);
		await userEvent.click(button);
		button.remove();
		queryClient.clear();
		vi.spyOn(HTMLMediaElement.prototype, 'canPlayType').mockImplementation((type) =>
			type === ALAC ? '' : 'probably'
		);
		vi.spyOn(toastStore, 'notify').mockImplementation(() => {});
	});

	afterEach(() => {
		playerStore.stop();
		queryClient.clear();
		vi.restoreAllMocks();
	});

	it('asks the server to convert it once it will not decode, reports it, and seeks in it', async () => {
		const api = server('on');
		const { loads } = fakeAudio((url) =>
			url.endsWith('/jf-alac') ? MEDIA_ERR_SRC_NOT_SUPPORTED : null
		);

		playerStore.playQueue(
			[...PLAYED, item('jf-alac', 'jellyfin', 'm4a'), item('after', 'jellyfin', 'mp3')],
			3
		);
		await expect.poll(() => playerStore.playbackState).toBe('playing');
		playerStore.nextTrack();
		await expect.poll(() => playerStore.converting).toBe(true);
		await expect.poll(() => playerStore.playbackState).toBe('playing');

		expect(loads.slice(1)).toEqual([
			'/api/v3/stream/jellyfin/jf-alac',
			'/api/v3/stream/jellyfin/jf-alac?format=flac'
		]);
		// What is shown, scrobbled and reported is the song that sounds.
		expect(playerStore.currentQueueItem?.trackSourceId).toBe('jf-alac');
		expect(playerStore.nowPlaying?.trackName).toBe('jf-alac');
		await expect
			.poll(() => api.calls('POST /api/v3/playback/start').map((call) => call.body))
			.toEqual([expect.objectContaining({ source: 'jellyfin', track_id: 'jf-alac' })]);
		playerStore.seekTo(42);
		expect(loads.at(-1)).toBe('/api/v3/stream/jellyfin/jf-alac?format=flac&start_seconds=42');
		expect(toastStore.notify).not.toHaveBeenCalled();
	});

	it('with converting off, says why once, marks it and moves on without asking', async () => {
		server('off');
		const { loads } = fakeAudio(() => null);
		await renderWithQuery(QueueList, { oncleared: () => {} }, { client: queryClient });

		playerStore.playQueue(
			[
				...PLAYED,
				item('nd-alac', 'navidrome', 'alac'),
				item('next', 'local', 'mp3'),
				item('later-alac', 'jellyfin', 'alac')
			],
			3
		);
		await expect.poll(() => playerStore.playbackState).toBe('playing');
		playerStore.nextTrack();
		await expect.poll(() => playerStore.nowPlaying?.trackName).toBe('nd-alac');
		await expect.poll(() => playerStore.playbackState, { timeout: 4000 }).toBe('playing');

		expect(playerStore.nowPlaying?.trackName).toBe('next');
		expect(loads).toEqual(['/api/v3/stream/local/p4', '/api/v3/stream/local/next']);
		expect(toastStore.notify).toHaveBeenCalledTimes(1);
		expect(toastStore.notify).toHaveBeenCalledWith(
			'Skipped "nd-alac": this browser can\'t play ALAC',
			'warning'
		);
		// The skipped track and the one not reached yet are both marked.
		await expect.element(page.getByText("Can't play").nth(1)).toBeVisible();
		expect(playerStore.unplayableReasonFor(playerStore.queue.at(-1)!)).toBe('converting_off');
	});

	it('retries a fallback source that will not decode as a conversion', async () => {
		server('on');
		const { loads } = fakeAudio((url) => {
			if (url.includes('/jellyfin/')) return MEDIA_ERR_NETWORK;
			return url.includes('format=') ? null : MEDIA_ERR_SRC_NOT_SUPPORTED;
		});
		const both: QueueItem = {
			...item('jf-flac', 'jellyfin', 'flac'),
			availableSources: ['jellyfin', 'local'],
			sourceIds: { jellyfin: 'jf-flac', local: 'local-copy' },
			sourceFormats: { jellyfin: 'flac' }
		};

		playerStore.playQueue([both]);
		await expect.poll(() => playerStore.playbackState).toBe('playing');

		expect(loads).toEqual([
			'/api/v3/stream/jellyfin/jf-flac',
			'/api/v3/stream/jellyfin/jf-flac',
			'/api/v3/stream/local/local-copy',
			'/api/v3/stream/local/local-copy?format=flac'
		]);
		expect(toastStore.notify).not.toHaveBeenCalled();
	});

	it('preserves transcoded state after 30s heard so a post-30s decode error marks conversion_failed', async () => {
		server('on');
		const { element, loads } = fakeAudio((url) =>
			url.includes('start_seconds=42') ? MEDIA_ERR_SRC_NOT_SUPPORTED : null
		);
		const track = item('alac-long', 'local', 'alac');

		playerStore.playQueue([track]);
		await expect.poll(() => playerStore.playbackState).toBe('playing');
		expect(playerStore.converting).toBe(true);

		// Advance 35s of listening in 2s steps so noteHeard() crosses REARM_AFTER_PLAYED_S (30s).
		for (let t = 2; t <= 36; t += 2) {
			element.currentTime = t;
			element.dispatchEvent(new Event('timeupdate'));
		}

		// Seeking opens a new transcode pipe that fails to decode: must settle as conversion_failed.
		playerStore.seekTo(42);
		await expect.poll(() => playerStore.playbackState).toBe('error');

		expect(loads).toEqual([
			'/api/v3/stream/local/alac-long?format=flac',
			'/api/v3/stream/local/alac-long?format=flac&start_seconds=42'
		]);
		expect(playerStore.unplayableReasonFor(playerStore.queue[0])).toBe('conversion_failed');
	});

	it('does not call source.play() after loudness resolves if the source already failed during load', async () => {
		let resolveLoudness!: () => void;
		const loudnessWait = new Promise<void>((resolve) => {
			resolveLoudness = resolve;
		});
		const api = server('on');
		api.use({
			'GET /api/v3/library/tracks/{id}/loudness': async () => {
				await loudnessWait;
				return {
					track_gain_db: null,
					track_peak: null,
					album_gain_db: null,
					album_peak: null
				};
			}
		});
		const { element } = fakeAudio(() => MEDIA_ERR_SRC_NOT_SUPPORTED);
		const playSpy = vi.spyOn(element, 'play');

		playerStore.playQueue([item('broken-alac', 'local', 'alac')]);
		await expect.poll(() => playerStore.playbackState).toBe('error');

		// Loudness resolves AFTER the stream already settled into error: must bail before play().
		resolveLoudness();
		await Promise.resolve();
		await Promise.resolve();
		await new Promise<void>((resolve) => queueMicrotask(resolve));

		expect(playSpy).not.toHaveBeenCalled();
	});

	it('resets transcoded state when switching from a transcoded track to a direct track', async () => {
		server('on');
		const { loads } = fakeAudio((url) => (url.includes('/direct-bad') ? MEDIA_ERR_NETWORK : null));

		playerStore.playQueue([
			item('alac-first', 'local', 'alac'),
			item('direct-bad', 'local', 'mp3')
		]);
		await expect.poll(() => playerStore.playbackState).toBe('playing');
		expect(playerStore.converting).toBe(true);

		// Move to a direct track that fails: must NOT inherit transcoded=true or mark conversion_failed.
		playerStore.nextTrack();
		await expect.poll(() => playerStore.playbackState).toBe('error');

		expect(loads).toEqual([
			'/api/v3/stream/local/alac-first?format=flac',
			'/api/v3/stream/local/direct-bad',
			'/api/v3/stream/local/direct-bad'
		]);
		expect(playerStore.converting).toBe(false);
		expect(playerStore.unplayableReasonFor(playerStore.queue[1])).toBeNull();
	});
});
