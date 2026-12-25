/* eslint-disable @typescript-eslint/no-unsafe-function-type */
import { describe, it, expect, vi, beforeEach, afterEach, onTestFinished } from 'vitest';
import type { QueueItem } from '$lib/features/player/playback/types';

type StateCallback = (state: import('$lib/features/player/playback/types').PlaybackState) => void;
type ProgressCallback = (currentTime: number, duration: number) => void;
type ErrorCallback = (error: { code: string; message: string }) => void;

let capturedStateCallbacks: StateCallback[] = [];
let capturedProgressCallbacks: ProgressCallback[] = [];
let capturedErrorCallbacks: ErrorCallback[] = [];
// A load that nobody answers neither finishes nor fails by itself.
let serverAnswers = true;
let versionAsks = 0;

vi.mock('$lib/features/player/playback/createSource', () => ({
	ensureSourceModule: vi.fn(async () => undefined),
	createPlaybackSource: vi.fn(() => {
		capturedStateCallbacks = [];
		capturedProgressCallbacks = [];
		capturedErrorCallbacks = [];
		return {
			type: 'local' as const,
			load: vi.fn(() => (serverAnswers ? Promise.resolve() : new Promise(() => {}))),
			play: vi.fn(),
			pause: vi.fn(),
			seekTo: vi.fn(),
			setVolume: vi.fn(),
			getCurrentTime: vi.fn(() => 0),
			getDuration: vi.fn(() => 180),
			isSeekable: vi.fn(() => true),
			destroy: vi.fn(),
			onStateChange: vi.fn((cb: StateCallback) => {
				capturedStateCallbacks.push(cb);
			}),
			onReady: vi.fn(),
			onError: vi.fn((cb: ErrorCallback) => {
				capturedErrorCallbacks.push(cb);
			}),
			onProgress: vi.fn((cb: ProgressCallback) => {
				capturedProgressCallbacks.push(cb);
			})
		};
	})
}));

vi.mock('$lib/features/player/playback/playbackGateway', async (importActual) => ({
	...(await importActual<typeof import('$lib/features/player/playback/playbackGateway')>()),
	startPlaybackSession: vi.fn(async () => ({ session: 'mock-session' })),
	reportPlaybackProgress: vi.fn(async () => undefined),
	stopPlaybackSession: vi.fn(async () => undefined)
}));

const storage = new Map<string, string>();
vi.stubGlobal('localStorage', {
	getItem: vi.fn((key: string) => (storage.has(key) ? storage.get(key)! : null)),
	setItem: vi.fn((key: string, value: string) => {
		storage.set(key, value);
	}),
	removeItem: vi.fn((key: string) => {
		storage.delete(key);
	}),
	clear: vi.fn(() => {
		storage.clear();
	})
});

vi.mock('$lib/stores/toast', () => ({
	toastStore: {
		notify: vi.fn(),
		hide: vi.fn(),
		get visible() {
			return false;
		},
		get message() {
			return '';
		},
		get type() {
			return 'info' as const;
		}
	}
}));

const mockApiGet = vi.fn();
const mockApiHead = vi.fn();
vi.mock('$lib/api/client', () => ({
	api: {
		get: (...args: unknown[]) => mockApiGet(...args),
		head: (...args: unknown[]) => mockApiHead(...args),
		v3: {
			GET: async (url: string) => {
				if (url === '/api/v3/version') {
					versionAsks += 1;
					if (!serverAnswers) throw new Error('out of reach');
				}
				// Every library track is unmeasured.
				return {
					track_gain_db: null,
					track_peak: null,
					album_gain_db: null,
					album_peak: null
				};
			}
		}
	}
}));

import { playerStore } from './player.svelte';
import { toastStore } from '$lib/stores/toast';
import { radioSession } from '$lib/features/player/state/radioSession.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import {
	startPlaybackSession,
	stopPlaybackSession
} from '$lib/features/player/playback/playbackGateway';
import { streamUrlFor } from '$lib/features/player/playback/streamUrl';
import { createPlaybackSource } from '$lib/features/player/playback/createSource';
import { audioFocus } from './audioFocus.svelte';
import { skipByRating } from './skipByRating.svelte';
import { queryClient } from '$lib/queries/QueryClient';
import { muxEventStream } from '$lib/queries/events/MuxEventStream';
import { RatingQueryKeyFactory } from '$lib/queries/featureKeys';
import {
	POSITION_KEY,
	getStoredSession,
	loadStoredSession,
	storeSessionData
} from './storedSession';

function makeItem(overrides: Partial<QueueItem> = {}): QueueItem {
	const id = overrides.trackSourceId ?? `vid-${Math.random().toString(36).slice(2, 6)}`;
	return {
		trackSourceId: id,
		trackName: overrides.trackName ?? 'Test Track',
		artistName: overrides.artistName ?? 'Test Artist',
		trackNumber: overrides.trackNumber ?? 1,
		albumId: overrides.albumId ?? 'album-1',
		albumName: overrides.albumName ?? 'Test Album',
		coverUrl: overrides.coverUrl ?? null,
		sourceType: overrides.sourceType ?? 'local',
		availableSources: overrides.availableSources ?? ['local', 'jellyfin'],
		sourceIds: overrides.sourceIds ?? { local: id, jellyfin: id },
		duration: overrides.duration,
		...overrides
	};
}

function makeItems(count: number): QueueItem[] {
	return Array.from({ length: count }, (_, i) =>
		makeItem({ trackSourceId: `vid-${i}`, trackName: `Track ${i + 1}`, trackNumber: i + 1 })
	);
}

function resetPlayer(): void {
	localStorage.clear();
	playerStore.stop();
	vi.clearAllMocks();
}

