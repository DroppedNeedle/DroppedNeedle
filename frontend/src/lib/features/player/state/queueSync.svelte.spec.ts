import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushSync } from 'svelte';
import { get } from 'svelte/store';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { fakeApi } from '$lib/test/api';
import { restorePlayerSession } from '$lib/shell/playerSession';
import { playerStore } from './player.svelte';
import type { PlayQueue } from '../playback/playbackGateway';
import type { PlaybackState, QueueItem } from '../playback/types';
import { jamSession, type JamView } from './jamSession.svelte';
import { getStoredSession, storeSessionData, type StoredSession } from './playerUtils';
import { followSavedQueue, queueChanged, startQueueSync } from './queueSync.svelte';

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
	vi.restoreAllMocks();
});

describe('following the saved queue', () => {
	it('takes up another app’s queue only while idle, with Undo, and saves its own on pause', async () => {
		let server = saved(['x', 'y'], 1, 200);
		let onRead = () => {};
		let landed = 300;
		const api = fakeApi({
			'GET /api/v3/me/play-queue': () => {
				onRead();
				return server;
			},
			'PUT /api/v3/me/play-queue': () => ({ changed_at: landed++ })
		});
		const reads = () => api.calls('GET /api/v3/me/play-queue').length;
		const puts = () => api.calls('PUT /api/v3/me/play-queue');
		const stored = () => getStoredSession('user-1')?.queue.map((item) => item.trackSourceId);
		const resumeSession = vi.fn();
		const seekTo = vi.fn();
		// One tab's player: it holds what it stored, unless a step gives it its
		// own session (`held`) beside another tab's stored one.
		let held: StoredSession | null = null;
		const holds = () => held ?? getStoredSession('user-1');
		const tab = $state({ playbackState: 'playing' as PlaybackState, isPlayerVisible: true });
		const player = {
			get playbackState() {
				return tab.playbackState;
			},
			set playbackState(state: PlaybackState) {
				tab.playbackState = state;
			},
			get isPlayerVisible() {
				return tab.isPlayerVisible;
			},
			set isPlayerVisible(showing: boolean) {
				tab.isPlayerVisible = showing;
			},
			get nowPlaying() {
				return holds()?.nowPlaying ?? null;
			},
			get queue() {
				return holds()?.queue ?? [];
			},
			get currentIndex() {
				return holds()?.currentIndex ?? 0;
			},
			get progress() {
				return holds()?.progress ?? 0;
			},
			get shuffleEnabled() {
				return holds()?.shuffleEnabled ?? false;
			},
			get shuffleOrder() {
				return holds()?.shuffleOrder ?? [];
			},
			resumeSession,
			seekTo
		};
		stop = startQueueSync(player);
		const mine = session([song('a')], 0);
		storeSessionData(mine);

		for (const state of ['playing', 'loading', 'buffering'] as const) {
			player.playbackState = state;
			await followSavedQueue(player, {});
		}
		expect(reads(), 'a busy tab keeps its own').toBe(0);

		// Pressing Play while the look is in flight keeps what was pressed.
		player.playbackState = 'paused';
		onRead = () => storeSessionData(session([song('p')], 0));
		expect(await followSavedQueue(player, {})).toBe(false);
		expect(stored()).toEqual(['p']);
		onRead = () => {};

		storeSessionData(mine);
		expect(await followSavedQueue(player, {})).toBe(true);
		expect(resumeSession).toHaveBeenCalledOnce();
		const taken = getStoredSession('user-1');
		expect(taken?.queue.map((item) => item.trackSourceId)).toEqual(['x', 'y']);
		expect([taken?.currentIndex, taken?.progress]).toEqual([1, 5]);
		const toast = get(toastStore);
		expect(toast?.message).toBe('Picked up your queue from Some App.');
		toast?.action?.run();
		expect(stored()).toEqual(['a']);
		// Undo sticks: after a reload the same save is not offered again.
		stop();
		stop = startQueueSync(player);
		expect(await followSavedQueue(player)).toBe(false);
		expect(stored()).toEqual(['a']);

		// The same list moved on to another song, or further into it, follows
		// quietly and keeps this tab's YouTube song; a later spot only seeks.
		toastStore.hide();
		storeSessionData(session([song('x'), song('v', 'youtube'), song('y')], 2));
		server = saved(['x', 'y'], 0, 250);
		await followSavedQueue(player, { changedAt: 250 });
		expect([stored(), getStoredSession('user-1')?.currentIndex]).toEqual([['x', 'v', 'y'], 0]);
		expect(resumeSession).toHaveBeenCalledTimes(3);
		server = { ...saved(['x', 'y'], 0, 260), position_ms: 90_000 };
		await followSavedQueue(player, { changedAt: 260 });
		expect(getStoredSession('user-1')?.progress).toBe(90);
		expect([seekTo.mock.calls, resumeSession.mock.calls.length]).toEqual([[[90]], 3]);
		expect(get(toastStore)).toBeNull();

		// Closing the player drops its waiting save: hiding the tab saves nothing.
		queueChanged(session([song('closed')], 0, { progress: 30 }));
		playerStore.stop();
		Object.defineProperty(document, 'visibilityState', { value: 'hidden', configurable: true });
		document.dispatchEvent(new Event('visibilitychange'));
		Reflect.deleteProperty(document, 'visibilityState');

		// Loading and buffering never save; a pause does, library songs in play order.
		const shuffled = (progress: number) =>
			session([song('a'), song('y', 'youtube'), song('b'), song('c')], 0, {
				shuffleEnabled: true,
				shuffleOrder: [2, 0, 1, 3],
				progress
			});
		player.playbackState = 'playing';
		queueChanged(shuffled(1));
		for (const state of ['loading', 'buffering', 'playing'] as const) {
			player.playbackState = state;
			flushSync();
		}
		queueChanged(shuffled(12.3456));
		player.playbackState = 'paused';
		await vi.waitFor(() => expect(puts()).toHaveLength(1));
		expect(puts()[0].body).toEqual({
			track_ids: ['b', 'a', 'c'],
			current_index: 1,
			position_ms: 12346
		});
		// This tab's own save comes back as an event and is left alone.
		const before = reads();
		await followSavedQueue(player, { changedAt: 300 });
		expect(reads()).toBe(before);

		// A long queue saves the 500 songs around the current one.
		player.playbackState = 'playing';
		flushSync();
		queueChanged(
			session(
				Array.from({ length: 600 }, (_, i) => song(`s${i}`)),
				550
			)
		);
		player.playbackState = 'paused';
		await vi.waitFor(() => expect(puts()).toHaveLength(2));
		const long = puts()[1].body as { track_ids: string[]; current_index: number };
		expect([long.track_ids.length, long.track_ids[long.current_index]]).toEqual([500, 's550']);

		// A song loading into a pause (a resume, a skip while paused) saves
		// nothing at once; it waits for the debounce.
		queueChanged(session([song('k1'), song('k2')], 1));
		for (const state of ['loading', 'paused'] as const) {
			player.playbackState = state;
			flushSync();
		}
		await followSavedQueue(player, { changedAt: 0 }); // waits out a save in flight
		expect(puts()).toHaveLength(2);
		queueChanged(null);

		// This tab's closed player stays closed when a save is heard, even with
		// another tab's session stored; opening the page takes it up.
		player.isPlayerVisible = false;
		storeSessionData(session([song('t')], 0));
		server = { ...saved(['z'], 0, 400), changed_by: 'DroppedNeedle web player' };
		expect(await followSavedQueue(player, { changedAt: 400 })).toBe(false);
		expect(stored()).toEqual(['t']);
		storeSessionData(null);
		expect(await followSavedQueue(player)).toBe(true);
		expect(get(toastStore)?.message).toBe('Picked up your queue from the web player.');
		expect(get(toastStore)?.action, 'nothing to go back to').toBeUndefined();

		player.isPlayerVisible = true;
		storeSessionData(session([song('v', 'youtube')], 0));
		server = saved(['w'], 0, 500);
		await followSavedQueue(player, { changedAt: 500 });
		expect(get(toastStore)?.action, 'a YouTube session can’t resume').toBeUndefined();

		// Another tab's queue is stored, but this open, paused tab holds an older
		// one: the other tab's save is news here, Undo brings back this tab's own,
		// and nothing is saved back.
		held = session([song('b1')], 0);
		storeSessionData(session([song('o1'), song('o2')], 1, { progress: 3 }));
		server = {
			...saved(['o1', 'o2'], 1, 700),
			position_ms: 3000,
			changed_by: 'DroppedNeedle web player'
		};
		const sent = puts().length;
		expect(await followSavedQueue(player, { changedAt: 700 })).toBe(true);
		expect(get(toastStore)?.message).toBe('Picked up your queue from the web player.');
		get(toastStore)?.action?.run();
		expect(stored()).toEqual(['b1']);
		expect(puts()).toHaveLength(sent);
		held = null;

		// Starting a song while the page-open look is out keeps that song going.
		const resume = vi.spyOn(playerStore, 'resumeSession').mockImplementation(() => {});
		const state = vi.spyOn(playerStore, 'playbackState', 'get').mockReturnValue('idle');
		storeSessionData(session([song('old')], 0));
		server = saved(['n'], 0, 600);
		onRead = () => {
			storeSessionData(session([song('tapped')], 0));
			state.mockReturnValue('loading');
		};
		await restorePlayerSession();
		expect(resume).not.toHaveBeenCalled();
		expect(stored()).toEqual(['tapped']);
		resume.mockRestore();
		state.mockRestore();
	});

	it('stands aside while the person is in a Jam', async () => {
		const api = fakeApi({
			'GET /api/v3/me/play-queue': saved(['x'], 0, 900),
			'PUT /api/v3/me/play-queue': { changed_at: 800 }
		});
		const player = {
			playbackState: 'paused' as PlaybackState,
			isPlayerVisible: true,
			nowPlaying: null,
			queue: [],
			currentIndex: 0,
			progress: 0,
			shuffleEnabled: false,
			shuffleOrder: [],
			resumeSession: vi.fn(),
			seekTo: vi.fn()
		};
		stop = startQueueSync(player);
		const hide = () => {
			Object.defineProperty(document, 'visibilityState', { value: 'hidden', configurable: true });
			document.dispatchEvent(new Event('visibilitychange'));
			Reflect.deleteProperty(document, 'visibilityState');
		};
		// Only whether there is a Jam matters here.
		jamSession.apply({ id: 'jam-1' } as JamView);
		try {
			queueChanged(session([song('jam-song')], 0));
			hide();
			expect(await followSavedQueue(player, {})).toBe(false);
			expect(api.calls('PUT /api/v3/me/play-queue')).toHaveLength(0);
			expect(api.calls('GET /api/v3/me/play-queue')).toHaveLength(0);
		} finally {
			jamSession.apply(null);
		}
		// Out of the Jam, the same steps save and look again.
		queueChanged(session([song('mine')], 0));
		hide();
		await vi.waitFor(() => expect(api.calls('PUT /api/v3/me/play-queue')).toHaveLength(1));
		expect(await followSavedQueue(player, {})).toBe(true);
	});
});
