import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { components } from '$lib/api/v3/openapi';
import type { PlaybackState, QueueItem } from '$lib/features/player/playback/types';
import { makeQueueItem, stubLocalStorage } from '$lib/test/fixtures';

type DjPicksRequest = components['schemas']['DjPicksRequest'];
type DjPicksResponse = components['schemas']['DjPicksResponse'];
type SoundTrackItem = components['schemas']['SoundTrackItem'];

const storage = stubLocalStorage().store;

vi.mock('$lib/stores/toast', () => ({
	toastStore: {
		notify: vi.fn(),
		show: vi.fn(),
		hide: vi.fn()
	}
}));

const mockEngine = {
	running: true,
	holdFade: vi.fn(),
	fade: vi.fn(),
	setLevel: vi.fn()
};
vi.mock('$lib/features/player/playback/audioElement', async (importActual) => ({
	...(await importActual<typeof import('$lib/features/player/playback/audioElement')>()),
	tryGetAudioEngine: () => mockEngine,
	resumeAudioEngine: vi.fn(async () => undefined),
	claimDeck: vi.fn()
}));

import { NativeAudioSource } from '$lib/features/player/playback/NativeAudioSource';
import { createTransition } from '$lib/features/player/playback/transition';
import { createQueueEdits, MAX_UNDO, type QueueState } from './playerQueueMethods';
import { crossfade } from './crossfade.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import {
	createQueueDj,
	findBridgeBoundary,
	isInTransitionFence,
	pickToQueueItem,
	type QueueDjPlayer
} from './queueDj.svelte';

function makeTrack(
	id: string,
	albumId: string,
	trackNumber: number,
	overrides: Partial<QueueItem> = {}
): QueueItem {
	return makeQueueItem({
		entryId: `e-${id}`,
		trackSourceId: id,
		trackName: `Track ${id}`,
		artistName: `Artist ${albumId}`,
		trackNumber,
		discNumber: 1,
		albumId,
		albumName: `Album ${albumId}`,
		format: 'flac',
		duration: 200,
		playedFrom: { kind: 'album', id: albumId },
		...overrides
	});
}

function soundTrack(
	id: string,
	albumId: string,
	trackNumber: number,
	place: SoundTrackItem['place'] = 'yours'
): SoundTrackItem {
	return {
		track_id: id,
		title: `Pick ${id}`,
		artist_name: `Artist ${id}`,
		artist_id: `art-${id}`,
		album_id: albumId,
		album_title: `Album ${albumId}`,
		art_missing: false,
		track_number: trackNumber,
		disc_number: 1,
		duration_seconds: 210,
		format: 'flac',
		bit_rate: 950,
		sample_rate: 44100,
		channels: 2,
		place,
		playable: true
	};
}

function makeFakeQueueHolder(initial: QueueState) {
	let state: QueueState = {
		queue: [...initial.queue],
		currentIndex: initial.currentIndex,
		shuffleEnabled: initial.shuffleEnabled,
		shuffleOrder: [...initial.shuffleOrder]
	};
	const load = vi.fn();
	const start = vi.fn();
	const stop = vi.fn();
	const persist = vi.fn();
	const edits = createQueueEdits({
		read: () => state,
		set: (next) => {
			state = {
				queue: next.queue ?? state.queue,
				currentIndex: next.currentIndex ?? state.currentIndex,
				shuffleEnabled: next.shuffleEnabled ?? state.shuffleEnabled,
				shuffleOrder: next.shuffleOrder ?? state.shuffleOrder
			};
		},
		shared: () => null,
		own: (fn) => fn,
		persist,
		load,
		start,
		stop
	});
	return {
		get state() {
			return state;
		},
		edits,
		load,
		start,
		stop,
		persist
	};
}

