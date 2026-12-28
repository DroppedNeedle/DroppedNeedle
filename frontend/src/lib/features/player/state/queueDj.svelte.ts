import { untrack } from 'svelte';
import { SvelteMap, SvelteSet } from 'svelte/reactivity';
import { api } from '$lib/api/client';
import { getApiUrl } from '$lib/api/api-utils';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { readIntegrationStatus } from '$lib/features/home/queries/home.svelte';
import { libraryCoverPath } from '$lib/features/library/queries/LocalV3Adapters';
import { followsOnAlbum } from '$lib/features/player/playback/albumOrder';
import type {
	PlaybackState,
	QueueDjMode,
	QueueDjSelection,
	QueueItem
} from '$lib/features/player/playback/types';
import { createUserChoice, type UserChoice } from '$lib/stores/userChoice.svelte';
import { getCoverUrl } from '$lib/utils/errorHandling';
import { registerUserSessionReset } from '$lib/utils/userSessionCleanup';
import { playerStore } from './player.svelte';
import type { QueueEdit, QueueEditResult } from './playerQueueMethods';
import {
	createQueueDjModeChoice,
	isQueueDjMode,
	parseQueueDjMode,
	QUEUE_DJ_MODE_KEY_PREFIX,
	QUEUE_DJ_MODES,
	queueDjLabel,
	queueDjModeChoice,
	type QueueDjOption
} from './queueDjMode.svelte';
import { radioSession } from './radioSession.svelte';
import type { RepeatMode } from './repeat.svelte';
import type { SharedQueue } from './sharedQueue.svelte';
import { skipByRating } from './skipByRating.svelte';

export {
	isQueueDjMode,
	parseQueueDjMode,
	QUEUE_DJ_MODE_KEY_PREFIX,
	QUEUE_DJ_MODES,
	queueDjLabel,
	type QueueDjOption
};

type DjPick = components['schemas']['DjPick'];
type DjPicksRequest = components['schemas']['DjPicksRequest'];
type DjPicksResponse = components['schemas']['DjPicksResponse'];

export const QUEUE_DJ_SCOUT_PREVIEWS_KEY_PREFIX = 'droppedneedle_queue_dj_scout_previews';

/** Seconds before `transition.earliestStart(duration)` during which DJs hold off. */
export const DJ_DEFER_WINDOW_S = 5.0;

/** Maximum queue positions ahead Bridge scans for the next album boundary. */
const BRIDGE_SCAN_AHEAD = 20;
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

export interface BridgeBoundary {
	tail: QueueItem;
	head: QueueItem;
	key: string;
}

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
	fetchPicks: (req: DjPicksRequest, signal: AbortSignal) => Promise<DjPicksResponse>;
	resolveYouTubeVideo: (
		artist: string,
		title: string,
		signal: AbortSignal
	) => Promise<string | null>;
	/** Optional shared mode choice store (defaults to an isolated per-instance choice). */
	modeChoice?: UserChoice<QueueDjSelection>;
	/** Run a reactive `$effect.root` watcher automatically (disable in Node unit tests). */
	autoEffect?: boolean;
}

/** Play order as queue indices (matching `shuffleOrder` when shuffle is active). */
function playOrder(
	queue: readonly QueueItem[],
	shuffleEnabled: boolean,
	shuffleOrder: readonly number[]
): number[] {
	if (shuffleEnabled && shuffleOrder.length === queue.length) {
		return [...shuffleOrder];
	}
	return queue.map((_, i) => i);
}

/** Local library track id for `item`, or null when it is not a local track. */
function localTrackId(item: QueueItem | null | undefined): string | null {
	if (!item) return null;
	if (item.sourceIds?.local) return item.sourceIds.local;
	if (item.sourceType === 'local' && item.trackSourceId) return item.trackSourceId;
	return null;
}

/**
 * True when playback is actively running within `DJ_DEFER_WINDOW_S` (5.0s) of
 * the earliest point a crossfade or Smart Fade could start.
 */