describe('playerStore queue methods', () => {
	beforeEach(resetPlayer);

	describe('queue operations', () => {
		it('adds, inserts, removes, reorders and clears tracks, keeping the current index', () => {
			{
				// Appends to end of queue when queue has items.
				resetPlayer();
				playerStore.playQueue(makeItems(2));
				const newItem = makeItem({ trackName: 'New Track' });
				playerStore.addMultipleToQueue([newItem]);
				expect(playerStore.queue).toHaveLength(3);
				expect(playerStore.queue[2].trackName).toBe('New Track');
			}

			{
				// Inserts after current index.
				resetPlayer();
				playerStore.playQueue(makeItems(3));
				const newItem = makeItem({ trackName: 'Inserted' });
				playerStore.playMultipleNext([newItem]);
				expect(playerStore.queue[1].trackName).toBe('Inserted');
				expect(playerStore.queue).toHaveLength(4);
			}

			{
				// Appends all items to existing queue.
				resetPlayer();
				playerStore.playQueue(makeItems(2));
				playerStore.addMultipleToQueue(makeItems(3));
				expect(playerStore.queue).toHaveLength(5);
			}

			{
				// Inserts all items after current index.
				resetPlayer();
				playerStore.playQueue(makeItems(3));
				const newItems = makeItems(2).map((item, i) => ({ ...item, trackName: `Inserted ${i}` }));
				playerStore.playMultipleNext(newItems);
				expect(playerStore.queue).toHaveLength(5);
				expect(playerStore.queue[1].trackName).toBe('Inserted 0');
				expect(playerStore.queue[2].trackName).toBe('Inserted 1');
			}

			{
				// Stops playback when removing only item.
				resetPlayer();
				playerStore.addMultipleToQueue([makeItem()]);
				playerStore.removeFromQueue(0);
				expect(playerStore.queue).toHaveLength(0);
				expect(playerStore.isPlayerVisible).toBe(false);
			}

			{
				// Decrements currentIndex when removing item before current.
				resetPlayer();
				playerStore.playQueue(makeItems(3), 2);
				const prevIndex = playerStore.currentIndex;
				playerStore.removeFromQueue(0);
				expect(playerStore.currentIndex).toBe(prevIndex - 1);
				expect(playerStore.queue).toHaveLength(2);
			}

			{
				// Tracks currentIndex when current item is moved.
				resetPlayer();
				playerStore.playQueue(makeItems(4));
				expect(playerStore.currentIndex).toBe(0);
				playerStore.reorderQueue(0, 3);
				expect(playerStore.currentIndex).toBe(3);
			}

			{
				// Adjusts currentIndex when item moves across it.
				resetPlayer();
				playerStore.playQueue(makeItems(5), 2);
				expect(playerStore.currentIndex).toBe(2);
				playerStore.reorderQueue(0, 4);
				expect(playerStore.currentIndex).toBe(1);
			}

			{
				// Keeps current track and removes all upcoming tracks.
				resetPlayer();
				playerStore.playQueue(makeItems(3), 1);
				playerStore.clearQueue();
				expect(playerStore.queue).toHaveLength(1);
				expect(playerStore.queue[0].trackSourceId).toBe('vid-1');
				expect(playerStore.isPlayerVisible).toBe(true);
				expect(playerStore.currentIndex).toBe(0);
				expect(playerStore.upcomingQueueLength).toBe(0);
			}

			{
				// Counts remaining tracks in shuffle order.
				resetPlayer();
				playerStore.playQueue(makeItems(4), 0, true);
				playerStore.jumpToTrack(2);
				const expectedRemaining = Math.max(
					0,
					playerStore.shuffleOrder.length -
						playerStore.shuffleOrder.indexOf(playerStore.currentIndex) -
						1
				);
				expect(playerStore.upcomingQueueLength).toBe(expectedRemaining);
			}

			{
				// Sets queue and starts playback at specified index.
				resetPlayer();
				const items = makeItems(5);
				playerStore.playQueue(items, 2);
				expect(playerStore.queue).toHaveLength(5);
				expect(playerStore.currentIndex).toBe(2);
				expect(playerStore.isPlayerVisible).toBe(true);
			}
		});
	});

	describe('changeTrackSource', () => {
		it('switches the source of a queued track, never the one playing', () => {
			{
				// Is a no-op on current track with toast.
				resetPlayer();
				playerStore.playQueue(makeItems(3));
				const currentIdx = playerStore.currentIndex;
				const beforeSource = playerStore.queue[currentIdx].sourceType;
				playerStore.changeTrackSource(currentIdx, 'jellyfin');
				expect(playerStore.queue[currentIdx].sourceType).toBe(beforeSource);
				expect(toastStore.notify).toHaveBeenCalled();
			}

			{
				// Updates streamUrl for target source.
				resetPlayer();
				playerStore.playQueue(makeItems(3));
				playerStore.changeTrackSource(1, 'jellyfin');
				expect(streamUrlFor(playerStore.queue[1])).toBe('/api/v3/stream/jellyfin/vid-1');
			}
		});
	});

	describe('updateQueueItemByPlaylistTrackId', () => {
		it('updates a queued playlist entry, never the one playing', () => {
			{
				// Updates queued item matching playlistTrackId.
				resetPlayer();
				const items = makeItems(3).map((item, i) => ({ ...item, playlistTrackId: `pt-${i}` }));
				playerStore.playQueue(items);
				playerStore.updateQueueItemByPlaylistTrackId('pt-2', 'jellyfin', 'jf-new', 'opus');
				expect(playerStore.queue[2].sourceType).toBe('jellyfin');
				expect(playerStore.queue[2].trackSourceId).toBe('jf-new');
				expect(streamUrlFor(playerStore.queue[2])).toBe('/api/v3/stream/jellyfin/jf-new');
			}

			{
				// Skips currently playing track.
				resetPlayer();
				const items = makeItems(3).map((item, i) => ({ ...item, playlistTrackId: `pt-${i}` }));
				playerStore.playQueue(items);
				const currentIdx = playerStore.currentIndex;
				const before = playerStore.queue[currentIdx].sourceType;
				playerStore.updateQueueItemByPlaylistTrackId(`pt-${currentIdx}`, 'jellyfin', 'jf-new');
				expect(playerStore.queue[currentIdx].sourceType).toBe(before);
			}
		});
	});

	describe('toggleShuffle', () => {
		it('shuffles only upcoming tracks, keeping the played order', () => {
			{
				// Only shuffles upcoming tracks, not played ones.
				resetPlayer();
				playerStore.playQueue(makeItems(6), 0);
				playerStore.jumpToTrack(3);

				playerStore.toggleShuffle();

				expect(playerStore.shuffleOrder).toHaveLength(6);
				expect(playerStore.shuffleOrder.slice(0, 3)).toEqual([0, 1, 2]);
				expect(playerStore.shuffleOrder[3]).toBe(3);
				const upcomingPart = playerStore.shuffleOrder.slice(4);
				expect(upcomingPart.sort()).toEqual([4, 5]);
			}

			{
				// Preserves played order when toggled at end of queue.
				resetPlayer();
				playerStore.playQueue(makeItems(4), 0);
				playerStore.jumpToTrack(3);

				playerStore.toggleShuffle();
				expect(playerStore.shuffleOrder.slice(0, 3)).toEqual([0, 1, 2]);
				expect(playerStore.shuffleOrder[3]).toBe(3);
			}
		});
	});

	describe('queueOrigin tagging', () => {
		it('stamps what a queue started with as context and what was added as manual', () => {
			{
				// PlayQueue stamps items as context.
				resetPlayer();
				playerStore.playQueue(makeItems(3));
				expect(playerStore.queue.every((i) => i.queueOrigin === 'context')).toBe(true);
			}

			{
				// AddToQueue stamps item as manual.
				resetPlayer();
				playerStore.playQueue(makeItems(2));
				playerStore.addMultipleToQueue([makeItem({ trackName: 'Manual' })]);
				expect(playerStore.queue[2].queueOrigin).toBe('manual');
			}

			{
				// Does not overwrite existing context origin on playQueue.
				resetPlayer();
				const items = makeItems(2);
				items[0].queueOrigin = 'manual';
				playerStore.playQueue(items);
				expect(playerStore.queue[0].queueOrigin).toBe('context');
			}
		});
	});

	describe('played track cleanup', () => {
		it('drops played manual tracks and keeps at most three played context tracks', async () => {
			{
				// Removes manual tracks after advancing past them.
				resetPlayer();
				playerStore.playQueue(makeItems(2));
				playerStore.playMultipleNext([makeItem({ trackName: 'Manual Next' })]);
				expect(playerStore.queue).toHaveLength(3);

				playerStore.jumpToTrack(1);
				playerStore.nextTrack();
				await vi.waitFor(() => {
					expect(playerStore.queue.find((i) => i.trackName === 'Manual Next')).toBeUndefined();
				});
			}

			{
				// Keeps context tracks up to history cap.
				resetPlayer();
				playerStore.playQueue(makeItems(6));

				playerStore.nextTrack();
				await vi.waitFor(() => {
					expect(playerStore.currentIndex).toBeGreaterThan(0);
				});
				playerStore.nextTrack();
				await vi.waitFor(() => {
					expect(playerStore.currentIndex).toBeGreaterThan(0);
				});
				playerStore.nextTrack();
				await vi.waitFor(() => {
					expect(playerStore.currentIndex).toBeGreaterThan(0);
				});
				playerStore.nextTrack();
				await vi.waitFor(() => {
					expect(playerStore.currentIndex).toBeGreaterThan(0);
				});
				playerStore.nextTrack();
				await vi.waitFor(() => {
					const playedCount = playerStore.currentIndex;
					expect(playedCount).toBeLessThanOrEqual(3);
				});
			}

			{
				// Trims oldest context tracks beyond history cap.
				resetPlayer();
				playerStore.playQueue(makeItems(8));

				for (let i = 0; i < 6; i++) {
					playerStore.nextTrack();
					await vi.waitFor(() => {
						expect(playerStore.currentIndex).toBeGreaterThan(0);
					});
				}

				const historyBehind = playerStore.currentIndex;
				expect(historyBehind).toBeLessThanOrEqual(3);
			}
		});
	});

	describe('rating floor', () => {
		afterEach(() => {
			skipByRating.turnOff();
			queryClient.clear();
		});

		it('skips tracks rated below it, plays a picked one, and stops keeping the queue', async () => {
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
			const items = makeItems(5);
			const ids = items.map((item) => item.trackSourceId);
			queryClient.setQueryData(RatingQueryKeyFactory.lookup('user-1', [], ids, []), {
				albums: {},
				artists: {},
				tracks: { 'vid-0': 5, 'vid-1': 2, 'vid-2': 4, 'vid-3': 3, 'vid-4': 1 }
			});
			skipByRating.setMinStars(4);
			playerStore.playQueue(items);

			playerStore.nextTrack();
			await vi.waitFor(() => expect(playerStore.currentQueueItem?.trackSourceId).toBe('vid-2'));

			playerStore.jumpToTrack(
				playerStore.queue.findIndex((item) => item.trackSourceId === 'vid-3')
			);
			await vi.waitFor(() => expect(playerStore.currentQueueItem?.trackSourceId).toBe('vid-3'));
			// Loaded once its loudness is read, so its end is heard.
			await vi.waitFor(() => expect(playerStore.nowPlaying?.trackName).toBe('Track 4'));
			expect(playerStore.hasNext).toBe(false);

			const queued = playerStore.queue.length;
			capturedStateCallbacks.forEach((cb) => cb('ended'));
			await vi.waitFor(() => expect(playerStore.floorStopped).toBe(true));
			expect(playerStore.queue).toHaveLength(queued);
			expect(playerStore.isPlayerVisible).toBe(true);
		});
	});

	describe('repeat', () => {
		const signIn = (id: string) =>
			authStore.setUser({
				id,
				display_name: id,
				role: 'user',
				email: null,
				avatar_url: null,
				username: id,
				username_display: id,
				providers: ['local']
			});
		const repeatAs = (mode: string) => {
			for (let i = 0; i < 3 && playerStore.repeatMode !== mode; i++) playerStore.cycleRepeat();
			expect(playerStore.repeatMode).toBe(mode);
		};

		beforeEach(() => signIn('user-1'));
		afterEach(() => {
			signIn('user-1');
			repeatAs('off');
		});

		it('plays the queue again from the start, keeping every played track', async () => {
			repeatAs('queue');
			playerStore.playQueue(makeItems(6));
			for (let i = 1; i < 6; i++) {
				playerStore.nextTrack();
				await vi.waitFor(() => expect(playerStore.nowPlaying?.trackName).toBe(`Track ${i + 1}`));
			}
			expect(playerStore.queue).toHaveLength(6);
			expect(playerStore.currentIndex).toBe(5);

			capturedStateCallbacks.forEach((cb) => cb('ended'));
			await vi.waitFor(() => expect(playerStore.nowPlaying?.trackName).toBe('Track 1'));
			expect(playerStore.currentIndex).toBe(0);
			expect(playerStore.queue).toHaveLength(6);
		});

		it('plays a shuffled queue in a fresh order each time round', () => {
			// What the three shuffles draw. Each ends on Track 4, as the orders of a short queue often do.
			const draws = [0.9, 0.9, 0.9, 0.9, 0.9, 0, 0.9, 0, 0.9];
			const random = vi.spyOn(Math, 'random').mockImplementation(() => draws.shift() ?? 0.9);
			onTestFinished(() => random.mockRestore());
			repeatAs('queue');
			playerStore.playQueue(makeItems(4), 0, true);

			const rounds = [[], [], []].map(() =>
				Array.from({ length: 4 }, () => {
					const playing = playerStore.currentQueueItem?.trackNumber;
					playerStore.nextTrack();
					return playing;
				})
			);

			expect(rounds).toEqual([
				[1, 2, 3, 4],
				[2, 1, 3, 4],
				[3, 2, 1, 4]
			]);
		});

		it('plays this track again when it ends, while Next still moves on', async () => {
			repeatAs('one');
			playerStore.playQueue(makeItems(3));
			await vi.waitFor(() => expect(playerStore.nowPlaying?.trackName).toBe('Track 1'));
			const loads = vi.mocked(createPlaybackSource).mock.calls.length;
			const play = playerStore.playId;

			capturedStateCallbacks.forEach((cb) => cb('ended'));
			await vi.waitFor(() => expect(playerStore.playId).toBe(play + 1));
			await vi.waitFor(() => expect(playerStore.nowPlaying?.trackName).toBe('Track 1'));
			expect(vi.mocked(createPlaybackSource).mock.calls.length).toBe(loads + 1);
			expect(playerStore.currentIndex).toBe(0);

			playerStore.nextTrack();
			await vi.waitFor(() => expect(playerStore.nowPlaying?.trackName).toBe('Track 2'));
		});

		it('is kept per account in this browser, across queues', () => {
			repeatAs('queue');
			expect(localStorage.getItem('droppedneedle_player_repeat:user-1')).toBe('queue');
			playerStore.stop();
			expect(playerStore.repeatMode).toBe('queue');

			signIn('user-2');
			expect(playerStore.repeatMode).toBe('off');
			signIn('user-1');
			expect(playerStore.repeatMode).toBe('queue');
		});
	});

	describe('session migration with queueOrigin', () => {
		it('defaults missing queueOrigin to context during resume, keeping its spot through the load', async () => {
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
			const session = {
				userId: 'user-1',
				nowPlaying: {
					albumId: 'album-1',
					albumName: 'Album',
					artistName: 'Artist',
					coverUrl: null,
					sourceType: 'local',
					trackSourceId: '1',
					trackName: 'Track'
				},
				queue: [
					{
						trackSourceId: '1',
						trackName: 'Track',
						artistName: 'Artist',
						trackNumber: 1,
						albumId: 'album-1',
						albumName: 'Album',
						coverUrl: null,
						sourceType: 'local',
						availableSources: ['local']
					}
				],
				currentIndex: 0,
				progress: 61,
				shuffleEnabled: false,
				shuffleOrder: []
			};

			localStorage.setItem('droppedneedle_player_session_v3', JSON.stringify(session));
			await loadStoredSession('user-1');
			playerStore.resumeSession();

			expect(playerStore.queue[0].queueOrigin).toBe('context');
			playerStore.play();
			// The element starts at 0:00 while it loads; that is not the listener's spot.
			await vi.waitFor(() => expect(capturedProgressCallbacks).not.toHaveLength(0));
			capturedProgressCallbacks.forEach((cb) => cb(0, 180));
			expect(getStoredSession('user-1')?.progress).toBe(61);
		});
	});

	describe('radio session lifecycle', () => {
		it('ends the station when the player closes, never on a pause', () => {
			{
				// Ends the station when the player is closed.
				resetPlayer();
				const launch = radioSession.beginLaunch();
				radioSession.start(launch.generation);
				playerStore.playQueue([makeItem({ playlistTrackId: 'radio:test artist|test track' })]);

				playerStore.stop();

				expect(radioSession.active).toBe(false);
				expect(playerStore.queue).toHaveLength(0);
			}

			{
				// Keeps the fixed station queue when playback is paused.
				resetPlayer();
				const launch = radioSession.beginLaunch();
				radioSession.start(launch.generation);
				playerStore.playQueue([makeItem({ playlistTrackId: 'radio:test artist|test track' })]);

				playerStore.pause();

				expect(radioSession.active).toBe(true);
				expect(playerStore.queue).toHaveLength(1);
			}
		});
	});
});

