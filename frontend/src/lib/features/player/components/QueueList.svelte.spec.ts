import { get } from 'svelte/store';
import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { apiError, fakeApi, type FakeRequest } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { toastStore } from '$lib/stores/toast';
import type { QueueItem } from '$lib/features/player/playback/types';

// Keep album covers on their initial source: these specs have no image server.
vi.mock('$lib/media/lazyImage', () => ({
	lazyImage: () => ({ destroy() {} }),
	resetLazyImage: () => {},
	swapEagerImage: () => {}
}));

// The queue never loads audio here: a source that does nothing.
vi.mock('$lib/features/player/playback/createSource', () => ({
	ensureSourceModule: async () => undefined,
	createPlaybackSource: () => ({
		type: 'local',
		load: async () => undefined,
		play: () => undefined,
		pause: () => undefined,
		seekTo: () => undefined,
		setVolume: () => undefined,
		getCurrentTime: () => 0,
		getDuration: () => 180,
		isSeekable: () => true,
		destroy: () => undefined,
		onStateChange: () => undefined,
		onReady: () => undefined,
		onError: () => undefined,
		onProgress: () => undefined
	})
}));

import '../../../../app.css';
import QueueList from './QueueList.svelte';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { skipByRating } from '$lib/features/player/state/skipByRating.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { queryClient } from '$lib/queries/QueryClient';

const RATINGS: Record<string, number> = { 'track-0': 5, 'track-1': 2, 'track-2': 4, 'track-4': 1 };

// Library tracks are not measured yet.
const UNMEASURED = {
	track_gain_db: null,
	track_peak: null,
	album_gain_db: null,
	album_peak: null
};

function lookUp({ body }: FakeRequest) {
	const tracks: Record<string, number> = {};
	for (const id of (body as { track_ids: string[] }).track_ids) {
		if (RATINGS[id]) tracks[id] = RATINGS[id];
	}
	return { albums: {}, artists: {}, tracks };
}

const item = (n: number): QueueItem => ({
	trackSourceId: `track-${n}`,
	trackName: `Song ${n}`,
	artistName: 'Artist',
	trackNumber: n + 1,
	albumId: 'album-1',
	albumName: 'Album',
	coverUrl: null,
	sourceType: 'local'
});

beforeEach(() => {
	localStorage.clear();
	queryClient.clear();
	authStore.setUser(
		toAuthUser({
			id: 'user-1',
			display_name: 'Someone',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'someone',
			username_display: 'Someone'
		})
	);
});

afterEach(() => {
	skipByRating.turnOff();
	playerStore.stop();
	queryClient.clear();
});

describe('the queue under a rating floor', () => {
	it('marks and dims the tracks it skips, keeps them playable and counts only the rest', async () => {
		fakeApi({
			'GET /api/v3/library/tracks/{id}/loudness': UNMEASURED,
			'POST /api/v3/ratings/lookup': lookUp
		});
		playerStore.appendQueueSilent([0, 1, 2, 3, 4].map(item));
		skipByRating.setMinStars(4);
		await renderWithQuery(QueueList, { oncleared: () => undefined }, { client: queryClient });

		const skipped = page.getByRole('button', { name: /Song 1/ });
		await expect.element(skipped.getByText('Skips')).toBeVisible();
		await expect.element(skipped).toHaveClass(/dn-queue-row--skips/);
		await expect
			.element(page.getByRole('button', { name: /Song 3/ }).getByText('Skips'))
			.not.toBeInTheDocument();
		await expect.element(page.getByText('2 upcoming')).toBeVisible();

		await skipped.click();
		await expect.poll(() => playerStore.currentIndex).toBe(1);
	});

	it('asks once a song while the ratings fail, and skips again once they come', async () => {
		let down = true;
		const server = fakeApi({
			'GET /api/v3/library/tracks/{id}/loudness': UNMEASURED,
			'POST /api/v3/ratings/lookup': (request) =>
				down ? apiError(503, 'SERVER_BUSY') : lookUp(request)
		});
		const reads = () => server.calls('POST /api/v3/ratings/lookup').length;
		playerStore.playQueue([0, 1, 2, 3, 4].map(item));
		skipByRating.setMinStars(5);
		await renderWithQuery(QueueList, { oncleared: () => undefined }, { client: queryClient });
		await expect.element(page.getByText('4 upcoming')).toBeVisible();
		const failed = () =>
			queryClient
				.getQueryCache()
				.getAll()
				.some((query) => query.state.errorUpdateCount > 0);
		await expect.poll(failed).toBe(true);

		// With no ratings nothing is skipped: Song 1 plays with its two stars.
		playerStore.nextTrack();
		await expect.poll(() => playerStore.currentIndex).toBe(1);
		expect(reads()).toBe(2);

		// Song 2 has four.
		down = false;
		playerStore.nextTrack();
		await expect.poll(() => playerStore.currentIndex).toBe(3);
		await expect
			.element(page.getByRole('button', { name: /Song 4/ }).getByText('Skips'))
			.toBeVisible();
		expect(reads()).toBe(3);
	});
});