describe('atomic applyQueueEdit and Shuffle-aware entry-ID Undo', () => {
	it('inserts after an anchor entry without resetting playback and enforces MAX_UNDO = 5', () => {
		const holder = makeFakeQueueHolder({
			queue: [
				makeTrack('a1', 'alb-a', 1),
				makeTrack('a2', 'alb-a', 2),
				makeTrack('b1', 'alb-b', 1)
			],
			currentIndex: 0,
			shuffleEnabled: false,
			shuffleOrder: []
		});

		const edit = holder.edits.applyQueueEdit({
			insertAfterEntryId: 'e-a2',
			insert: [makeTrack('br1', 'alb-x', 3, { djMode: 'bridge', djTrace: 'Bridge 1/1' })],
			label: 'Inserted 1 bridge track'
		});

		expect(edit?.insertedEntryIds).toHaveLength(1);
		expect(holder.load).not.toHaveBeenCalled();
		expect(holder.state.currentIndex).toBe(0);
		expect(holder.state.queue.map((item) => item.trackSourceId)).toEqual(['a1', 'a2', 'br1', 'b1']);
		expect(holder.edits.canUndoQueueEdit()).toBe(true);

		// Push 5 more edits (total 6 -> oldest drops off at MAX_UNDO = 5).
		for (let i = 0; i < MAX_UNDO; i++) {
			holder.edits.applyQueueEdit({
				insert: [makeTrack(`extra-${i}`, 'alb-e', i + 1, { djMode: 'freeze' })],
				label: `Batch ${i}`
			});
		}

		let undone = 0;
		while (holder.edits.undoLastQueueEdit()) undone++;
		expect(undone).toBe(MAX_UNDO);
		expect(holder.edits.canUndoQueueEdit()).toBe(false);
		// The oldest batch ('br1') stayed because MAX_UNDO capped the stack at 5.
		expect(holder.state.queue.map((item) => item.trackSourceId)).toEqual(['a1', 'a2', 'br1', 'b1']);

		// clearQueue clears the undo stack cleanly.
		holder.edits.applyQueueEdit({
			insert: [makeTrack('tail', 'alb-t', 1, { djMode: 'freeze' })],
			label: 'Tail'
		});
		expect(holder.edits.canUndoQueueEdit()).toBe(true);
		holder.edits.clearQueue();
		expect(holder.edits.canUndoQueueEdit()).toBe(false);
	});

	it('undoes strictly within upcoming playOrder indices when Shuffle is active', () => {
		// Queue indices: 0=t0, 1=t1, 2=t2, 3=t3. Shuffle order: [2, 0, 3, 1].
		// Currently playing queue index 0 (shuffle pos 1); upcoming in playOrder are [3, 1].
		const holder = makeFakeQueueHolder({
			queue: [
				makeTrack('t0', 'a', 1),
				makeTrack('t1', 'b', 1),
				makeTrack('t2', 'c', 1),
				makeTrack('t3', 'd', 1)
			],
			currentIndex: 0,
			shuffleEnabled: true,
			shuffleOrder: [2, 0, 3, 1]
		});

		const inserted = holder.edits.applyQueueEdit({
			insertAfterEntryId: 'e-t3',
			insert: [
				makeTrack('dj1', 'x', 1, { entryId: 'dj-1', djMode: 'bridge' }),
				makeTrack('dj2', 'y', 2, { entryId: 'dj-2', djMode: 'bridge' })
			],
			label: 'Bridge in shuffle'
		});
		expect(inserted?.insertedEntryIds).toEqual(['dj-1', 'dj-2']);
		// Play order is now [t2 (played), t0 (current), t3, dj1, dj2, t1].
		const playOrderIds = () =>
			holder.state.shuffleOrder.map((idx) => holder.state.queue[idx].trackSourceId);
		expect(playOrderIds()).toEqual(['t2', 't0', 't3', 'dj1', 'dj2', 't1']);

		// Advance playback onto dj1 (raw queue index 4, shuffle pos 3):
		// now dj1 is playing, only dj2 is still upcoming!
		const dj1Idx = holder.state.queue.findIndex((i) => i.entryId === 'dj-1');
		holder.state.currentIndex = dj1Idx;

		// Undo removes ONLY dj2 (still upcoming), NEVER dj1 (currently playing)!
		expect(holder.edits.undoLastQueueEdit()).toBe(true);
		expect(holder.state.queue[holder.state.currentIndex].entryId).toBe('dj-1');
		expect(playOrderIds()).toEqual(['t2', 't0', 't3', 'dj1', 't1']);
		expect(holder.load).not.toHaveBeenCalled();
	});
});

describe('transition.ts dropPreload calls clearArm (Break-It M4)', () => {
	beforeEach(() => {
		vi.useFakeTimers();
		vi.clearAllMocks();
	});
	afterEach(() => {
		vi.useRealTimers();
		crossfade.setSeconds(0);
	});

	it('clears any armed transition timer when preload is dropped', () => {
		const handover = vi.fn(() => true);
		const refused = vi.fn();
		const transition = createTransition({ handover, refused });

		const makeMockNative = (deck: number) => {
			const src = Object.create(NativeAudioSource.prototype) as NativeAudioSource;
			Object.assign(src, {
				type: 'local',
				lease: { deck, held: () => true, played: vi.fn(), release: vi.fn() },
				isAudible: () => true,
				isReady: () => true,
				elementDuration: () => 200,
				getDuration: () => 200,
				getCurrentTime: () => 199,
				play: vi.fn(),
				destroy: vi.fn(),
				onError: vi.fn(),
				onStateChange: vi.fn()
			});
			return src;
		};

		const currentSource = makeMockNative(0);
		const preloadSource = makeMockNative(1);

		transition.follow({
			source: currentSource,
			item: makeTrack('a1', 'alb-a', 1),
			transcoded: false
		});
		transition.prepare({
			item: makeTrack('a2', 'alb-a', 2),
			source: preloadSource,
			format: null,
			seekable: true
		});

		// Arm the transition inside ARM_WINDOW_S (1.5s before end -> wait ~0.92s).
		transition.progress(199, 200);

		// Drop the preload before the armed timer fires.
		transition.drop();
		expect(preloadSource.destroy).toHaveBeenCalledTimes(1);

		// Prepare a DIFFERENT preload without calling progress() again: if clearArm()
		// was NOT called by dropPreload(), the stale timer fires against the new track!
		const replacementSource = makeMockNative(1);
		transition.prepare({
			item: makeTrack('b1', 'alb-b', 1),
			source: replacementSource,
			format: null,
			seekable: true
		});

		vi.advanceTimersByTime(1500);
		expect(handover).not.toHaveBeenCalled();
	});

	it('anchors the 5.0s transition defer fence to earliestStart(duration)', () => {
		expect(isInTransitionFence('playing', 200, 183.5, 188)).toBe(true);
		expect(isInTransitionFence('playing', 200, 183.0, 188)).toBe(true);
		expect(isInTransitionFence('playing', 200, 182.9, 188)).toBe(false);
		expect(isInTransitionFence('paused', 200, 199, 200)).toBe(false);
	});
});