describe('Jellyfin session lifecycle', () => {
	beforeEach(async () => {
		vi.useFakeTimers();
		localStorage.clear();
		playerStore.stop();
		// The last test's stop report goes out before its call is forgotten.
		await vi.advanceTimersByTimeAsync(0);
		vi.clearAllMocks();

		mockApiGet.mockResolvedValue({
			url: 'http://jf/Audio/1/stream?static=true',
			seekable: true
		});
		mockApiHead.mockResolvedValue(new Response(null, { status: 200 }));
	});

	afterEach(() => {
		vi.useRealTimers();
		vi.unstubAllGlobals();
		vi.stubGlobal('localStorage', {
			getItem: vi.fn((key: string) => (storage.has(key) ? storage.get(key)! : null)),
			setItem: vi.fn((key: string, value: string) => {
				storage.set(key, value);
			}),
			removeItem: vi.fn((key: string) => {
				storage.delete(key);
			}),
			clear: vi.fn(() => {
				storage.clear();
			})
		});
	});

	function makeJellyfinItem(overrides: Partial<QueueItem> = {}): QueueItem {
		return makeItem({
			sourceType: 'jellyfin',
			trackSourceId: 'jf-1',
			...overrides
		});
	}

	it('starts the session when a Jellyfin track plays, not when it loads', async () => {
		playerStore.playQueue([makeJellyfinItem()]);
		await vi.advanceTimersByTimeAsync(0);
		expect(startPlaybackSession).not.toHaveBeenCalled();

		capturedStateCallbacks.forEach((cb) => cb('playing'));
		await vi.advanceTimersByTimeAsync(0);

		expect(startPlaybackSession).toHaveBeenCalledWith({
			source: 'jellyfin',
			track_id: 'jf-1',
			position_ms: 0
		});
	});

	it('reports one play, stopped when switching tracks, through a server out of reach', async () => {
		playerStore.playQueue([
			makeJellyfinItem({ trackSourceId: 'jf-1' }),
			makeItem({ trackSourceId: 'loc-2' })
		]);
		await vi.advanceTimersByTimeAsync(0);

		capturedStateCallbacks.forEach((cb) => cb('playing'));
		capturedProgressCallbacks.forEach((cb) => cb(30, 180));
		capturedErrorCallbacks.forEach((cb) => cb({ code: 'STREAM_REFUSED', message: 'unreachable' }));
		await vi.advanceTimersByTimeAsync(2000);
		capturedStateCallbacks.forEach((cb) => cb('playing'));
		await vi.advanceTimersByTimeAsync(0);
		expect(createPlaybackSource).toHaveBeenCalledTimes(2);
		expect(startPlaybackSession).toHaveBeenCalledTimes(1);
		expect(stopPlaybackSession).not.toHaveBeenCalled();

		playerStore.nextTrack();
		await vi.advanceTimersByTimeAsync(0);

		expect(stopPlaybackSession).toHaveBeenCalledTimes(1);
		expect(stopPlaybackSession).toHaveBeenCalledWith({
			source: 'jellyfin',
			track_id: 'jf-1',
			position_ms: 30_000,
			start_position_ms: 0,
			duration_ms: 180_000
		});
	});
});

