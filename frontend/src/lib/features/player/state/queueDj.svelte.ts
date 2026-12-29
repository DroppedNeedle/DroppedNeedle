import { untrack } from 'svelte';
import { SvelteMap, SvelteSet } from 'svelte/reactivity';
import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { readIntegrationStatus } from '$lib/features/home/queries/home.svelte';
import type {
	PlaybackState,
	QueueDjMode,
	QueueDjSelection,
	QueueItem
} from '$lib/features/player/playback/types';
import { toastStore } from '$lib/stores/toast';
import { createUserChoice, type UserChoice } from '$lib/stores/userChoice.svelte';
import { registerUserSessionReset } from '$lib/utils/userSessionCleanup';
import { playerStore } from './player.svelte';
import type { QueueEdit, QueueEditResult } from './playerQueueMethods';
import {
	buildDjSeedKey,
	DJ_DEFER_WINDOW_S,
	findBridgeBoundary,
	formatQueueDjInsertedNote,
	formatQueueDjStatusLine,
	isBridgeBoundaryStillAdjacentInQueue,
	isInTransitionFence,
	localTrackId,
	pickToQueueItem,
	playOrder,
	scanBridgeAhead,
	youtubeCacheKey,
	type BridgeBoundary,
	type DjPick
} from './queueDjHelpers';
import {
	createQueueDjModeChoice,
	isQueueDjMode,
	parseQueueDjMode,
	QUEUE_DJ_MODE_KEY_PREFIX,
	queueDjLabel,
	queueDjModeChoice
} from './queueDjMode.svelte';
import {
	createQueueDjArcDirectionChoice,
	createQueueDjDriftChoice,
	createQueueDjFamiliarityChoice,
	DJ_ARC_DIRECTION_OPTIONS,
	DJ_DRIFT_OPTIONS,
	DJ_FAMILIARITY_OPTIONS,
	djTraceHref,
	QUEUE_DJ_MODES,
	queueDjArcDirectionChoice,
	queueDjDriftChoice,
	queueDjFamiliarityChoice,
	type ArcDirection,
	type DjDrift,
	type DjFamiliarity,
	type QueueDjOption
} from './queueDjSteering.svelte';
import { radioSession } from './radioSession.svelte';
import type { RepeatMode } from './repeat.svelte';
import type { SharedQueue } from './sharedQueue.svelte';
import { skipByRating } from './skipByRating.svelte';

export {
	DJ_ARC_DIRECTION_OPTIONS,
	DJ_DEFER_WINDOW_S,
	DJ_DRIFT_OPTIONS,
	DJ_FAMILIARITY_OPTIONS,
	djTraceHref,
	findBridgeBoundary,
	isInTransitionFence,
	isQueueDjMode,
	parseQueueDjMode,
	pickToQueueItem,
	QUEUE_DJ_MODE_KEY_PREFIX,
	QUEUE_DJ_MODES,
	queueDjLabel,
	type ArcDirection,
	type BridgeBoundary,
	type DjDrift,
	type DjFamiliarity,
	type QueueDjOption
};

type DjPicksRequest = components['schemas']['DjPicksRequest'];
type DjPicksResponse = components['schemas']['DjPicksResponse'];

export const QUEUE_DJ_SCOUT_PREVIEWS_KEY_PREFIX = 'droppedneedle_queue_dj_scout_previews';

/** Replenish non-Bridge DJs when fewer than this many tracks remain ahead. */
const REPLENISH_THRESHOLD = 2;
/** Server hard cap on `exclude_track_ids`. */
const MAX_EXCLUDES = 200;
/** Cap failed Scout YouTube hydration attempts per playId before backing off. */
const MAX_FAILED_HYDRATIONS_PER_PLAY = 2;
/** Exponential backoff steps (ms) after transient pick errors. */
const BACKOFF_MS = [5_000, 15_000, 30_000, 60_000];
/** Poll cadence (ms) ONLY while a DJ call is deferred inside the transition fence. */
const DEFER_CHECK_MS = 1_000;

export interface QueueDjPlayer {
	readonly queue: readonly QueueItem[];
	readonly currentIndex: number;
	readonly currentQueueItem: QueueItem | null;
	readonly shuffleEnabled: boolean;
	readonly shuffleOrder: readonly number[];
	readonly playbackState: PlaybackState;
	readonly progress: number;
	readonly duration: number;
	readonly playId: number;
	readonly shared: SharedQueue | null;
	readonly repeatMode: RepeatMode;
	earliestTransitionStart(): number;
	applyQueueEdit(edit: QueueEdit): QueueEditResult | undefined;
	undoLastQueueEdit(): boolean | undefined;
	canUndoQueueEdit(): boolean;
	lastUndoLabel?(): string | null;
}

export interface QueueDjDeps {
	player: QueueDjPlayer;
	isSoundEnabled: () => boolean;
	isRadioActive: () => boolean;
	getMinRating: () => number | undefined;
	getPlayUnrated?: () => boolean | undefined;
	fetchPicks: (req: DjPicksRequest, signal: AbortSignal) => Promise<DjPicksResponse>;
	resolveYouTubeVideo: (
		artist: string,
		title: string,
		signal: AbortSignal
	) => Promise<string | null>;
	/** Optional shared choice stores (default to isolated per-instance choices). */
	modeChoice?: UserChoice<QueueDjSelection>;
	driftChoice?: UserChoice<DjDrift>;
	familiarityChoice?: UserChoice<DjFamiliarity>;
	arcDirectionChoice?: UserChoice<ArcDirection>;
	/** Optional toast Undo callback fired on mode-swap cleanup. */
	notifyWithUndo?: (message: string, onUndo: () => void) => void;
	/** Run a reactive `$effect.root` watcher automatically (disable in Node unit tests). */
	autoEffect?: boolean;
}

