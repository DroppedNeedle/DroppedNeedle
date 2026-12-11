import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { get } from 'svelte/store';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { fakeApi } from '$lib/test/api';
import type { PlayQueue } from '../queries/playQueue';
import type { QueueItem } from '../playback/types';
import { getStoredSession, storeSessionData, type StoredSession } from './playerUtils';
import {
	followSavedQueue,
	queueChanged,
	queueSaveFor,
	saveNow,
	startQueueSync
} from './queueSync.svelte';

const song = (id: string, sourceType: QueueItem['sourceType'] = 'local'): QueueItem => ({
	trackSourceId: id,
	trackName: `Song ${id}`,
	artistName: 'Artist',
	trackNumber: 1,
	albumId: 'album-1',
	albumName: 'Album',
	coverUrl: null,
	sourceType
});

const session = (queue: QueueItem[], currentIndex: number, extra = {}): StoredSession => ({
	userId: 'user-1',
	nowPlaying: queue[currentIndex],
	queue,
	currentIndex,
	progress: 0,
	shuffleEnabled: false,
	shuffleOrder: [],
	...extra
});

const saved = (ids: string[], current: number, changedAt: number): PlayQueue => ({
	tracks: ids.map((id) => ({
		id,
		title: `Song ${id}`,
		artist_name: 'Artist',
		album_id: 'album-1',
		album_title: 'Album',
		disc_number: 1,
		track_number: 1,
		format: 'flac'
	})),
	current_index: current,
	position_ms: 5000,
	changed_at: changedAt,
	changed_by: 'Some App'
});

let stop: (() => void) | null = null;

beforeEach(() => {
	localStorage.clear();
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
	stop?.();
	stop = null;
	toastStore.hide();
});

describe('queueSaveFor', () => {
	it('saves the library songs in play order, at most 500 around the current one', () => {
		const queue = [song('a'), song('y', 'youtube'), song('b'), song('c')];
		expect(
			queueSaveFor(
				session(queue, 0, { shuffleEnabled: true, shuffleOrder: [2, 0, 1, 3], progress: 12.3456 })
			)
		).toEqual({ track_ids: ['b', 'a', 'c'], current_index: 1, position_ms: 12346 });
		expect(queueSaveFor(session(queue, 1)), 'a YouTube song is not saved').toBeNull();

		const long = Array.from({ length: 600 }, (_, i) => song(`s${i}`));
		const save = queueSaveFor(session(long, 550));
		expect(save?.track_ids).toHaveLength(500);
		expect(save?.track_ids[save.current_index]).toBe('s550');
	});
});

describe('following the saved queue', () => {
	it('takes up another app’s queue only while idle, with Undo, and never its own save', async () => {
		let server = saved(['x', 'y'], 1, 200);
		const api = fakeApi({
			'GET /api/v3/me/play-queue': () => server,
			'PUT /api/v3/me/play-queue': () => ({ changed_at: 300 })
		});
		const mine = session([song('a')], 0);
		storeSessionData(mine);
		const player = { isPlaying: true, resumeSession: vi.fn() };

		await followSavedQueue(player);
		expect(api.calls('GET /api/v3/me/play-queue'), 'a playing tab keeps its own').toHaveLength(0);

		player.isPlaying = false;
		await followSavedQueue(player);
		expect(player.resumeSession).toHaveBeenCalledOnce();
		const taken = getStoredSession('user-1');
		expect(taken?.queue.map((item) => item.trackSourceId)).toEqual(['x', 'y']);
		expect([taken?.currentIndex, taken?.progress]).toEqual([1, 5]);
		const toast = get(toastStore);
		expect(toast?.message).toBe('Picked up your queue from Some App.');
		toast?.action?.run();
		expect(getStoredSession('user-1')?.queue.map((item) => item.trackSourceId)).toEqual(['a']);

		// The same list moved on to another song follows quietly.
		toastStore.hide();
		storeSessionData(session([song('x'), song('y')], 1));
		server = saved(['x', 'y'], 0, 250);
		await followSavedQueue(player, 250);
		expect(getStoredSession('user-1')?.currentIndex).toBe(0);
		expect(get(toastStore)).toBeNull();

		// This tab's own save comes back as an event and is left alone.
		queueChanged(session([song('a'), song('b')], 1));
		saveNow();
		await vi.waitFor(() => expect(api.calls('PUT /api/v3/me/play-queue')).toHaveLength(1));
		expect(api.calls('PUT /api/v3/me/play-queue')[0].body).toEqual({
			track_ids: ['a', 'b'],
			current_index: 1,
			position_ms: 0
		});
		const reads = api.calls('GET /api/v3/me/play-queue').length;
		await followSavedQueue(player, 300);
		expect(api.calls('GET /api/v3/me/play-queue')).toHaveLength(reads);
	});

	it('saves the queue when the player pauses', async () => {
		const api = fakeApi({ 'PUT /api/v3/me/play-queue': () => ({ changed_at: 100 }) });
		const player = $state({ isPlaying: true, resumeSession: () => {} });
		stop = startQueueSync(player);
		queueChanged(session([song('a')], 0, { progress: 42 }));
		player.isPlaying = false;
		await vi.waitFor(() =>
			expect(api.calls('PUT /api/v3/me/play-queue')[0]?.body).toEqual({
				track_ids: ['a'],
				current_index: 0,
				position_ms: 42000
			})
		);
	});
});