describe('Queue DJ personalities and invariants', () => {
	beforeEach(() => {
		storage.clear();
		vi.clearAllMocks();
		authStore.setUser({
			id: 'dj-user',
			display_name: 'Listener',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'listener',
			username_display: 'Listener',
			providers: ['local']
		});
	});

	function makeDjHarness(initial: {
		queue: QueueItem[];
		currentIndex?: number;
		progress?: number;
		duration?: number;
		earliestStart?: number;
		playbackState?: PlaybackState;
		shared?: boolean;
		radioActive?: boolean;
		minRating?: number;
		playUnrated?: boolean;
		repeatMode?: 'off' | 'queue' | 'one';
		autoEffect?: boolean;
		fetchPicks?: (req: DjPicksRequest, signal: AbortSignal) => Promise<DjPicksResponse>;
		resolveYouTubeVideo?: (
			artist: string,
			title: string,
			signal: AbortSignal
		) => Promise<string | null>;
	}) {
		let state: QueueState = {
			queue: initial.queue,
			currentIndex: initial.currentIndex ?? 0,
			shuffleEnabled: false,
			shuffleOrder: []
		};
		let progress = initial.progress ?? 40;
		const duration = initial.duration ?? 200;
		let earliestStart = initial.earliestStart ?? duration;
		const playbackState: PlaybackState = initial.playbackState ?? 'playing';
		let playId = 1;
		let shared = initial.shared ? ({ name: 'Jam' } as QueueDjPlayer['shared']) : null;
		let radioActive = initial.radioActive ?? false;
		let minRating = initial.minRating ?? 0;
		const playUnrated = initial.playUnrated ?? true;
		let repeatMode: 'off' | 'queue' | 'one' = initial.repeatMode ?? 'off';

		const edits = createQueueEdits({
			read: () => state,
			set: (next) => {
				state = {
					queue: next.queue ?? state.queue,
					currentIndex: next.currentIndex ?? state.currentIndex,
					shuffleEnabled: next.shuffleEnabled ?? state.shuffleEnabled,
					shuffleOrder: next.shuffleOrder ?? state.shuffleOrder
				};
			},
			shared: () => shared,
			own: (fn) => fn,
			persist: vi.fn(),
			load: vi.fn(),
			start: vi.fn(),
			stop: vi.fn()
		});

		const fetchPicks = vi.fn(
			initial.fetchPicks ??
				(async (req: DjPicksRequest): Promise<DjPicksResponse> => ({
					mode: req.mode,
					picks: [],
					status_note: null
				}))
		);

		const resolveYouTubeVideo = vi.fn(
			initial.resolveYouTubeVideo ?? (async (): Promise<string | null> => null)
		);

		const player: QueueDjPlayer = {
			get queue() {
				return state.queue;
			},
			get currentIndex() {
				return state.currentIndex;
			},
			get currentQueueItem() {
				return state.queue[state.currentIndex] ?? null;
			},
			get shuffleEnabled() {
				return state.shuffleEnabled;
			},
			get shuffleOrder() {
				return state.shuffleOrder;
			},
			get playbackState() {
				return playbackState;
			},
			get progress() {
				return progress;
			},
			get duration() {
				return duration;
			},
			get playId() {
				return playId;
			},
			get shared() {
				return shared;
			},
			get repeatMode(): 'off' | 'queue' | 'one' {
				return repeatMode;
			},
			earliestTransitionStart: () => earliestStart,
			applyQueueEdit: edits.applyQueueEdit,
			undoLastQueueEdit: edits.undoLastQueueEdit,
			canUndoQueueEdit: edits.canUndoQueueEdit
		};

		const dj = createQueueDj({
			player,
			isSoundEnabled: () => true,
			isRadioActive: () => radioActive,
			getMinRating: () => (minRating > 0 ? minRating : undefined),
			getPlayUnrated: () => (minRating > 0 ? playUnrated : undefined),
			fetchPicks,
			resolveYouTubeVideo,
			autoEffect: initial.autoEffect ?? false
		});

		return {
			dj,
			player,
			edits,
			fetchPicks,
			resolveYouTubeVideo,
			setRepeatMode(next: 'off' | 'queue' | 'one') {
				repeatMode = next;
			},
			setProgress(v: number) {
				progress = v;
			},
			setEarliestStart(v: number) {
				earliestStart = v;
			},
			advanceTo(index: number) {
				state = { ...state, currentIndex: index };
				progress = 0;
				playId++;
			},
			setShared(on: boolean) {
				shared = on ? ({ name: 'Jam' } as QueueDjPlayer['shared']) : null;
			},
			setRadioActive(on: boolean) {
				radioActive = on;
			},
			setMinRating(stars: number) {
				minRating = stars;
			},
			clearQueue() {
				state = { queue: [], currentIndex: 0, shuffleEnabled: false, shuffleOrder: [] };
			},
			setQueue(items: QueueItem[]) {
				state = { queue: items, currentIndex: 0, shuffleEnabled: false, shuffleOrder: [] };
			}
		};
	}

	it('Bridge scans for the first real album boundary and never splits gapless albums', async () => {
		const queue = [
			makeTrack('a1', 'alb-a', 1),
			makeTrack('a2', 'alb-a', 2),
			makeTrack('a3', 'alb-a', 3),
			makeTrack('b1', 'alb-b', 1),
			makeTrack('b2', 'alb-b', 2)
		];
		const boundary = findBridgeBoundary(queue, 0, false, []);
		expect(boundary?.tail.trackSourceId).toBe('a3');
		expect(boundary?.head.trackSourceId).toBe('b1');

		const h = makeDjHarness({
			queue,
			minRating: 4,
			fetchPicks: async (req) => ({
				mode: req.mode,
				picks: [
					{
						kind: 'local',
						trace: 'Bridge 1/2 · 88%',
						track: soundTrack('br1', 'alb-m', 4),
						discover: null
					},
					{
						kind: 'local',
						trace: 'Bridge 2/2 · 91%',
						track: soundTrack('br2', 'alb-n', 2),
						discover: null
					}
				],
				status_note: null
			})
		});

		h.dj.setMode('bridge');
		await h.dj.evaluate();

		expect(h.fetchPicks).toHaveBeenCalledTimes(1);
		expect(h.fetchPicks.mock.calls[0][0]).toMatchObject({
			mode: 'bridge',
			current_track_id: 'a3',
			next_track_id: 'b1',
			min_rating: 4
		});
		// Album A (#1, #2, #3) stays unbroken; bridge lands right between a3 and b1!
		expect(h.player.queue.map((i) => i.trackSourceId)).toEqual([
			'a1',
			'a2',
			'a3',
			'br1',
			'br2',
			'b1',
			'b2'
		]);
		expect(h.player.queue[3].trackNumber).toBe(4);
		expect(h.player.queue[3].djMode).toBe('bridge');
		expect(h.dj.canUndo).toBe(true);
	});

	it('defers queue mutation inside the 5.0s transition fence and runs after track transition', async () => {
		const h = makeDjHarness({
			queue: [makeTrack('a1', 'alb-a', 1), makeTrack('a2', 'alb-a', 2)],
			progress: 184,
			duration: 200,
			earliestStart: 188, // 12s crossfade -> 4.0s left before crossfade starts!
			fetchPicks: async (req) => ({
				mode: req.mode,
				picks: [
					{
						kind: 'local',
						trace: 'Locked to Track a1 · very close',
						track: soundTrack('f1', 'alb-f', 1),
						discover: null
					}
				],
				status_note: null
			})
		});

		h.dj.setMode('freeze');
		await h.dj.evaluate();
		expect(h.fetchPicks).not.toHaveBeenCalled();
		expect(h.player.queue).toHaveLength(2);
		expect(h.dj.deferred).toBe(true);

		// Transition happens (next play starts at 0s -> out of fence).
		h.setProgress(0);
		h.setEarliestStart(188);
		await h.dj.evaluate();
		expect(h.fetchPicks).toHaveBeenCalledTimes(1);
		expect(h.player.queue.map((i) => i.trackSourceId)).toEqual(['a1', 'a2', 'f1']);
	});

	it('Freeze pins anchor_track_id across DJ tracks and updates on relockFreeze', async () => {
		const h = makeDjHarness({
			queue: [makeTrack('a1', 'alb-a', 1)],
			fetchPicks: async (req) => ({
				mode: req.mode,
				picks: [
					{
						kind: 'local',
						trace: 'Locked · very close',
						track: soundTrack(
							req.anchor_track_id === 'a1' ? `f-${h.fetchPicks.mock.calls.length}` : 'relocked-1',
							'alb-f',
							1
						),
						discover: null
					}
				],
				status_note: null
			})
		});

		h.dj.setMode('freeze');
		await h.dj.evaluate();
		expect(h.fetchPicks.mock.calls[0][0]).toMatchObject({
			mode: 'freeze',
			current_track_id: 'a1',
			anchor_track_id: 'a1'
		});

		// Advance onto the DJ-picked track: anchor stays locked to 'a1'!
		h.advanceTo(1);
		await h.dj.evaluate();
		expect(h.fetchPicks.mock.calls[1][0]).toMatchObject({
			mode: 'freeze',
			anchor_track_id: 'a1'
		});
		expect(h.dj.canRelockFreeze).toBe(true);

		// User clicks Re-lock: anchor moves to the currently playing track.
		h.dj.relockFreeze();
		expect(h.dj.canRelockFreeze).toBe(false);
		h.advanceTo(2);
		await h.dj.evaluate();
		expect(h.fetchPicks.mock.calls[2][0].anchor_track_id).toBe('f-1');
	});

	it('pauses completely during a Jam and passes Scout include_previews toggle cleanly', async () => {
		const h = makeDjHarness({
			queue: [makeTrack('a1', 'alb-a', 1)],
			shared: true,
			fetchPicks: async (req) => ({
				mode: req.mode,
				picks: req.include_previews
					? [
							{
								kind: 'discover_preview',
								trace: 'Discover · for your taste',
								track: null,
								discover: {
									title: 'Aja',
									artist_name: 'Steely Dan',
									artist_mbid: 'art-sd',
									album_title: 'Aja',
									release_group_mbid: '11111111-2222-4333-8444-555555555555',
									duration_seconds: 30,
									cover_url: '/api/v3/covers/release-group/11111111-2222-4333-8444-555555555555'
								}
							}
						]
					: [
							{
								kind: 'server_track',
								trace: 'On server · very close',
								track: soundTrack('srv-1', 'alb-srv', 3, 'on_server'),
								discover: null
							}
						],
				status_note: null
			})
		});

		h.dj.setMode('scout');
		await h.dj.evaluate();
		expect(h.dj.jamPaused).toBe(true);
		expect(h.dj.statusLine).toBe('Paused during Jam');
		expect(h.fetchPicks).not.toHaveBeenCalled();

		// Jam ends -> Scout runs with default include_previews = true (lazy preview item).
		h.setShared(false);
		await h.dj.evaluate();
		expect(h.fetchPicks).toHaveBeenCalledTimes(1);
		expect(h.fetchPicks.mock.calls[0][0].include_previews).toBe(true);
		expect(h.player.queue[1]).toMatchObject({
			sourceType: 'preview',
			isPreview: true,
			djMode: 'scout',
			libraryPlace: 'not_held',
			discoverPreviewQuery: { artist: 'Steely Dan', title: 'Aja' }
		});

		// Turn off 30s previews -> drops unplayed preview picks & fetches full server tracks.
		h.dj.setScoutIncludePreviews(false);
		await h.dj.evaluate();
		expect(h.fetchPicks).toHaveBeenCalledTimes(2);
		expect(h.fetchPicks.mock.calls[1][0].include_previews).toBe(false);
		expect(h.player.queue[1]).toMatchObject({
			sourceType: 'local',
			trackSourceId: 'srv-1',
			trackNumber: 3,
			djMode: 'scout',
			libraryPlace: 'on_server'
		});
	});

	it('persists Queue DJ mode without JSON quotes and migrates legacy quoted values on reload', () => {
		const h1 = makeDjHarness({ queue: [makeTrack('a1', 'alb-a', 1)] });
		h1.dj.setMode('bridge');
		expect(storage.get('droppedneedle_queue_dj_mode:dj-user')).toBe('bridge');

		// Fresh instance over populated localStorage restores 'bridge' cleanly.
		const h2 = makeDjHarness({ queue: [makeTrack('a1', 'alb-a', 1)] });
		expect(h2.dj.mode).toBe('bridge');

		// Legacy JSON-quoted values migrate cleanly too.
		storage.set('droppedneedle_queue_dj_mode:dj-user', '"freeze"');
		const h3 = makeDjHarness({ queue: [makeTrack('a1', 'alb-a', 1)] });
		expect(h3.dj.mode).toBe('freeze');

		storage.set('droppedneedle_queue_dj_mode:dj-user', '"off"');
		const h4 = makeDjHarness({ queue: [makeTrack('a1', 'alb-a', 1)] });
		expect(h4.dj.mode).toBe('off');
	});

	it('resolves Scout discover_youtube before insertion and never loops or inserts empty trackSourceId on failure', async () => {
		const insertedDuringCall: QueueItem[] = [];
		const h = makeDjHarness({
			queue: [makeTrack('a1', 'alb-a', 1)],
			fetchPicks: async (req) => ({
				mode: req.mode,
				picks: [
					{
						kind: 'discover_youtube',
						trace: 'Discover · similar artist',
						track: null,
						discover: {
							title: 'Unresolvable Track',
							artist_name: 'Unknown Band',
							artist_mbid: 'art-unk',
							album_title: 'Ghost LP',
							release_group_mbid: '22222222-3333-4444-8555-666666666666',
							duration_seconds: 210,
							cover_url: null
						}
					}
				],
				status_note: null
			}),
			resolveYouTubeVideo: async () => {
				// While hydration is pending, queue must NEVER contain an empty YouTube entry.
				insertedDuringCall.push(...h.player.queue.filter((i) => i.sourceType === 'youtube'));
				return null;
			}
		});

		h.dj.setMode('scout');
		h.dj.setScoutIncludePreviews(false);
		await h.dj.evaluate();
		await h.dj.evaluate();
		await h.dj.evaluate();

		expect(insertedDuringCall).toHaveLength(0);
		expect(h.player.queue.some((i) => i.sourceType === 'youtube' && i.trackSourceId === '')).toBe(
			false
		);
		expect(h.player.queue).toHaveLength(1);
		expect(h.fetchPicks).toHaveBeenCalledTimes(1);
		expect(h.resolveYouTubeVideo).toHaveBeenCalledTimes(1);

		// With previews enabled, failed hydration falls back to a playable preview item before insert.
		h.dj.setScoutIncludePreviews(true);
		await h.dj.evaluate();
		expect(h.player.queue).toHaveLength(2);
		expect(h.player.queue[1]).toMatchObject({
			sourceType: 'preview',
			isPreview: true,
			trackName: 'Unresolvable Track'
		});
		// Cached failed (artist, title) avoids hammering resolveYouTubeVideo a second time.
		expect(h.resolveYouTubeVideo).toHaveBeenCalledTimes(1);
	});

	it('drops stale fetchPicks responses on playId/relock/toggle changes and refuses missing insertAfterEntryId', async () => {
		const holder = makeFakeQueueHolder({
			queue: [makeTrack('a1', 'alb-a', 1), makeTrack('b1', 'alb-b', 1)],
			currentIndex: 0,
			shuffleEnabled: false,
			shuffleOrder: []
		});
		const refused = holder.edits.applyQueueEdit({
			insertAfterEntryId: 'e-does-not-exist',
			insert: [makeTrack('bad', 'alb-x', 1)],
			label: 'Stale bridge'
		});
		expect(refused?.insertedEntryIds).toEqual([]);
		expect(holder.state.queue.map((i) => i.trackSourceId)).toEqual(['a1', 'b1']);

		// Stale playId response is dropped when track advances mid-flight.
		let resolvePending!: (res: DjPicksResponse) => void;
		const h = makeDjHarness({
			queue: [makeTrack('a1', 'alb-a', 1), makeTrack('b1', 'alb-b', 1)],
			fetchPicks: () =>
				new Promise<DjPicksResponse>((resolve) => {
					resolvePending = resolve;
				})
		});

		h.dj.setMode('freeze');
		const pending = h.dj.evaluate();
		h.advanceTo(1);
		resolvePending({
			mode: 'freeze',
			picks: [
				{ kind: 'local', trace: 'Stale', track: soundTrack('stale-1', 'alb-s', 1), discover: null }
			],
			status_note: null
		});
		await pending;
		expect(h.player.queue.map((i) => i.trackSourceId)).toEqual(['a1', 'b1']);

		// Stale Bridge response is dropped if boundary tail/head are no longer adjacent on arrival.
		let resolveBridge!: (res: DjPicksResponse) => void;
		const hb = makeDjHarness({
			queue: [
				makeTrack('a1', 'alb-a', 1),
				makeTrack('a2', 'alb-a', 2),
				makeTrack('b1', 'alb-b', 1)
			],
			fetchPicks: () =>
				new Promise<DjPicksResponse>((resolve) => {
					resolveBridge = resolve;
				})
		});
		hb.dj.setMode('bridge');
		const bridgePending = hb.dj.evaluate();
		// Remove b1 while bridge request is in flight.
		hb.edits.removeFromQueue(2);
		resolveBridge({
			mode: 'bridge',
			picks: [
				{
					kind: 'local',
					trace: 'Stale bridge',
					track: soundTrack('br-stale', 'alb-m', 1),
					discover: null
				}
			],
			status_note: null
		});
		await bridgePending;
		expect(hb.player.queue.map((i) => i.trackSourceId)).toEqual(['a1', 'a2']);
	});

	it('skips the 5.0s transition fence when upcoming is empty or playing a non-crossfaded source', async () => {
		const emptyUpcoming = makeDjHarness({
			queue: [makeTrack('a1', 'alb-a', 1)],
			progress: 185,
			duration: 200,
			earliestStart: 188,
			fetchPicks: async (req) => ({
				mode: req.mode,
				picks: [
					{
						kind: 'local',
						trace: 'Last-second fill',
						track: soundTrack('f1', 'alb-f', 1),
						discover: null
					}
				],
				status_note: null
			})
		});
		emptyUpcoming.dj.setMode('freeze');
		await emptyUpcoming.dj.evaluate();
		expect(emptyUpcoming.dj.deferred).toBe(false);
		expect(emptyUpcoming.fetchPicks).toHaveBeenCalledTimes(1);
		expect(emptyUpcoming.player.queue.map((i) => i.trackSourceId)).toEqual(['a1', 'f1']);

		const previewPlaying = makeDjHarness({
			queue: [
				makeTrack('a1', 'alb-a', 1),
				makeTrack('prev-1', 'alb-p', 1, { sourceType: 'preview', isPreview: true, duration: 30 }),
				makeTrack('a2', 'alb-a', 2)
			],
			currentIndex: 1,
			progress: 28,
			duration: 30,
			earliestStart: 30,
			fetchPicks: async (req) => ({
				mode: req.mode,
				picks: [
					{
						kind: 'local',
						trace: 'Preview fill',
						track: soundTrack('f2', 'alb-f', 2),
						discover: null
					}
				],
				status_note: null
			})
		});
		previewPlaying.dj.setMode('deep_cut');
		await previewPlaying.dj.evaluate();
		expect(previewPlaying.dj.deferred).toBe(false);
		expect(previewPlaying.fetchPicks).toHaveBeenCalledTimes(1);
		expect(previewPlaying.player.queue.map((i) => i.trackSourceId)).toEqual([
			'a1',
			'prev-1',
			'a2',
			'f2'
		]);
	});

	it('leaves suppression untouched when undo is a no-op', async () => {
		const noopUndo = makeDjHarness({
			queue: [makeTrack('a1', 'alb-a', 1)],
			fetchPicks: async (req) => ({
				mode: req.mode,
				picks: [
					{
						kind: 'local',
						trace: 'Filled after no-op undo',
						track: soundTrack('u1', 'alb-u', 1),
						discover: null
					}
				],
				status_note: null
			})
		});
		noopUndo.dj.setMode('freeze');
		expect(noopUndo.dj.undo()).toBe(false);
		await noopUndo.dj.evaluate();
		expect(noopUndo.fetchPicks).toHaveBeenCalledTimes(1);
		expect(noopUndo.player.queue.map((i) => i.trackSourceId)).toEqual(['a1', 'u1']);
	});

	it('stages Bridge one album boundary at a time, preserves status, and bridges the next boundary once past it', async () => {
		const h = makeDjHarness({
			queue: [
				makeTrack('a1', 'alb-a', 1),
				makeTrack('b1', 'alb-b', 1),
				makeTrack('c1', 'alb-c', 1)
			],
			fetchPicks: async (req) => {
				if (req.current_track_id === 'a1' && req.next_track_id === 'b1') {
					return {
						mode: req.mode,
						picks: [
							{
								kind: 'local',
								trace: 'Bridge 1/2 · 78%',
								track: soundTrack('br1', 'alb-x', 1),
								discover: null
							},
							{
								kind: 'local',
								trace: 'Bridge 2/2 · 82%',
								track: soundTrack('br2', 'alb-y', 2),
								discover: null
							}
						],
						status_note: null
					};
				}
				return {
					mode: req.mode,
					picks: [
						{
							kind: 'local',
							trace: 'Bridge 1/1 · 84%',
							track: soundTrack('br3', 'alb-z', 1),
							discover: null
						}
					],
					status_note: null
				};
			}
		});

		h.dj.setMode('bridge');
		await h.dj.evaluate();

		expect(h.fetchPicks).toHaveBeenCalledTimes(1);
		expect(h.player.queue.map((i) => i.trackSourceId)).toEqual(['a1', 'br1', 'br2', 'b1', 'c1']);
		expect(h.dj.statusLine).toBe('Inserted 2 bridge tracks');

		// Re-evaluating immediately after insert must NOT cascade onto boundary #2 (b1 -> c1).
		expect(findBridgeBoundary(h.player.queue, 0, false, [])).toBeNull();
		await h.dj.evaluate();
		expect(h.fetchPicks).toHaveBeenCalledTimes(1);
		expect(h.dj.statusLine).toBe('Inserted 2 bridge tracks');

		// While boundary #1's bridge tracks are still ahead (on br1, with br2 ahead), still hold off.
		h.advanceTo(1);
		expect(findBridgeBoundary(h.player.queue, 1, false, [])).toBeNull();
		await h.dj.evaluate();
		expect(h.fetchPicks).toHaveBeenCalledTimes(1);
		expect(h.dj.statusLine).toBe('Bridge staged ahead');

		// Once playback advances past boundary #1 onto b1, boundary #2 (b1 -> c1) bridges automatically.
		h.advanceTo(3);
		await h.dj.evaluate();
		expect(h.fetchPicks).toHaveBeenCalledTimes(2);
		expect(h.fetchPicks.mock.calls[1][0]).toMatchObject({
			mode: 'bridge',
			current_track_id: 'b1',
			next_track_id: 'c1'
		});
		expect(h.player.queue.map((i) => i.trackSourceId)).toEqual([
			'a1',
			'br1',
			'br2',
			'b1',
			'br3',
			'c1'
		]);
		expect(h.dj.statusLine).toBe('Inserted 1 bridge track');

		// Once playback passes the final bridge onto c1 with no jumps ahead, stale status clears.
		h.advanceTo(5);
		await h.dj.evaluate();
		expect(h.fetchPicks).toHaveBeenCalledTimes(2);
		expect(h.dj.statusLine).toBe('No album jump ahead to bridge.');
	});

	it('Freeze seeds current_track_id from the last upcoming local track while keeping anchor_track_id locked', async () => {
		const h = makeDjHarness({
			queue: [makeTrack('a1', 'alb-a', 1), makeTrack('a2', 'alb-a', 2)],
			fetchPicks: async (req) => ({
				mode: req.mode,
				picks: [
					{
						kind: 'local',
						trace: 'Locked · very close',
						track: soundTrack(`f${h.fetchPicks.mock.calls.length}`, 'alb-f', 1),
						discover: null
					}
				],
				status_note: null
			})
		});

		h.dj.setMode('freeze');
		await h.dj.evaluate();

		expect(h.fetchPicks).toHaveBeenCalledTimes(1);
		expect(h.fetchPicks.mock.calls[0][0]).toMatchObject({
			mode: 'freeze',
			current_track_id: 'a2',
			anchor_track_id: 'a1'
		});
		expect(h.player.queue.map((i) => i.trackSourceId)).toEqual(['a1', 'a2', 'f1']);

		// Advance to a2 (f1 is now the last upcoming local track): next pick continues from f1 while anchored to a1.
		h.advanceTo(1);
		await h.dj.evaluate();
		expect(h.fetchPicks).toHaveBeenCalledTimes(2);
		expect(h.fetchPicks.mock.calls[1][0]).toMatchObject({
			mode: 'freeze',
			current_track_id: 'f1',
			anchor_track_id: 'a1'
		});
		expect(h.player.queue.map((i) => i.trackSourceId)).toEqual(['a1', 'a2', 'f1', 'f2']);

		// Removing an unanalysed upcoming track changes prevTailId in seedKey so Freeze is never
		// poisoned in emptySeedKeys on the same playId.
		const unanalysed = makeDjHarness({
			queue: [makeTrack('a1', 'alb-a', 1), makeTrack('raw-1', 'alb-raw', 1)],
			fetchPicks: async (req) => ({
				mode: req.mode,
				picks:
					req.current_track_id === 'raw-1'
						? []
						: [
								{
									kind: 'local',
									trace: 'Locked · very close',
									track: soundTrack('f-recovered', 'alb-f', 1),
									discover: null
								}
							],
				status_note:
					req.current_track_id === 'raw-1' ? 'Current track has not been analysed yet' : null
			})
		});
		unanalysed.dj.setMode('freeze');
		await unanalysed.dj.evaluate();
		expect(unanalysed.fetchPicks).toHaveBeenCalledTimes(1);
		expect(unanalysed.fetchPicks.mock.calls[0][0].current_track_id).toBe('raw-1');
		expect(unanalysed.player.queue.map((i) => i.trackSourceId)).toEqual(['a1', 'raw-1']);

		// Remove raw-1 while still on a1 (same playId): Freeze must immediately retry with a1.
		unanalysed.edits.removeFromQueue(1);
		await unanalysed.dj.evaluate();
		expect(unanalysed.fetchPicks).toHaveBeenCalledTimes(2);
		expect(unanalysed.fetchPicks.mock.calls[1][0]).toMatchObject({
			mode: 'freeze',
			current_track_id: 'a1',
			anchor_track_id: 'a1'
		});
		expect(unanalysed.player.queue.map((i) => i.trackSourceId)).toEqual(['a1', 'f-recovered']);
	});

	it('aborts in-flight pick/YouTube fetches and clears timers when the queue empties', async () => {
		let capturedSignal: AbortSignal | null = null;
		let resolvePending!: (res: DjPicksResponse) => void;
		const h = makeDjHarness({
			queue: [makeTrack('a1', 'alb-a', 1)],
			fetchPicks: (_req, signal) => {
				capturedSignal = signal;
				return new Promise<DjPicksResponse>((resolve) => {
					resolvePending = resolve;
				});
			}
		});

		h.dj.setMode('scout');
		const pending = h.dj.evaluate();
		expect(h.dj.busy).toBe(true);
		expect(capturedSignal).not.toBeNull();
		expect(capturedSignal!.aborted).toBe(false);

		// Stopping playback empties the queue without bumping playId.
		h.clearQueue();
		await h.dj.evaluate();

		expect(capturedSignal!.aborted).toBe(true);
		expect(h.dj.busy).toBe(false);

		// A late response after the queue was cleared must never resolve YouTube or mutate the queue.
		resolvePending({
			mode: 'scout',
			picks: [
				{
					kind: 'discover_youtube',
					trace: 'Late pick',
					track: null,
					discover: {
						title: 'Late Track',
						artist_name: 'Late Artist',
						artist_mbid: null,
						album_title: 'Late Album',
						release_group_mbid: null,
						duration_seconds: 200,
						cover_url: null
					}
				}
			],
			status_note: null
		});
		await pending;
		expect(h.resolveYouTubeVideo).not.toHaveBeenCalled();
		expect(h.player.queue).toHaveLength(0);
	});

	it('re-arms retryTimer when evaluate runs before retryAt after a queue clear cancelled timers', async () => {
		vi.useFakeTimers();
		try {
			let attempt = 0;
			const h = makeDjHarness({
				queue: [makeTrack('a1', 'alb-a', 1)],
				autoEffect: true,
				fetchPicks: async (req) => {
					attempt += 1;
					if (attempt === 1) throw new Error('temporary failure');
					return {
						mode: req.mode,
						picks: [
							{
								kind: 'local',
								trace: 'Recovered',
								track: soundTrack('rec-1', 'alb-r', 1),
								discover: null
							}
						],
						status_note: null
					};
				}
			});

			h.dj.setMode('freeze');
			await h.dj.evaluate();
			expect(h.fetchPicks).toHaveBeenCalledTimes(1);

			// Clearing the queue cancels the 5 s retryTimer while retryAt stays in the future.
			h.clearQueue();
			await h.dj.evaluate();

			// Queue returns 1 s later (still before retryAt): evaluate() must re-arm retryTimer.
			await vi.advanceTimersByTimeAsync(1_000);
			h.setQueue([makeTrack('a1', 'alb-a', 1)]);
			await h.dj.evaluate();
			expect(h.fetchPicks).toHaveBeenCalledTimes(1);

			// Remaining 4 s elapse: re-armed retryTimer fires and recovers picks cleanly.
			await vi.advanceTimersByTimeAsync(4_000);
			expect(h.fetchPicks).toHaveBeenCalledTimes(2);
			expect(h.player.queue.map((i) => i.trackSourceId)).toEqual(['a1', 'rec-1']);
			h.dj.dispose();
		} finally {
			vi.useRealTimers();
		}
	});

	it('forwards audio specs from SoundTrackItem onto QueueItem', () => {
		const track: SoundTrackItem = {
			...soundTrack('hi-res', 'alb-h', 1),
			format: 'alac',
			bit_rate: 1620,
			sample_rate: 96000,
			channels: 2
		};
		const item = pickToQueueItem(
			{ kind: 'local', trace: 'Matches mood', track, discover: null },
			'bridge',
			'batch-1'
		);
		expect(item).not.toBeNull();
		expect(item?.format).toBe('alac');
		expect(item?.bitRate).toBe(1620);
		expect(item?.sampleRate).toBe(96000);
		expect(item?.audioChannels).toBe(2);
	});

	it('pauses auto-refill under Repeat Queue and passes play_unrated: false when Skip by rating excludes unrated', async () => {
		const h = makeDjHarness({
			queue: [makeTrack('a1', 'alb-a', 1)],
			minRating: 4,
			playUnrated: false,
			repeatMode: 'queue',
			fetchPicks: async (req) => ({
				mode: req.mode,
				picks: [
					{
						kind: 'local',
						trace: 'Timepiece · evening',
						track: soundTrack('tp-1', 'alb-tp', 1),
						discover: null
					}
				],
				status_note: null
			})
		});

		h.dj.setMode('timepiece');
		await h.dj.evaluate();
		expect(h.dj.repeatQueuePaused).toBe(true);
		expect(h.fetchPicks).not.toHaveBeenCalled();

		h.setRepeatMode('off');
		await h.dj.evaluate();
		expect(h.dj.repeatQueuePaused).toBe(false);
		expect(h.fetchPicks).toHaveBeenCalledTimes(1);
		expect(h.fetchPicks.mock.calls[0][0]).toMatchObject({
			mode: 'timepiece',
			min_rating: 4,
			play_unrated: false
		});
	});

	it('steers Arc/Drift/Familiarity, swaps next pick in-place, and cleans up previous mode picks on switch', async () => {
		let call = 0;
		const h = makeDjHarness({
			queue: [makeTrack('a1', 'alb-a', 1)],
			fetchPicks: async (req) => {
				call += 1;
				return {
					mode: req.mode,
					picks: [
						{
							kind: 'local',
							trace: `${req.mode} · pick ${call}`,
							track: soundTrack(`p-${call}`, `alb-p-${call}`, 1),
							discover: null
						}
					],
					status_note: null
				};
			}
		});

		h.dj.setMode('arc');
		h.dj.setArcDirection('wind_down');
		h.dj.setDrift('adventurous');
		h.dj.setFamiliarity('deep_cuts');
		await h.dj.evaluate();

		expect(h.fetchPicks.mock.calls[0][0]).toMatchObject({
			mode: 'arc',
			arc_direction: 'wind_down',
			drift: 'adventurous',
			familiarity: 'deep_cuts'
		});
		expect(h.player.queue.map((i) => i.trackSourceId)).toEqual(['a1', 'p-1']);

		// 1-click swap replaces p-1 in-place without resetting the queue.
		const swapped = await h.dj.swapNextPick();
		expect(swapped).toBe(true);
		expect(h.player.queue.map((i) => i.trackSourceId)).toEqual(['a1', 'p-2']);

		// Switching DJ mode removes unplayed picks from the previous mode cleanly.
		h.dj.setMode('deep_cut');
		expect(h.player.queue.map((i) => i.trackSourceId)).toEqual(['a1']);
	});

	it('suppresses immediate re-fill after undo() in non-Bridge modes with steering active', async () => {
		const h = makeDjHarness({
			queue: [makeTrack('a1', 'alb-a', 1)],
			minRating: 4,
			playUnrated: false,
			fetchPicks: async (req) => ({
				mode: req.mode,
				picks: [
					{
						kind: 'local',
						trace: 'Arc pick',
						track: soundTrack('p-1', 'alb-p', 1),
						discover: null
					}
				],
				status_note: null
			})
		});

		h.dj.setMode('arc');
		h.dj.setArcDirection('wind_down');
		h.dj.setDrift('tight');
		h.dj.setFamiliarity('favorites');
		await h.dj.evaluate();
		expect(h.fetchPicks).toHaveBeenCalledTimes(1);
		expect(h.player.queue.map((i) => i.trackSourceId)).toEqual(['a1', 'p-1']);

		expect(h.dj.undo()).toBe(true);
		expect(h.player.queue.map((i) => i.trackSourceId)).toEqual(['a1']);

		// Re-evaluating with the same play/steering state must stay suppressed.
		await h.dj.evaluate();
		expect(h.fetchPicks).toHaveBeenCalledTimes(1);
		expect(h.player.queue.map((i) => i.trackSourceId)).toEqual(['a1']);
	});
});