export function createQueueDj(deps: QueueDjDeps) {
	const modeChoice = deps.modeChoice ?? createQueueDjModeChoice();
	const driftChoice = deps.driftChoice ?? createQueueDjDriftChoice();
	const familiarityChoice = deps.familiarityChoice ?? createQueueDjFamiliarityChoice();
	const arcDirectionChoice = deps.arcDirectionChoice ?? createQueueDjArcDirectionChoice();

	const scoutPreviewsChoice = createUserChoice<boolean>({
		keyPrefix: QUEUE_DJ_SCOUT_PREVIEWS_KEY_PREFIX,
		fallback: true,
		parse: (raw) => raw !== 'false' && raw !== '"false"',
		serialize: (v) => (v ? 'true' : 'false')
	});

	let busy = $state(false);
	let swappingEntryId = $state<string | null>(null);
	let deferred = $state(false);
	let statusNote = $state<string | null>(null);
	let freezeAnchorTrackId = $state<string | null>(null);
	let freezeAnchorTitle = $state<string | null>(null);

	let generation = 0;
	let batchCounter = 0;
	let inFlight: AbortController | null = null;
	let deferTimer: ReturnType<typeof setTimeout> | null = null;
	let retryTimer: ReturnType<typeof setTimeout> | null = null;
	let cleanupEffect: (() => void) | null = null;

	let lastLocalSeedId: string | null = null;
	let lastFilledPlayId: number | null = null;
	let lastObservedPlayId: number | null = null;
	let failures = 0;
	let retryAt = 0;
	const evaluatedBridgeKeys = new SvelteSet<string>();
	const emptySeedKeys = new SvelteSet<string>();
	const recentPickIds: string[] = [];
	const failedHydrationsByPlayId = new SvelteMap<number, number>();
	const failedYouTubeKeys = new SvelteSet<string>();
	let suppressedSeedKey: string | null = null;
	let suppressedBridgePlayId: number | null = null;
	let lastBridgeSeedKey: string | null = null;

	function abortInFlight(): void {
		inFlight?.abort();
		inFlight = null;
		busy = false;
	}

	function clearTimers(): void {
		if (deferTimer) {
			clearTimeout(deferTimer);
			deferTimer = null;
		}
		if (retryTimer) {
			clearTimeout(retryTimer);
			retryTimer = null;
		}
	}

	function cancelPending(): void {
		generation += 1;
		deferred = false;
		abortInFlight();
		clearTimers();
	}

	function scheduleDeferCheck(): void {
		if (deps.autoEffect === false || deferTimer) return;
		deferTimer = setTimeout(() => {
			deferTimer = null;
			void evaluate();
		}, DEFER_CHECK_MS);
	}

	function scheduleRetry(delayMs: number): void {
		if (deps.autoEffect === false) return;
		if (retryTimer) clearTimeout(retryTimer);
		retryTimer = setTimeout(() => {
			retryTimer = null;
			void evaluate();
		}, delayMs);
	}

	function upcomingItems(): QueueItem[] {
		const { queue, currentIndex, shuffleEnabled, shuffleOrder } = deps.player;
		if (queue.length === 0 || currentIndex < 0 || currentIndex >= queue.length) return [];
		const order = playOrder(queue, shuffleEnabled, shuffleOrder);
		const curPos = order.indexOf(currentIndex);
		if (curPos < 0) return [];
		return order.slice(curPos + 1).map((idx) => queue[idx]);
	}

	function findFreezePrevTailId(upcoming: readonly QueueItem[]): string | null {
		let fallback: string | null = null;
		for (let i = upcoming.length - 1; i >= 0; i--) {
			const id = localTrackId(upcoming[i]);
			if (!id) continue;
			if (upcoming[i].djMode === 'freeze') return id;
			if (!fallback) fallback = id;
		}
		return fallback;
	}

	function resolveLocalSeed(): { id: string; title: string } | null {
		const current = deps.player.currentQueueItem;
		const curLocal = localTrackId(current);
		if (curLocal && current) {
			lastLocalSeedId = curLocal;
			return { id: curLocal, title: current.trackName };
		}
		// Walk backward in play order (handles Scout previews/YouTube tracks currently playing).
		const { queue, currentIndex, shuffleEnabled, shuffleOrder } = deps.player;
		const order = playOrder(queue, shuffleEnabled, shuffleOrder);
		const curPos = order.indexOf(currentIndex);
		for (let pos = curPos - 1; pos >= 0; pos--) {
			const item = queue[order[pos]];
			const id = localTrackId(item);
			if (id && item) {
				lastLocalSeedId = id;
				return { id, title: item.trackName };
			}
		}
		return lastLocalSeedId ? { id: lastLocalSeedId, title: '' } : null;
	}

	function syncFreezeAnchor(): void {
		const current = deps.player.currentQueueItem;
		const curLocal = localTrackId(current);
		if (!curLocal || !current) return;
		if (!freezeAnchorTrackId) {
			freezeAnchorTrackId = curLocal;
			freezeAnchorTitle = current.trackName;
			return;
		}
		// If the listener started a fresh non-DJ queue that no longer contains the anchor, follow it.
		if (current.djMode !== 'freeze') {
			const anchorStillInQueue = deps.player.queue.some(
				(item) => localTrackId(item) === freezeAnchorTrackId
			);
			if (!anchorStillInQueue) {
				freezeAnchorTrackId = curLocal;
				freezeAnchorTitle = current.trackName;
			}
		}
	}

	function buildExcludes(): string[] {
		const seen = new SvelteSet<string>();
		for (const item of deps.player.queue) {
			const localId = localTrackId(item);
			if (localId) seen.add(localId);
			else if (item.albumId) seen.add(item.albumId);
		}
		for (let i = recentPickIds.length - 1; i >= 0 && seen.size < MAX_EXCLUDES; i--) {
			seen.add(recentPickIds[i]);
		}
		return Array.from(seen).slice(0, MAX_EXCLUDES);
	}

	function rememberPicks(items: readonly QueueItem[]): void {
		for (const item of items) {
			const key = localTrackId(item) ?? (item.albumId || null);
			if (key) recentPickIds.push(key);
		}
		if (recentPickIds.length > MAX_EXCLUDES) {
			recentPickIds.splice(0, recentPickIds.length - MAX_EXCLUDES);
		}
	}

	function formatInsertedNote(mode: QueueDjMode, count: number): string {
		return formatQueueDjInsertedNote(mode, count, freezeAnchorTitle, arcDirectionChoice.value);
	}

	function recordFailedYouTube(artist: string, title: string, playId: number): void {
		const cacheKey = youtubeCacheKey(artist, title);
		failedYouTubeKeys.add(cacheKey);
		if (failedYouTubeKeys.size > MAX_EXCLUDES) {
			const oldest = failedYouTubeKeys.values().next().value;
			if (oldest !== undefined) failedYouTubeKeys.delete(oldest);
		}
		failedHydrationsByPlayId.set(playId, (failedHydrationsByPlayId.get(playId) ?? 0) + 1);
	}

	async function resolvePickItems(
		picks: readonly DjPick[],
		activeMode: QueueDjMode,
		batchId: string,
		reqPlayId: number,
		includePreviews: boolean,
		signal: AbortSignal,
		gen: number
	): Promise<{ items: QueueItem[]; aborted: boolean; hadHydrationFailure: boolean }> {
		const items: QueueItem[] = [];
		let hadHydrationFailure = false;

		for (const pick of picks) {
			if (signal.aborted || gen !== generation) {
				return { items: [], aborted: true, hadHydrationFailure };
			}
			if (pick.kind !== 'discover_youtube') {
				const item = pickToQueueItem(pick, activeMode, batchId);
				if (item) items.push(item);
				continue;
			}
			const discover = pick.discover;
			if (!discover) continue;

			const cacheKey = youtubeCacheKey(discover.artist_name, discover.title);
			let videoId: string | null = null;
			if (!failedYouTubeKeys.has(cacheKey)) {
				try {
					videoId = await deps.resolveYouTubeVideo(discover.artist_name, discover.title, signal);
				} catch {
					if (signal.aborted || gen !== generation) {
						return { items: [], aborted: true, hadHydrationFailure };
					}
					videoId = null;
				}
				if (signal.aborted || gen !== generation) {
					return { items: [], aborted: true, hadHydrationFailure };
				}
			}

			if (videoId && videoId.trim()) {
				const ytItem = pickToQueueItem(pick, activeMode, batchId, videoId.trim());
				if (ytItem) items.push(ytItem);
				continue;
			}

			hadHydrationFailure = true;
			recordFailedYouTube(discover.artist_name, discover.title, reqPlayId);
			if (includePreviews) {
				const previewItem = pickToQueueItem(
					{ ...pick, kind: 'discover_preview' },
					activeMode,
					batchId
				);
				if (previewItem) items.push(previewItem);
			}
		}

		return { items, aborted: false, hadHydrationFailure };
	}

	function isBlockedByPlaybackState(): boolean {
		return (
			deps.player.shared !== null ||
			deps.isRadioActive() ||
			deps.player.repeatMode === 'one' ||
			deps.player.repeatMode === 'queue'
		);
	}

	function shouldDeferForTransition(): boolean {
		if (upcomingItems().length === 0) return false;
		const current = deps.player.currentQueueItem;
		if (current?.sourceType === 'preview' || current?.sourceType === 'youtube') return false;
		return isInTransitionFence(
			deps.player.playbackState,
			deps.player.duration,
			deps.player.progress,
			deps.player.earliestTransitionStart()
		);
	}

	function isBridgeBoundaryStillAdjacent(boundary: BridgeBoundary): boolean {
		const { queue, currentIndex, shuffleEnabled, shuffleOrder } = deps.player;
		return isBridgeBoundaryStillAdjacentInQueue(
			queue,
			currentIndex,
			shuffleEnabled,
			shuffleOrder,
			boundary
		);
	}

	async function evaluate(): Promise<void> {
		const currentPlayId = deps.player.playId;
		if (lastObservedPlayId !== null && lastObservedPlayId !== currentPlayId) {
			cancelPending();
			statusNote = null;
			if (suppressedBridgePlayId !== null && suppressedBridgePlayId !== currentPlayId) {
				suppressedBridgePlayId = null;
			}
			for (const key of failedHydrationsByPlayId.keys()) {
				if (key !== currentPlayId) failedHydrationsByPlayId.delete(key);
			}
		}
		lastObservedPlayId = currentPlayId;

		const activeMode = modeChoice.value;
		if (activeMode === 'off' || !deps.isSoundEnabled()) {
			cancelPending();
			return;
		}
		if (isBlockedByPlaybackState()) {
			cancelPending();
			return;
		}
		if (deps.player.queue.length === 0 || !deps.player.currentQueueItem) {
			cancelPending();
			return;
		}
		if (busy) return;
		if (Date.now() < retryAt) {
			if (!retryTimer) scheduleRetry(retryAt - Date.now());
			return;
		}

		if (shouldDeferForTransition()) {
			deferred = true;
			scheduleDeferCheck();
			return;
		}
		deferred = false;

		let request: DjPicksRequest;
		let seedKey: string;
		let insertAfterEntryId: string | undefined;
		let bridgeBoundary: BridgeBoundary | null = null;
		const minRating = deps.getMinRating();
		const playUnrated = minRating !== undefined ? deps.getPlayUnrated?.() : undefined;
		const drift = driftChoice.value;
		const familiarity = familiarityChoice.value;
		const arcDirection = arcDirectionChoice.value;

		if (activeMode === 'bridge') {
			if (suppressedBridgePlayId === currentPlayId) return;
			const scan = scanBridgeAhead(
				deps.player.queue,
				deps.player.currentIndex,
				deps.player.shuffleEnabled,
				deps.player.shuffleOrder,
				evaluatedBridgeKeys
			);
			if (scan.kind === 'staged') {
				if (!statusNote || statusNote === 'No album jump ahead to bridge.') {
					statusNote = 'Bridge staged ahead';
				}
				return;
			}
			if (scan.kind === 'none') {
				if (
					!statusNote ||
					statusNote === 'Bridge staged ahead' ||
					statusNote.startsWith('Inserted ')
				) {
					statusNote = 'No album jump ahead to bridge.';
				}
				return;
			}
			bridgeBoundary = scan.boundary;
			seedKey = `bridge:${bridgeBoundary.key}:${playUnrated ?? ''}:${drift}:${familiarity}`;
			if (suppressedSeedKey === seedKey) return;
			insertAfterEntryId = bridgeBoundary.tail.entryId;
			request = {
				mode: 'bridge',
				current_track_id: localTrackId(bridgeBoundary.tail)!,
				next_track_id: localTrackId(bridgeBoundary.head)!,
				exclude_track_ids: buildExcludes(),
				min_rating: minRating ?? null,
				play_unrated: playUnrated ?? null,
				drift,
				familiarity
			};
		} else {
			const upcoming = upcomingItems();
			if (upcoming.length >= REPLENISH_THRESHOLD) return;
			if (upcoming.length > 0 && lastFilledPlayId === currentPlayId) return;
			if (
				activeMode === 'scout' &&
				(failedHydrationsByPlayId.get(currentPlayId) ?? 0) >= MAX_FAILED_HYDRATIONS_PER_PLAY
			) {
				return;
			}

			if (activeMode === 'freeze') syncFreezeAnchor();

			const seed = resolveLocalSeed();
			if (!seed) {
				statusNote = 'Play a library track to guide the DJ.';
				return;
			}

			const anchorId = activeMode === 'freeze' ? (freezeAnchorTrackId ?? seed.id) : undefined;
			const prevTailId = activeMode === 'freeze' ? findFreezePrevTailId(upcoming) : null;
			const currentTrackId = prevTailId ?? seed.id;
			seedKey = buildDjSeedKey({
				mode: activeMode,
				playId: currentPlayId,
				anchorId: anchorId ?? seed.id,
				currentTrackId,
				includePreviews: scoutPreviewsChoice.value,
				playUnrated: playUnrated ?? null,
				drift,
				familiarity,
				arcDirection
			});
			if (suppressedSeedKey === seedKey || emptySeedKeys.has(seedKey)) return;

			request = {
				mode: activeMode,
				current_track_id: currentTrackId,
				anchor_track_id: anchorId ?? null,
				exclude_track_ids: buildExcludes(),
				include_previews: activeMode === 'scout' ? scoutPreviewsChoice.value : null,
				min_rating: minRating ?? null,
				play_unrated: playUnrated ?? null,
				drift,
				familiarity,
				arc_direction: activeMode === 'arc' ? arcDirection : null,
				limit: Math.max(1, REPLENISH_THRESHOLD - upcoming.length)
			};
		}

		const reqPlayId = currentPlayId;
		const reqPreviews = scoutPreviewsChoice.value;
		const reqAnchor = freezeAnchorTrackId;
		const reqDrift = drift;
		const reqFamiliarity = familiarity;
		const reqArcDirection = arcDirection;
		const gen = ++generation;
		const ctrl = new AbortController();
		inFlight = ctrl;
		busy = true;

		const isStale = (): boolean =>
			gen !== generation ||
			ctrl.signal.aborted ||
			modeChoice.value !== activeMode ||
			deps.player.playId !== reqPlayId ||
			(activeMode === 'scout' && scoutPreviewsChoice.value !== reqPreviews) ||
			(activeMode === 'freeze' && freezeAnchorTrackId !== reqAnchor) ||
			driftChoice.value !== reqDrift ||
			familiarityChoice.value !== reqFamiliarity ||
			(activeMode === 'arc' && arcDirectionChoice.value !== reqArcDirection) ||
			!deps.isSoundEnabled() ||
			isBlockedByPlaybackState() ||
			deps.player.queue.length === 0 ||
			!deps.player.currentQueueItem;

		try {
			const response = await deps.fetchPicks(request, ctrl.signal);
			if (isStale()) return;

			failures = 0;
			retryAt = 0;

			const batchId = `dj-${++batchCounter}`;
			const resolved = await resolvePickItems(
				response.picks ?? [],
				activeMode,
				batchId,
				reqPlayId,
				reqPreviews,
				ctrl.signal,
				gen
			);
			if (resolved.aborted || isStale()) return;

			// Re-check transition fence after async response/hydration so we never mutate inside crossfade.
			if (shouldDeferForTransition()) {
				deferred = true;
				scheduleDeferCheck();
				return;
			}

			if (bridgeBoundary) {
				if (!isBridgeBoundaryStillAdjacent(bridgeBoundary)) return;
				evaluatedBridgeKeys.add(bridgeBoundary.key);
			} else if (upcomingItems().length >= REPLENISH_THRESHOLD) {
				return;
			}

			const items = resolved.items;
			if (items.length === 0) {
				emptySeedKeys.add(seedKey);
				statusNote = resolved.hadHydrationFailure
					? 'Could not resolve matching tracks right now.'
					: (response.status_note ?? 'No matching tracks found right now.');
				return;
			}

			const label = formatInsertedNote(activeMode, items.length);
			const result = deps.player.applyQueueEdit({
				insertAfterEntryId,
				insert: items,
				label
			});

			if (result && result.insertedEntryIds.length > 0) {
				rememberPicks(items);
				lastFilledPlayId = deps.player.playId;
				if (bridgeBoundary) lastBridgeSeedKey = seedKey;
				statusNote = response.status_note ?? label;
			}
		} catch (error) {
			if (ctrl.signal.aborted || gen !== generation) return;
			failures += 1;
			const delay = BACKOFF_MS[Math.min(failures - 1, BACKOFF_MS.length - 1)];
			retryAt = Date.now() + delay;
			statusNote = 'Could not reach the sound engine; retrying shortly.';
			if (failures === 1) {
				console.warn('Queue DJ pick request failed', error);
			}
			scheduleRetry(delay);
		} finally {
			if (inFlight === ctrl) inFlight = null;
			if (gen === generation) busy = false;
		}
	}

	function ensureRunning(): void {
		if (deps.autoEffect === false || cleanupEffect) return;
		cleanupEffect = $effect.root(() => {
			$effect(() => {
				const activeMode = modeChoice.value;
				const enabled = deps.isSoundEnabled();
				const shared = deps.player.shared;
				const radio = deps.isRadioActive();
				const repeat = deps.player.repeatMode;
				const playId = deps.player.playId;
				const queue = deps.player.queue;
				const queueLen = queue.length;
				const currentIndex = deps.player.currentIndex;
				const shuffleEnabled = deps.player.shuffleEnabled;
				const shuffleOrder = deps.player.shuffleOrder;
				const playbackState = deps.player.playbackState;
				const previews = scoutPreviewsChoice.value;
				const anchor = freezeAnchorTrackId;
				const drift = driftChoice.value;
				const familiarity = familiarityChoice.value;
				const arcDir = arcDirectionChoice.value;
				const minRating = deps.getMinRating();
				const playUnrated = deps.getPlayUnrated?.();
				void [
					activeMode,
					enabled,
					shared,
					radio,
					repeat,
					playId,
					queue,
					queueLen,
					currentIndex,
					shuffleEnabled,
					shuffleOrder,
					playbackState,
					previews,
					anchor,
					drift,
					familiarity,
					arcDir,
					minRating,
					playUnrated
				];

				if (
					activeMode === 'off' ||
					!enabled ||
					shared !== null ||
					radio ||
					repeat === 'one' ||
					repeat === 'queue'
				) {
					cancelPending();
					return;
				}
				untrack(() => {
					void evaluate();
				});
			});
		});
	}

	function applyModeInternal(next: QueueDjSelection): void {
		cancelPending();
		failures = 0;
		retryAt = 0;
		suppressedSeedKey = null;
		suppressedBridgePlayId = null;
		lastBridgeSeedKey = null;
		evaluatedBridgeKeys.clear();
		emptySeedKeys.clear();
		failedHydrationsByPlayId.clear();
		lastFilledPlayId = null;
		statusNote = null;

		if (next === 'freeze') {
			const current = deps.player.currentQueueItem;
			const id = localTrackId(current);
			freezeAnchorTrackId = id;
			freezeAnchorTitle = id && current ? current.trackName : null;
		} else {
			freezeAnchorTrackId = null;
			freezeAnchorTitle = null;
		}

		modeChoice.set(next);
		if (next !== 'off') ensureRunning();
	}

	function setMode(next: QueueDjSelection): void {
		if (!isQueueDjMode(next)) return;
		const prev = modeChoice.value;
		if (next === prev) return;

		// Cleanly remove unplayed auto-queued picks from the previous DJ mode, with Undo.
		const removedSnapshots: Array<{ item: QueueItem; afterEntryId?: string }> = [];
		const swapPlayId = deps.player.playId;
		if (prev !== 'off' && deps.player.shared === null) {
			const { queue, currentIndex, shuffleEnabled, shuffleOrder } = deps.player;
			const order = playOrder(queue, shuffleEnabled, shuffleOrder);
			const curPos = order.indexOf(currentIndex);
			if (curPos >= 0) {
				const removeIds: string[] = [];
				let lastKeptEntryId = queue[order[curPos]]?.entryId;
				for (let pos = curPos + 1; pos < order.length; pos++) {
					const item = queue[order[pos]];
					if (item && item.djMode === prev && item.entryId) {
						removeIds.push(item.entryId);
						removedSnapshots.push({ item, afterEntryId: lastKeptEntryId });
					} else if (item?.entryId) {
						lastKeptEntryId = item.entryId;
					}
				}
				if (removeIds.length > 0) {
					deps.player.applyQueueEdit({ removeEntryIds: removeIds, recordUndo: false });
				}
			}
		}

		applyModeInternal(next);

		if (removedSnapshots.length > 0 && deps.notifyWithUndo) {
			const prevLabel = queueDjLabel(prev);
			const message =
				next === 'off'
					? `Cleared ${removedSnapshots.length} ${prevLabel} ${removedSnapshots.length === 1 ? 'pick' : 'picks'}`
					: `Switched DJ to ${queueDjLabel(next)} (cleared ${removedSnapshots.length} ${prevLabel} ${removedSnapshots.length === 1 ? 'pick' : 'picks'})`;
			const snapshots = removedSnapshots;
			deps.notifyWithUndo(message, () => {
				if (
					deps.player.playId !== swapPlayId ||
					deps.player.queue.length === 0 ||
					deps.player.shared !== null
				) {
					return;
				}
				// Remove any newly inserted upcoming picks from `next` before restoring `prev`'s picks.
				if (next !== 'off') {
					const newNextIds = upcomingItems()
						.filter((item) => item.djMode === next && item.entryId)
						.map((item) => item.entryId!);
					if (newNextIds.length > 0) {
						deps.player.applyQueueEdit({ removeEntryIds: newNextIds, recordUndo: false });
					}
				}
				// Reinsert each removed snapshot in order right after its surviving predecessor.
				for (let i = snapshots.length - 1; i >= 0; i--) {
					const snap = snapshots[i];
					deps.player.applyQueueEdit({
						...(snap.afterEntryId ? { insertAfterEntryId: snap.afterEntryId } : { insertAt: 1 }),
						insert: [snap.item],
						recordUndo: false
					});
				}
				applyModeInternal(prev);
				lastFilledPlayId = deps.player.playId;
			});
		}
	}

	function setDrift(next: DjDrift): void {
		if (driftChoice.value === next) return;
		cancelPending();
		driftChoice.set(next);
		emptySeedKeys.clear();
		suppressedSeedKey = null;
		lastFilledPlayId = null;
	}

	function setFamiliarity(next: DjFamiliarity): void {
		if (familiarityChoice.value === next) return;
		cancelPending();
		familiarityChoice.set(next);
		emptySeedKeys.clear();
		suppressedSeedKey = null;
		lastFilledPlayId = null;
	}

	function setArcDirection(next: ArcDirection): void {
		if (arcDirectionChoice.value === next) return;
		cancelPending();
		arcDirectionChoice.set(next);
		emptySeedKeys.clear();
		suppressedSeedKey = null;
		lastFilledPlayId = null;
	}

	/**
	 * Replaces one upcoming DJ-picked track in place without resetting the queue.
	 * Defaults to the first upcoming DJ pick when `targetEntryId` is omitted.
	 */
	async function swapNextPick(targetEntryId?: string): Promise<boolean> {
		if (busy || swappingEntryId !== null) return false;
		if (!deps.isSoundEnabled() || deps.player.shared !== null || deps.isRadioActive()) return false;
		const { queue, currentIndex, shuffleEnabled, shuffleOrder } = deps.player;
		if (queue.length === 0 || currentIndex < 0 || currentIndex >= queue.length) return false;

		const order = playOrder(queue, shuffleEnabled, shuffleOrder);
		const curPos = order.indexOf(currentIndex);
		if (curPos < 0) return false;

		let targetPos = -1;
		for (let pos = curPos + 1; pos < order.length; pos++) {
			const item = queue[order[pos]];
			if (!item?.entryId || !item.djMode) continue;
			if (!targetEntryId || item.entryId === targetEntryId) {
				targetPos = pos;
				break;
			}
		}
		if (targetPos < 0) return false;

		const target = queue[order[targetPos]];
		if (!target?.entryId || !target.djMode) return false;
		const prevItem = queue[order[targetPos - 1]];
		const nextItem = targetPos + 1 < order.length ? queue[order[targetPos + 1]] : null;
		const pickMode: QueueDjMode = modeChoice.value !== 'off' ? modeChoice.value : target.djMode;

		const seed =
			(prevItem && localTrackId(prevItem)
				? { id: localTrackId(prevItem)!, title: prevItem.trackName }
				: null) ?? resolveLocalSeed();
		if (!seed) return false;

		const excludes = buildExcludes();
		const targetKey = localTrackId(target) ?? (target.albumId || null);
		if (targetKey && !excludes.includes(targetKey)) {
			excludes.unshift(targetKey);
		}
		rememberPicks([target]);

		const minRating = deps.getMinRating();
		const playUnrated = minRating !== undefined ? deps.getPlayUnrated?.() : undefined;
		const reqPlayId = deps.player.playId;
		const gen = ++generation;
		const ctrl = new AbortController();
		inFlight = ctrl;
		busy = true;
		swappingEntryId = target.entryId;

		try {
			const request: DjPicksRequest = {
				mode: pickMode,
				current_track_id: seed.id,
				anchor_track_id: pickMode === 'freeze' ? (freezeAnchorTrackId ?? seed.id) : null,
				next_track_id:
					pickMode === 'bridge' && nextItem ? (localTrackId(nextItem) ?? null) : null,
				exclude_track_ids: excludes.slice(0, MAX_EXCLUDES),
				include_previews: pickMode === 'scout' ? scoutPreviewsChoice.value : null,
				min_rating: minRating ?? null,
				play_unrated: playUnrated ?? null,
				drift: driftChoice.value,
				familiarity: familiarityChoice.value,
				arc_direction: pickMode === 'arc' ? arcDirectionChoice.value : null,
				limit: 1
			};
			const response = await deps.fetchPicks(request, ctrl.signal);
			if (gen !== generation || ctrl.signal.aborted || deps.player.playId !== reqPlayId) {
				return false;
			}
			const batchId = `dj-swap-${++batchCounter}`;
			const resolved = await resolvePickItems(
				(response.picks ?? []).slice(0, 1),
				pickMode,
				batchId,
				reqPlayId,
				scoutPreviewsChoice.value,
				ctrl.signal,
				gen
			);
			if (resolved.aborted || gen !== generation || deps.player.playId !== reqPlayId) {
				return false;
			}
			const replacement = resolved.items[0];
			if (!replacement) {
				statusNote = response.status_note ?? 'No alternative pick available right now.';
				return false;
			}

			const result = deps.player.applyQueueEdit({
				removeEntryIds: [target.entryId],
				...(prevItem?.entryId ? { insertAfterEntryId: prevItem.entryId } : { insertAt: targetPos }),
				insert: [replacement],
				label: 'Swapped DJ pick'
			});
			if (result && result.insertedEntryIds.length > 0) {
				rememberPicks([replacement]);
				statusNote = `Swapped for ${replacement.trackName}`;
				return true;
			}
			return false;
		} catch (error) {
			if (!ctrl.signal.aborted && gen === generation) {
				statusNote = 'Could not swap that pick right now.';
				console.warn('Queue DJ swap pick failed', error);
			}
			return false;
		} finally {
			if (inFlight === ctrl) inFlight = null;
			if (gen === generation) {
				busy = false;
				swappingEntryId = null;
			}
		}
	}

	function relockFreeze(): void {
		if (modeChoice.value !== 'freeze') return;
		const current = deps.player.currentQueueItem;
		const id = localTrackId(current);
		if (!id || !current) return;
		cancelPending();
		freezeAnchorTrackId = id;
		freezeAnchorTitle = current.trackName;
		emptySeedKeys.clear();
		suppressedSeedKey = null;
		lastFilledPlayId = null;
		statusNote = `Locked to ${current.trackName}`;
	}

	function setScoutIncludePreviews(include: boolean): void {
		if (scoutPreviewsChoice.value === include) return;
		cancelPending();
		scoutPreviewsChoice.set(include);
		emptySeedKeys.clear();
		suppressedSeedKey = null;
		failedHydrationsByPlayId.clear();
		lastFilledPlayId = null;

		if (!include) {
			const toRemove = upcomingItems()
				.filter(
					(item) => item.djMode === 'scout' && (item.sourceType === 'preview' || item.isPreview)
				)
				.map((item) => item.entryId)
				.filter((id): id is string => Boolean(id));
			if (toRemove.length > 0) {
				deps.player.applyQueueEdit({ removeEntryIds: toRemove, recordUndo: false });
			}
		}
	}

	function undo(): boolean {
		const activeMode = modeChoice.value;
		const undone = Boolean(deps.player.undoLastQueueEdit());
		if (!undone) return false;
		if (activeMode === 'bridge') {
			const boundary = findBridgeBoundary(
				deps.player.queue,
				deps.player.currentIndex,
				deps.player.shuffleEnabled,
				deps.player.shuffleOrder
			);
			suppressedSeedKey =
				lastBridgeSeedKey ??
				(boundary ? `bridge:${boundary.key}` : `bridge:play:${deps.player.playId}`);
			suppressedBridgePlayId = deps.player.playId;
		} else if (activeMode !== 'off') {
			const seed = resolveLocalSeed();
			const seedId = seed?.id ?? '';
			const anchorId = activeMode === 'freeze' ? (freezeAnchorTrackId ?? seedId) : seedId;
			const prevTailId = activeMode === 'freeze' ? findFreezePrevTailId(upcomingItems()) : null;
			const currentTrackId = prevTailId ?? seedId;
			const minRating = deps.getMinRating();
			const playUnrated = minRating !== undefined ? (deps.getPlayUnrated?.() ?? null) : null;
			suppressedSeedKey = buildDjSeedKey({
				mode: activeMode,
				playId: deps.player.playId,
				anchorId,
				currentTrackId,
				includePreviews: scoutPreviewsChoice.value,
				playUnrated,
				drift: driftChoice.value,
				familiarity: familiarityChoice.value,
				arcDirection: arcDirectionChoice.value
			});
		}
		statusNote = 'Undid last DJ picks.';
		return true;
	}

	function reset(): void {
		cancelPending();
		statusNote = null;
		freezeAnchorTrackId = null;
		freezeAnchorTitle = null;
		lastLocalSeedId = null;
		lastFilledPlayId = null;
		lastObservedPlayId = null;
		failures = 0;
		retryAt = 0;
		suppressedSeedKey = null;
		suppressedBridgePlayId = null;
		lastBridgeSeedKey = null;
		evaluatedBridgeKeys.clear();
		emptySeedKeys.clear();
		recentPickIds.length = 0;
		failedHydrationsByPlayId.clear();
		failedYouTubeKeys.clear();
	}

	function dispose(): void {
		reset();
		cleanupEffect?.();
		cleanupEffect = null;
	}

	const jamPaused = $derived(modeChoice.value !== 'off' && deps.player.shared !== null);
	const radioPaused = $derived(modeChoice.value !== 'off' && deps.isRadioActive());
	const repeatOnePaused = $derived(modeChoice.value !== 'off' && deps.player.repeatMode === 'one');
	const repeatQueuePaused = $derived(
		modeChoice.value !== 'off' && deps.player.repeatMode === 'queue'
	);
	const hasUpcomingDjPick = $derived(upcomingItems().some((item) => Boolean(item.djMode)));

	const canRelockFreeze = $derived.by(() => {
		if (modeChoice.value !== 'freeze' || jamPaused) return false;
		const curId = localTrackId(deps.player.currentQueueItem);
		return Boolean(curId && freezeAnchorTrackId && curId !== freezeAnchorTrackId);
	});

	const statusLine = $derived(
		formatQueueDjStatusLine({
			mode: modeChoice.value,
			jamPaused,
			radioPaused,
			repeatOnePaused,
			repeatQueuePaused,
			busy,
			swappingEntryId,
			statusNote,
			freezeAnchorTitle,
			defaultHint: QUEUE_DJ_MODES.find((m) => m.id === modeChoice.value)?.hint ?? ''
		})
	);

	return {
		get mode(): QueueDjSelection {
			return modeChoice.value;
		},
		get activeLabel(): string {
			return queueDjLabel(modeChoice.value);
		},
		get drift(): DjDrift {
			return driftChoice.value;
		},
		get familiarity(): DjFamiliarity {
			return familiarityChoice.value;
		},
		get arcDirection(): ArcDirection {
			return arcDirectionChoice.value;
		},
		get busy(): boolean {
			return busy;
		},
		get swappingEntryId(): string | null {
			return swappingEntryId;
		},
		get hasUpcomingDjPick(): boolean {
			return hasUpcomingDjPick;
		},
		get deferred(): boolean {
			return deferred;
		},
		get jamPaused(): boolean {
			return jamPaused;
		},
		get radioPaused(): boolean {
			return radioPaused;
		},
		get repeatOnePaused(): boolean {
			return repeatOnePaused;
		},
		get repeatQueuePaused(): boolean {
			return repeatQueuePaused;
		},
		get scoutIncludePreviews(): boolean {
			return scoutPreviewsChoice.value;
		},
		get freezeAnchorTitle(): string | null {
			return freezeAnchorTitle;
		},
		get canRelockFreeze(): boolean {
			return canRelockFreeze;
		},
		get canUndo(): boolean {
			return deps.player.canUndoQueueEdit();
		},
		get lastUndoLabel(): string | null {
			return deps.player.lastUndoLabel?.() ?? null;
		},
		get statusLine(): string {
			return statusLine;
		},
		setMode,
		setDrift,
		setFamiliarity,
		setArcDirection,
		swapNextPick,
		relockFreeze,
		setScoutIncludePreviews,
		undo,
		reset,
		evaluate,
		ensureRunning,
		dispose
	};
}

export const queueDj = createQueueDj({
	player: playerStore,
	modeChoice: queueDjModeChoice,
	driftChoice: queueDjDriftChoice,
	familiarityChoice: queueDjFamiliarityChoice,
	arcDirectionChoice: queueDjArcDirectionChoice,
	isSoundEnabled: () => Boolean(readIntegrationStatus()?.sound_analysis),
	isRadioActive: () => radioSession.active,
	getMinRating: () => (skipByRating.on ? skipByRating.floor.minStars : undefined),
	getPlayUnrated: () => (skipByRating.on ? skipByRating.floor.playUnrated : undefined),
	notifyWithUndo: (message, onUndo) => toastStore.notifyWithUndo(message, onUndo),
	fetchPicks: (req, signal) => api.v3.POST(v3('/api/v3/sound/dj/picks'), req, { signal }),
	resolveYouTubeVideo: async (artist, title, signal) => {
		const data = await api.v3.GET(
			v3('/api/v3/discover/queue/youtube-track-search', {
				query: { artist, track: title }
			}),
			{ signal }
		);
		return data.video_id ?? null;
	}
});

registerUserSessionReset(() => queueDj.reset());