describe('local album artwork in the queue', () => {
	const LOCAL_ALBUM_ID = '0b6f5f7e-3f4c-4d3a-9d2e-6a1c8e5b7d10';
	const RG_MBID = '8a7b6c5d-1234-4abc-9def-0123456789ab';

	it('uses coverUrl for a queued local track with a UUID albumId and draws only the placeholder when art is missing', async () => {
		fakeApi({
			'GET /api/v3/library/tracks/{id}/loudness': UNMEASURED,
			'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: {} }
		});
		const ownArtUrl = `/api/v3/library/albums/${LOCAL_ALBUM_ID}/artwork?size=250`;
		const linkedArtUrl = `/api/v3/covers/release-group/${RG_MBID}?size=250`;
		playerStore.appendQueueSilent([
			{ ...item(0), albumId: LOCAL_ALBUM_ID, albumName: 'Own Art', coverUrl: ownArtUrl },
			{ ...item(1), albumId: LOCAL_ALBUM_ID, albumName: 'Linked Art', coverUrl: linkedArtUrl },
			{ ...item(2), albumId: LOCAL_ALBUM_ID, albumName: 'Missing Art', coverUrl: null }
		]);
		await renderWithQuery(QueueList, { oncleared: () => undefined }, { client: queryClient });

		await expect
			.element(page.getByRole('button', { name: /Song 0/ }).getByRole('img', { name: 'Own Art' }))
			.toHaveAttribute('data-src', ownArtUrl);
		await expect
			.element(
				page.getByRole('button', { name: /Song 1/ }).getByRole('img', { name: 'Linked Art' })
			)
			.toHaveAttribute('data-src', linkedArtUrl);

		const missingRow = page.getByRole('button', { name: /Song 2/ });
		await expect.element(missingRow.getByTestId('cover-placeholder')).toBeInTheDocument();
		await expect
			.element(missingRow.getByRole('img', { name: 'Missing Art' }))
			.not.toBeInTheDocument();
	});
});

describe('dragging a song in the queue', () => {
	it('moves the one that was picked up, whatever happens to the list meanwhile', async () => {
		fakeApi({
			'GET /api/v3/library/tracks/{id}/loudness': {
				track_gain_db: null,
				track_peak: null,
				album_gain_db: null,
				album_peak: null
			}
		});
		playerStore.playQueue(
			[0, 1, 2, 3, 4, 5].map((n) => ({ ...item(n), playlistTrackId: `mix:${n}` })),
			1
		);
		await renderWithQuery(QueueList, { oncleared: () => undefined }, { client: queryClient });
		const row = (n: number) => page.getByRole('button', { name: new RegExp(`Song ${n}`) });
		await expect.element(row(5)).toBeVisible();
		const drag = (type: string, n: number) =>
			row(n)
				.element()
				.dispatchEvent(
					new DragEvent(type, {
						bubbles: true,
						cancelable: true,
						dataTransfer: new DataTransfer()
					})
				);

		// A played song leaves the front, and the video of the one picked up is found.
		drag('dragstart', 3);
		playerStore.patchQueueItemByPlaylistTrackId('mix:3', { trackSourceId: 'found' });
		playerStore.removeFromQueue(0);
		await expect.element(row(0)).not.toBeInTheDocument();
		drag('dragover', 5);
		drag('drop', 5);

		expect(playerStore.queue.map((song) => song.trackName)).toEqual([
			'Song 1',
			'Song 2',
			'Song 4',
			'Song 5',
			'Song 3'
		]);
	});
});