export function isInTransitionFence(
	playbackState: PlaybackState,
	duration: number,
	progress: number,
	earliestStart: number
): boolean {
	if (playbackState !== 'playing' && playbackState !== 'buffering') return false;
	if (!Number.isFinite(duration) || duration <= 0) return false;
	const start = Number.isFinite(earliestStart) && earliestStart > 0 ? earliestStart : duration;
	return start - progress <= DJ_DEFER_WINDOW_S;
}

type BridgeScanResult =
	{ kind: 'boundary'; boundary: BridgeBoundary } | { kind: 'staged' } | { kind: 'none' };

function scanBridgeAhead(
	queue: readonly QueueItem[],
	currentIndex: number,
	shuffleEnabled: boolean,
	shuffleOrder: readonly number[],
	evaluatedKeys?: ReadonlySet<string>
): BridgeScanResult {
	if (queue.length < 2 || currentIndex < 0 || currentIndex >= queue.length) {
		return { kind: 'none' };
	}
	const order = playOrder(queue, shuffleEnabled, shuffleOrder);
	const curPos = order.indexOf(currentIndex);
	if (curPos < 0) return { kind: 'none' };

	const endPos = Math.min(order.length - 1, curPos + BRIDGE_SCAN_AHEAD);
	for (let pos = curPos; pos < endPos; pos++) {
		const tail = queue[order[pos]];
		const head = queue[order[pos + 1]];
		if (!tail || !head) continue;
		if (head.djMode === 'bridge') return { kind: 'staged' };
		if (tail.djMode === 'bridge') continue;
		if (followsOnAlbum(tail, head)) continue;
		const tailId = localTrackId(tail);
		const headId = localTrackId(head);
		if (!tailId || !headId || !tail.entryId || !head.entryId) continue;
		const key = `${tail.entryId}->${head.entryId}`;
		if (evaluatedKeys?.has(key)) continue;
		return { kind: 'boundary', boundary: { tail, head, key } };
	}
	return { kind: 'none' };
}

/**
 * Scans up to `BRIDGE_SCAN_AHEAD` upcoming pairs in play order for the first
 * real album boundary where both sides are local tracks, neither is already a
 * bridge track, and `!followsOnAlbum(tail, head)`. Never splits gapless albums,
 * and stops immediately if an upcoming bridge track is encountered ahead so
 * Bridge calmly stages one boundary at a time.
 */
export function findBridgeBoundary(
	queue: readonly QueueItem[],
	currentIndex: number,
	shuffleEnabled: boolean,
	shuffleOrder: readonly number[],
	evaluatedKeys?: ReadonlySet<string>
): BridgeBoundary | null {
	const scan = scanBridgeAhead(queue, currentIndex, shuffleEnabled, shuffleOrder, evaluatedKeys);
	return scan.kind === 'boundary' ? scan.boundary : null;
}