describe('beforeunload beacon', () => {
	let addEventListenerSpy: ReturnType<typeof vi.fn>;
	let sendBeaconMock: ReturnType<typeof vi.fn>;

	beforeEach(() => {
		localStorage.clear();
		playerStore.stop();
		vi.clearAllMocks();
		vi.useFakeTimers();

		mockApiGet.mockResolvedValue({
			url: 'http://jf/Audio/1/stream?static=true',
			seekable: true
		});
		mockApiHead.mockResolvedValue(new Response(null, { status: 200 }));

		const listeners = new Map<string, Set<Function>>();
		const windowStub = {
			addEventListener: vi.fn((event: string, handler: Function) => {
				const set = listeners.get(event) ?? new Set();
				set.add(handler);
				listeners.set(event, set);
			}),
			removeEventListener: vi.fn((event: string, handler: Function) => {
				listeners.get(event)?.delete(handler);
			})
		};
		vi.stubGlobal('window', windowStub);
		addEventListenerSpy = windowStub.addEventListener;

		sendBeaconMock = vi.fn(() => true);
		vi.stubGlobal('navigator', { sendBeacon: sendBeaconMock });
	});

	afterEach(() => {
		vi.useRealTimers();
		vi.unstubAllGlobals();
		vi.stubGlobal('localStorage', {
			getItem: vi.fn((key: string) => (storage.has(key) ? storage.get(key)! : null)),
			setItem: vi.fn((key: string, value: string) => {
				storage.set(key, value);
			}),
			removeItem: vi.fn((key: string) => {
				storage.delete(key);
			}),
			clear: vi.fn(() => {
				storage.clear();
			})
		});
	});

	function makeJellyfinItem(overrides: Partial<QueueItem> = {}): QueueItem {
		return makeItem({
			sourceType: 'jellyfin',
			trackSourceId: 'jf-beacon',
			...overrides
		});
	}

	it('sends beacon with correct payload on beforeunload', async () => {
		playerStore.playQueue([makeJellyfinItem()]);
		await vi.advanceTimersByTimeAsync(0);

		capturedStateCallbacks.forEach((cb) => cb('playing'));
		capturedProgressCallbacks.forEach((cb) => cb(45, 180));

		const beforeUnloadHandler = addEventListenerSpy.mock.calls.find(
			(call) => call[0] === 'beforeunload'
		)?.[1] as (() => void) | undefined;

		expect(beforeUnloadHandler).toBeDefined();
		beforeUnloadHandler!();

		expect(sendBeaconMock).toHaveBeenCalledWith('/api/v3/playback/stop', expect.any(Blob));

		const sentBlob = sendBeaconMock.mock.calls[0][1] as Blob;
		expect(sentBlob.type).toBe('application/json');
		const text = await sentBlob.text();
		const parsed = JSON.parse(text);
		expect(parsed).toEqual({
			source: 'jellyfin',
			track_id: 'jf-beacon',
			position_ms: 45000,
			start_position_ms: 0,
			duration_ms: 180000
		});
	});
});