describe('clearing the queue', () => {
	it('restores upcoming tracks on Undo and refuses to mutate after playback changes', async () => {
		fakeApi({
			'GET /api/v3/library/tracks/{id}/loudness': UNMEASURED,
			'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: {} }
		});
		const oncleared = vi.fn();
		playerStore.playQueue([0, 1, 2, 3].map(item), 0);
		const view = await renderWithQuery(QueueList, { oncleared }, { client: queryClient });

		await page.getByRole('button', { name: 'Clear' }).click();
		expect(oncleared).toHaveBeenCalledTimes(1);
		expect(playerStore.queue.map((song) => song.trackName)).toEqual(['Song 0']);

		const toast = get(toastStore);
		expect(toast?.action?.label).toBe('Undo');
		toast?.action?.run();
		expect(playerStore.queue.map((song) => song.trackName)).toEqual([
			'Song 0',
			'Song 1',
			'Song 2',
			'Song 3'
		]);

		// Clearing again and switching playback must leave the new queue untouched.
		await page.getByRole('button', { name: 'Clear' }).click();
		const staleUndo = get(toastStore)?.action;
		playerStore.playQueue([{ ...item(9), trackName: 'Other Song' }], 0);
		staleUndo?.run();
		expect(playerStore.queue.map((song) => song.trackName)).toEqual(['Other Song']);
		expect(get(toastStore)?.message).toBe("Playback changed, couldn't restore the previous queue.");
		toastStore.hide();
		view.unmount();
	});
});

describe('removing a track from the queue', () => {
	it('restores an upcoming or played track on Undo and refuses to mutate after playback changes', async () => {
		fakeApi({
			'GET /api/v3/library/tracks/{id}/loudness': UNMEASURED,
			'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: {} }
		});
		playerStore.playQueue([0, 1, 2, 3].map(item), 1);
		const view = await renderWithQuery(
			QueueList,
			{ oncleared: () => undefined },
			{ client: queryClient }
		);

		// Remove upcoming Song 2 and restore it to its exact slot via Undo.
		const removeButtons = page.getByRole('button', { name: 'Remove from queue', exact: true });
		await expect.element(page.getByRole('button', { name: /Song 2/ })).toBeVisible();
		// Rows 0 (Song 0), 1 (Song 1, current/paused), 2 (Song 2), 3 (Song 3): pick Song 2's remove button.
		await removeButtons.nth(2).click();
		expect(playerStore.queue.map((song) => song.trackName)).toEqual(['Song 0', 'Song 1', 'Song 3']);
		expect(get(toastStore)?.message).toBe('Removed "Song 2" from queue');
		expect(get(toastStore)?.action?.label).toBe('Undo');
		get(toastStore)?.action?.run();
		expect(playerStore.queue.map((song) => song.trackName)).toEqual([
			'Song 0',
			'Song 1',
			'Song 2',
			'Song 3'
		]);
		expect(playerStore.currentIndex).toBe(1);

		// Remove played Song 0 and restore it before current without moving playback.
		await removeButtons.nth(0).click();
		expect(playerStore.queue.map((song) => song.trackName)).toEqual(['Song 1', 'Song 2', 'Song 3']);
		expect(playerStore.currentIndex).toBe(0);
		get(toastStore)?.action?.run();
		expect(playerStore.queue.map((song) => song.trackName)).toEqual([
			'Song 0',
			'Song 1',
			'Song 2',
			'Song 3'
		]);
		expect(playerStore.currentIndex).toBe(1);

		// Removing a track and switching playback must leave the new queue untouched.
		await removeButtons.nth(2).click();
		const staleUndo = get(toastStore)?.action;
		playerStore.playQueue([{ ...item(9), trackName: 'Other Song' }], 0);
		staleUndo?.run();
		expect(playerStore.queue.map((song) => song.trackName)).toEqual(['Other Song']);
		expect(get(toastStore)?.message).toBe("Playback changed, couldn't restore the removed track.");
		toastStore.hide();
		view.unmount();
	});
});