/** Converts one `POST /api/v3/sound/dj/picks` entry into a playable `QueueItem`. */
export function pickToQueueItem(
	pick: DjPick,
	mode: QueueDjMode,
	batchId: string,
	resolvedVideoId?: string | null
): QueueItem | null {
	if (pick.kind === 'local' || pick.kind === 'server_track') {
		const track = pick.track;
		if (!track) return null;
		const coverPath = track.art_missing ? null : libraryCoverPath(track.album_id, false);
		return {
			trackSourceId: track.track_id,
			trackName: track.title,
			artistName: track.artist_name,
			trackNumber: track.track_number ?? 0,
			discNumber: track.disc_number ?? undefined,
			albumId: track.album_id,
			albumName: track.album_title ?? '',
			coverUrl: coverPath ? getApiUrl(coverPath) : null,
			sourceType: 'local',
			artistId: track.artist_id ?? undefined,
			duration: track.duration_seconds ?? undefined,
			format: track.format || undefined,
			bitDepth: track.bit_depth ?? undefined,
			bitRate: track.bit_rate ?? undefined,
			sampleRate: track.sample_rate ?? undefined,
			audioChannels: track.channels ?? undefined,
			queueOrigin: 'context',
			playedFrom: { kind: 'radio', id: `dj:${mode}` },
			djMode: mode,
			djTrace: pick.trace,
			djBatchId: batchId,
			libraryPlace:
				pick.kind === 'server_track' || track.place === 'on_server' ? 'on_server' : 'in_library',
			localAlbumId: track.album_id,
			artMissing: track.art_missing
		};
	}

	const discover = pick.discover;
	if (!discover) return null;
	const albumId = discover.release_group_mbid ?? '';
	const coverUrl = discover.cover_url
		? getApiUrl(discover.cover_url)
		: albumId
			? getCoverUrl(null, albumId)
			: null;

	if (pick.kind === 'discover_preview') {
		return {
			trackSourceId: albumId || `preview:${discover.artist_name}:${discover.title}`,
			trackName: discover.title,
			artistName: discover.artist_name,
			trackNumber: 0,
			albumId,
			albumName: discover.album_title ?? '',
			coverUrl,
			sourceType: 'preview',
			isPreview: true,
			artistId: discover.artist_mbid ?? undefined,
			duration: discover.duration_seconds ?? 30,
			queueOrigin: 'context',
			playedFrom: { kind: 'radio', id: `dj:${mode}` },
			djMode: mode,
			djTrace: pick.trace,
			djBatchId: batchId,
			discoverPreviewQuery: { artist: discover.artist_name, title: discover.title },
			libraryPlace: 'not_held'
		};
	}

	// `discover_youtube`: never insert without a resolved non-empty YouTube video id.
	const videoId = resolvedVideoId?.trim();
	if (!videoId) return null;
	return {
		trackSourceId: videoId,
		trackName: discover.title,
		artistName: discover.artist_name,
		trackNumber: 0,
		albumId,
		albumName: discover.album_title ?? '',
		coverUrl,
		sourceType: 'youtube',
		artistId: discover.artist_mbid ?? undefined,
		duration: discover.duration_seconds ?? undefined,
		queueOrigin: 'context',
		playedFrom: { kind: 'radio', id: `dj:${mode}` },
		djMode: mode,
		djTrace: pick.trace,
		djBatchId: batchId,
		discoverPreviewQuery: { artist: discover.artist_name, title: discover.title },
		libraryPlace: 'not_held'
	};
}

function youtubeCacheKey(artist: string, title: string): string {
	return `${artist.trim().toLowerCase()}::${title.trim().toLowerCase()}`;
}