describe('track failure reporting', () => {
	function resetFailures(): void {
		resetPlayer();
		vi.useFakeTimers();
		mockApiHead.mockResolvedValue(new Response(null, { status: 200 }));
	}

	beforeEach(resetFailures);

	afterEach(() => {
		vi.useRealTimers();
		vi.unstubAllGlobals();
		vi.stubGlobal('localStorage', {
			getItem: vi.fn((key: string) => (storage.has(key) ? storage.get(key)! : null)),
			setItem: vi.fn((key: string, value: string) => {
				storage.set(key, value);
			}),
			removeItem: vi.fn((key: string) => {
				storage.delete(key);
			}),
			clear: vi.fn(() => {
				storage.clear();
			})
		});
	});

	function fireCurrentTrackError(): void {
		capturedErrorCallbacks.forEach((cb) => cb({ code: '4', message: 'stream failed' }));
	}

	function singleSourceItems(count: number): QueueItem[] {
		return Array.from({ length: count }, (_, i) => {
			const id = `vid-${i}`;
			return makeItem({
				trackSourceId: id,
				trackName: `Track ${i + 1}`,
				trackNumber: i + 1,
				availableSources: ['local'],
				sourceIds: { local: id },
				duration: 600
			});
		});
	}

	it('retries a track once, earning the retry back only after 30 seconds heard', async () => {
		{
			// Retries the same track once, silently, before advancing.
			resetFailures();
			playerStore.playQueue(singleSourceItems(2));
			await vi.advanceTimersByTimeAsync(0);

			fireCurrentTrackError();
			await vi.advanceTimersByTimeAsync(0);

			// Retry reloads the same track instead of skipping onward.
			expect(playerStore.currentIndex).toBe(0);
			expect(toastStore.notify).not.toHaveBeenCalled();

			fireCurrentTrackError();
			await vi.advanceTimersByTimeAsync(2100);

			expect(playerStore.currentIndex).toBe(1);
			expect(toastStore.notify).toHaveBeenCalledTimes(1);
			expect(toastStore.notify).toHaveBeenCalledWith(
				'Skipped "Track 1": can\'t play it',
				'warning'
			);
		}

		{
			// Earns its retry back after 30 seconds heard, so a second drop still retries.
			resetFailures();
			playerStore.playQueue(singleSourceItems(2));
			await vi.advanceTimersByTimeAsync(0);

			for (let drop = 0; drop < 2; drop++) {
				playFor(30);
				fireCurrentTrackError();
				await vi.advanceTimersByTimeAsync(2100);
				expect(playerStore.currentIndex).toBe(0);
				expect(toastStore.notify).not.toHaveBeenCalled();
			}

			fireCurrentTrackError();
			await vi.advanceTimersByTimeAsync(2100);
			expect(playerStore.currentIndex).toBe(1);
		}

		{
			// Keeps spending its steps when it fails before 30 seconds or only seeks past them.
			resetFailures();
			playerStore.playQueue(singleSourceItems(2));
			await vi.advanceTimersByTimeAsync(0);

			playFor(29);
			fireCurrentTrackError();
			await vi.advanceTimersByTimeAsync(0);

			playFor(5);
			capturedProgressCallbacks.forEach((cb) => cb(500, 600));
			fireCurrentTrackError();
			await vi.advanceTimersByTimeAsync(2100);

			expect(playerStore.currentIndex).toBe(1);
			expect(toastStore.notify).toHaveBeenCalledTimes(1);
		}
	});

	it('picks a dropped track up where the listener was', async () => {
		playerStore.playQueue(singleSourceItems(2));
		await vi.advanceTimersByTimeAsync(0);
		capturedProgressCallbacks.forEach((cb) => cb(95, 600));

		fireCurrentTrackError();
		await vi.advanceTimersByTimeAsync(0);

		const reloaded = vi.mocked(createPlaybackSource).mock.results.at(-1)?.value;
		expect(playerStore.currentIndex).toBe(0);
		expect(reloaded.seekTo).toHaveBeenCalledWith(95);
		expect(playerStore.progress).toBe(95);
	});

	it('keeps a track paused that failed while paused, or that the browser will not play', async () => {
		playerStore.playQueue(singleSourceItems(2));
		await vi.advanceTimersByTimeAsync(0);
		capturedStateCallbacks.forEach((cb) => cb('playing'));
		capturedProgressCallbacks.forEach((cb) => cb(95, 600));
		playerStore.pause();
		capturedStateCallbacks.forEach((cb) => cb('paused'));

		capturedStateCallbacks.forEach((cb) => cb('error'));
		fireCurrentTrackError();
		await vi.advanceTimersByTimeAsync(0);

		const reloaded = vi.mocked(createPlaybackSource).mock.results.at(-1)?.value;
		expect(vi.mocked(createPlaybackSource)).toHaveBeenCalledTimes(2);
		expect(reloaded.load).toHaveBeenCalled();
		expect(reloaded.seekTo).toHaveBeenCalledWith(95);
		expect(reloaded.play).not.toHaveBeenCalled();
		expect(playerStore.playbackState).toBe('paused');

		// Play resumes it.
		playerStore.play();
		expect(reloaded.play).toHaveBeenCalledTimes(1);

		// A phone that wants a press before it plays: loaded, paused and not skipped.
		capturedStateCallbacks.forEach((cb) => cb('error'));
		capturedErrorCallbacks.forEach((cb) => cb({ code: 'AUTOPLAY_BLOCKED', message: 'blocked' }));
		await vi.advanceTimersByTimeAsync(10_000);
		expect(playerStore.playbackState).toBe('paused');
		expect(playerStore.nowPlaying?.trackName).toBe('Track 1');
		expect(vi.mocked(createPlaybackSource)).toHaveBeenCalledTimes(2);
		playerStore.play();
		expect(reloaded.play).toHaveBeenCalledTimes(2);
	});

	function playFor(seconds: number): void {
		for (let t = 1; t <= seconds; t++) {
			capturedProgressCallbacks.forEach((cb) => cb(t, 600));
		}
	}

	it('falls back to the next available source before skipping', async () => {
		const plexId = 'plex-part-key';
		const plexItem = makeItem({
			trackSourceId: plexId,
			trackName: 'Plex Track',
			sourceType: 'plex',
			availableSources: ['plex', 'local'],
			sourceIds: { plex: plexId, local: 'file-1' }
		});
		playerStore.playQueue([
			plexItem,
			makeItem({ trackSourceId: 'vid-next', trackName: 'Next Track' })
		]);
		await vi.advanceTimersByTimeAsync(0);

		fireCurrentTrackError();
		await vi.advanceTimersByTimeAsync(0);
		fireCurrentTrackError();
		await vi.advanceTimersByTimeAsync(0);

		// Same track now plays from the alternate source instead of skipping.
		expect(playerStore.currentIndex).toBe(0);
		expect(playerStore.queue[0].sourceType).toBe('local');
		expect(playerStore.queue[0].trackSourceId).toBe('file-1');
		expect(toastStore.notify).not.toHaveBeenCalled();

		fireCurrentTrackError();
		await vi.advanceTimersByTimeAsync(2100);

		expect(playerStore.currentIndex).toBe(1);
		expect(toastStore.notify).toHaveBeenCalledTimes(1);
		expect(toastStore.notify).toHaveBeenCalledWith(
			'Skipped "Plex Track": can\'t play it',
			'warning'
		);
	});

	describe('a server out of reach', () => {
		const MINUTE = 60_000;

		beforeEach(() => {
			serverAnswers = true;
			vi.stubGlobal('window', new EventTarget());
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
		});

		const loads = () => vi.mocked(createPlaybackSource).mock.results.map((result) => result.value);
		const tracks = () => playerStore.queue.map((item) => item.trackName);
		const storedQueue = () => getStoredSession('user-1')?.queue.length;

		function say(state: Parameters<StateCallback>[0]): void {
			capturedStateCallbacks.forEach((cb) => cb(state));
		}

		async function outOfReach(message = 'unreachable'): Promise<void> {
			// A try tells its own 0:00, and that it waits for data, before it fails.
			if (playerStore.playbackState === 'loading') {
				say('buffering');
				capturedProgressCallbacks.forEach((cb) => cb(0, 600));
			}
			say('error');
			capturedErrorCallbacks.forEach((cb) => cb({ code: 'STREAM_REFUSED', message }));
			await vi.advanceTimersByTimeAsync(0);
		}

		async function playThree(): Promise<void> {
			playerStore.playQueue(singleSourceItems(3));
			await vi.advanceTimersByTimeAsync(0);
			say('playing');
		}

		it('keeps the song, its spot and the queue, and plays on once it answers', async () => {
			await playThree();
			serverAnswers = false;
			say('ended');
			await vi.advanceTimersByTimeAsync(0);
			expect(loads()).toHaveLength(2);

			// The server itself is asked, and nothing loads until it answers: the part of the
			// song the browser still has would play without it.
			await outOfReach();
			versionAsks = 0;
			for (const [asked, seconds] of [2, 4, 8, 15, 30, 30].entries()) {
				await vi.advanceTimersByTimeAsync(seconds * 1000 - 1);
				expect(versionAsks).toBe(asked);
				await vi.advanceTimersByTimeAsync(1);
				expect(versionAsks).toBe(asked + 1);
			}
			expect(loads()).toHaveLength(2);
			expect(playerStore.nowPlaying?.trackName).toBe('Track 2');
			expect(tracks()).toEqual(['Track 1', 'Track 2', 'Track 3']);
			expect(playerStore.serverNote).toBe('Waiting for the server');

			// The browser is back online: at once, and nothing more once it plays.
			serverAnswers = true;
			window.dispatchEvent(new Event('online'));
			await vi.advanceTimersByTimeAsync(0);
			expect(loads()).toHaveLength(3);
			say('playing');
			expect(playerStore.isPlaying).toBe(true);
			expect(playerStore.serverNote).toBeNull();
			await vi.advanceTimersByTimeAsync(20 * MINUTE);
			expect(loads()).toHaveLength(3);

			// Between ticks the saved session writes only its small position, never the queue.
			const setItem = vi.mocked(localStorage.setItem);
			setItem.mockClear();
			await vi.advanceTimersByTimeAsync(5000);
			capturedProgressCallbacks.forEach((cb) => cb(95, 600));
			expect(setItem).toHaveBeenCalled();
			for (const [key, value] of setItem.mock.calls) {
				expect(key).toBe(POSITION_KEY);
				expect(JSON.parse(value)).not.toHaveProperty('queue');
			}

			// Cut off in the middle, however many tries it takes: back at the same spot,
			// or at the one the listener moved to during a try.
			for (const spot of [95, 300]) {
				serverAnswers = false;
				capturedProgressCallbacks.forEach((cb) => cb(95, 600));
				await outOfReach();
				await vi.advanceTimersByTimeAsync(2000);
				await outOfReach();
				await vi.advanceTimersByTimeAsync(4000);
				if (spot !== 95) playerStore.seekTo(spot);
				await outOfReach();
				serverAnswers = true;
				await vi.advanceTimersByTimeAsync(8000);
				expect(loads().at(-1).seekTo.mock.calls).toEqual([[spot]]);
				say('playing');
			}
			// A heartbeat that is answered again says so too, and nothing else is asked.
			await outOfReach();
			versionAsks = 0;
			const before = loads().length;
			muxEventStream.serverBack();
			await vi.advanceTimersByTimeAsync(0);
			muxEventStream.serverBack();
			expect([loads().length - before, versionAsks]).toEqual([1, 0]);
			say('playing');
			muxEventStream.serverBack();
			await vi.advanceTimersByTimeAsync(MINUTE);
			expect(loads()).toHaveLength(before + 1);
			await outOfReach();

			// Next works all the while.
			playerStore.nextTrack();
			await vi.advanceTimersByTimeAsync(0);
			expect(playerStore.nowPlaying?.trackName).toBe('Track 3');
			expect(playerStore.serverNote).toBeNull();
			expect(toastStore.notify).not.toHaveBeenCalled();
		});

		it('rests paused after ten minutes with the queue whole, until Play', async () => {
			await playThree();
			await outOfReach();
			let failed = 1;
			const failEachTry = async (ms: number) => {
				for (let passed = 0; passed < ms; passed += 1000) {
					await vi.advanceTimersByTimeAsync(1000);
					while (loads().length > failed) {
						failed = loads().length;
						await outOfReach();
					}
				}
			};
			await failEachTry(10 * MINUTE - 1000);
			expect(tracks()).toEqual(['Track 1', 'Track 2', 'Track 3']);
			expect(playerStore.serverNote).toBe('Waiting for the server');
			await failEachTry(1000);

			const rests = async () => {
				const before = loads().length;
				expect(playerStore.playbackState).toBe('paused');
				expect(playerStore.serverNote).toBe('Stopped waiting for the server');
				expect(tracks()).toEqual(['Track 1', 'Track 2', 'Track 3']);
				expect(storedQueue()).toBe(3);
				window.dispatchEvent(new Event('online'));
				await vi.advanceTimersByTimeAsync(60 * MINUTE);
				expect(loads()).toHaveLength(before);
			};
			await rests();

			playerStore.play();
			expect(playerStore.playbackState).toBe('loading');
			await vi.advanceTimersByTimeAsync(0);
			expect(loads().at(-1).play).toHaveBeenCalled();

			// A laptop asleep for hours wakes with a try under way that then succeeds.
			await outOfReach();
			await vi.advanceTimersByTimeAsync(2000);
			vi.setSystemTime(Date.now() + 180 * MINUTE);
			say('playing');
			await vi.advanceTimersByTimeAsync(0);
			await rests();
			expect(toastStore.notify).not.toHaveBeenCalled();
		});

		it.each([
			'restored',
			'restored, and its file gone',
			'paused',
			'paused while it waits',
			'waiting when a sample played'
		])('never starts a song by itself that was %s', async (how) => {
			const gone = how === 'restored, and its file gone';
			if (how === 'restored' || gone) {
				await playThree();
				capturedProgressCallbacks.forEach((cb) => cb(95, 600));
				playerStore.pause();
				const kept = getStoredSession('user-1')!;
				playerStore.stop();
				storeSessionData(kept);
				const position = localStorage.getItem(POSITION_KEY);
				vi.mocked(createPlaybackSource).mockClear();
				playerStore.resumeSession();
				await vi.advanceTimersByTimeAsync(0);
				// Shown at its spot, with nothing loaded: nobody listens yet.
				expect(loads()).toHaveLength(0);
				expect([playerStore.progress, playerStore.duration]).toEqual([95, 600]);
				expect(localStorage.getItem(POSITION_KEY)).toBe(position);
				if (gone) {
					// Asked for once more, as any first failure is. The song they pressed Play on
					// is gone, and nothing starts in its place.
					serverAnswers = false;
					playerStore.play();
					await vi.advanceTimersByTimeAsync(0);
					await outOfReach('missing');
					await outOfReach('missing');
					serverAnswers = true;
					expect(toastStore.notify).toHaveBeenLastCalledWith(
						expect.stringMatching(/^Can't play "Track 1"/),
						'error'
					);
				}
			} else {
				await playThree();
				capturedProgressCallbacks.forEach((cb) => cb(95, 600));
				if (how === 'paused') playerStore.pause();
				await outOfReach();
				if (how === 'paused while it waits') {
					// The server is asked just then, and its answer comes after the press.
					window.dispatchEvent(new Event('online'));
					playerStore.pause();
				}
				if (how === 'waiting when a sample played') audioFocus.claim('sample', () => {});
			}

			// The server is back, and stays back.
			const before = loads().length;
			window.dispatchEvent(new Event('online'));
			await vi.advanceTimersByTimeAsync(60 * MINUTE);
			expect(loads()).toHaveLength(before);
			expect(playerStore.playbackState).toBe(gone ? 'error' : 'paused');
			expect(playerStore.nowPlaying?.trackName).toBe('Track 1');
			expect(storedQueue()).toBe(3);

			// A press does, at the same spot: the server, or the file, is back.
			playerStore.play();
			await vi.advanceTimersByTimeAsync(0);
			expect(loads()).toHaveLength(before + 1);
			expect(loads().at(-1).play).toHaveBeenCalled();
			expect(loads().at(-1).seekTo).toHaveBeenCalledWith(95);
			say('playing');
			expect(playerStore.isPlaying).toBe(true);
			expect(playerStore.nowPlaying?.trackName).toBe('Track 1');
		});
	});

	it('takes the tracks a removal took out of the queue', async () => {
		playerStore.playQueue(singleSourceItems(3));
		await vi.advanceTimersByTimeAsync(0);

		playerStore.dropTracks(['vid-0', 'vid-2', 'not-queued']);
		await vi.advanceTimersByTimeAsync(0);

		expect(playerStore.queue.map((item) => item.trackSourceId)).toEqual(['vid-1']);
		expect(playerStore.currentIndex).toBe(0);
		expect(playerStore.nowPlaying?.trackName).toBe('Track 2');
	});
});