export function createQueueDj(deps: QueueDjDeps) {
	const modeChoice = deps.modeChoice ?? createQueueDjModeChoice();

	const scoutPreviewsChoice = createUserChoice<boolean>({
		keyPrefix: QUEUE_DJ_SCOUT_PREVIEWS_KEY_PREFIX,
		fallback: true,
		parse: (raw) => raw !== 'false' && raw !== '"false"',
		serialize: (v) => (v ? 'true' : 'false')
	});

	let busy = $state(false);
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
		const plural = count === 1 ? '' : 's';
		switch (mode) {
			case 'bridge':
				return `Inserted ${count} bridge track${plural}`;
			case 'freeze':
				return freezeAnchorTitle
					? `Locked to ${freezeAnchorTitle}`
					: `Added ${count} locked track${plural}`;
			case 'deep_cut':
				return `Added ${count} deep cut${plural}`;
			case 'lineage':
				return `Added ${count} lineage pick${plural}`;
			case 'scout':
				return `Added ${count} scout pick${plural}`;
		}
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
		return deps.player.shared !== null || deps.isRadioActive() || deps.player.repeatMode === 'one';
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
		if (currentIndex < 0 || currentIndex >= queue.length) return false;
		const order = playOrder(queue, shuffleEnabled, shuffleOrder);
		const curPos = order.indexOf(currentIndex);
		if (curPos < 0) return false;
		const tailIdx = queue.findIndex((item) => item.entryId === boundary.tail.entryId);
		const headIdx = queue.findIndex((item) => item.entryId === boundary.head.entryId);
		if (tailIdx < 0 || headIdx < 0) return false;
		const tailPos = order.indexOf(tailIdx);
		const headPos = order.indexOf(headIdx);
		return tailPos >= curPos && headPos === tailPos + 1;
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
			seedKey = `bridge:${bridgeBoundary.key}`;
			if (suppressedSeedKey === seedKey) return;
			insertAfterEntryId = bridgeBoundary.tail.entryId;
			request = {
				mode: 'bridge',
				current_track_id: localTrackId(bridgeBoundary.tail)!,
				next_track_id: localTrackId(bridgeBoundary.head)!,
				exclude_track_ids: buildExcludes(),
				min_rating: minRating ?? null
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
			seedKey = `${activeMode}:${currentPlayId}:${anchorId ?? seed.id}:${currentTrackId}:${scoutPreviewsChoice.value}`;
			if (suppressedSeedKey === seedKey || emptySeedKeys.has(seedKey)) return;

			request = {
				mode: activeMode,
				current_track_id: currentTrackId,
				anchor_track_id: anchorId ?? null,
				exclude_track_ids: buildExcludes(),
				include_previews: activeMode === 'scout' ? scoutPreviewsChoice.value : null,
				min_rating: minRating ?? null,
				limit: Math.max(1, REPLENISH_THRESHOLD - upcoming.length)
			};
		}

		const reqPlayId = currentPlayId;
		const reqPreviews = scoutPreviewsChoice.value;
		const reqAnchor = freezeAnchorTrackId;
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
					anchor
				];

				if (activeMode === 'off' || !enabled || shared !== null || radio || repeat === 'one') {
					cancelPending();
					return;
				}
				untrack(() => {
					void evaluate();
				});
			});
		});
	}

	function setMode(next: QueueDjSelection): void {
		if (!isQueueDjMode(next)) return;
		if (next === modeChoice.value) return;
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
			suppressedSeedKey = `${activeMode}:${deps.player.playId}:${anchorId}:${currentTrackId}:${scoutPreviewsChoice.value}`;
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

	const canRelockFreeze = $derived.by(() => {
		if (modeChoice.value !== 'freeze' || jamPaused) return false;
		const curId = localTrackId(deps.player.currentQueueItem);
		return Boolean(curId && freezeAnchorTrackId && curId !== freezeAnchorTrackId);
	});

	const statusLine = $derived.by(() => {
		const activeMode = modeChoice.value;
		if (activeMode === 'off') return QUEUE_DJ_MODES[0].hint;
		if (jamPaused) return 'Paused during Jam';
		if (radioPaused) return 'Paused while Radio is playing';
		if (repeatOnePaused) return 'Paused while Repeat One is on';
		if (busy) {
			return activeMode === 'bridge' ? 'Finding bridge tracks...' : 'Picking next tracks...';
		}
		if (statusNote) return statusNote;
		if (activeMode === 'freeze' && freezeAnchorTitle) {
			return `Locked to ${freezeAnchorTitle}`;
		}
		return QUEUE_DJ_MODES.find((m) => m.id === activeMode)?.hint ?? '';
	});

	return {
		get mode(): QueueDjSelection {
			return modeChoice.value;
		},
		get activeLabel(): string {
			return queueDjLabel(modeChoice.value);
		},
		get busy(): boolean {
			return busy;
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
	isSoundEnabled: () => Boolean(readIntegrationStatus()?.sound_analysis),
	isRadioActive: () => radioSession.active,
	getMinRating: () => (skipByRating.on ? skipByRating.floor.minStars : undefined),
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
