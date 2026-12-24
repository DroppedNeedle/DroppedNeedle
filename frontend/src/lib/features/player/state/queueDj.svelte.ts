import { SvelteSet } from 'svelte/reactivity';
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
import { createUserChoice } from '$lib/stores/userChoice.svelte';
import { getCoverUrl } from '$lib/utils/errorHandling';
import { playerStore } from './player.svelte';
import type { QueueEdit, QueueEditResult } from './playerQueueMethods';
import { radioSession } from './radioSession.svelte';
import type { RepeatMode } from './repeat.svelte';
import type { SharedQueue } from './sharedQueue.svelte';
import { skipByRating } from './skipByRating.svelte';

type DjPick = components['schemas']['DjPick'];
type DjPicksRequest = components['schemas']['DjPicksRequest'];
type DjPicksResponse = components['schemas']['DjPicksResponse'];

export const QUEUE_DJ_MODE_KEY_PREFIX = 'droppedneedle_queue_dj_mode';
export const QUEUE_DJ_SCOUT_PREVIEWS_KEY_PREFIX = 'droppedneedle_queue_dj_scout_previews';

/** Seconds before `transition.earliestStart(duration)` during which DJs hold off. */
export const DJ_DEFER_WINDOW_S = 5.0;

/** Maximum queue positions ahead Bridge scans for the next album boundary. */
const BRIDGE_SCAN_AHEAD = 20;
/** Replenish non-Bridge DJs when fewer than this many tracks remain ahead. */
const REPLENISH_THRESHOLD = 2;
/** Server hard cap on `exclude_track_ids`. */
const MAX_EXCLUDES = 200;
/** Exponential backoff steps (ms) after transient pick errors. */
const BACKOFF_MS = [5_000, 15_000, 30_000, 60_000];
/** Poll cadence (ms) ONLY while a DJ call is deferred inside the transition fence. */
const DEFER_CHECK_MS = 1_000;

export interface QueueDjOption {
	id: QueueDjSelection;
	label: string;
	hint: string;
}

export const QUEUE_DJ_MODES: readonly QueueDjOption[] = [
	{ id: 'off', label: 'Off', hint: 'Queue DJ is off' },
	{ id: 'bridge', label: 'Bridge', hint: 'Smooths jumps between albums in your queue' },
	{ id: 'freeze', label: 'Freeze', hint: 'Holds the sonic mood of the locked track' },
	{ id: 'deep_cut', label: 'Deep Cut', hint: 'Finds unplayed tracks from your library' },
	{ id: 'lineage', label: 'Lineage', hint: 'Follows band members and collaborations' },
	{ id: 'scout', label: 'Scout', hint: 'Pulls nearby tracks from outside your library' }
] as const;

const VALID_MODES = new Set<string>(QUEUE_DJ_MODES.map((m) => m.id));

export function queueDjLabel(mode: QueueDjSelection): string {
	return QUEUE_DJ_MODES.find((m) => m.id === mode)?.label ?? 'Off';
}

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
	patchQueueItemByEntryId?(entryId: string, patch: Partial<QueueItem>): boolean | undefined;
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

/**
 * Scans up to `BRIDGE_SCAN_AHEAD` upcoming pairs in play order for the first
 * real album boundary where both sides are local tracks, neither is already a
 * bridge track, and `!followsOnAlbum(tail, head)`. Never splits gapless albums.
 */
export function findBridgeBoundary(
	queue: readonly QueueItem[],
	currentIndex: number,
	shuffleEnabled: boolean,
	shuffleOrder: readonly number[],
	evaluatedKeys?: ReadonlySet<string>
): BridgeBoundary | null {
	if (queue.length < 2 || currentIndex < 0 || currentIndex >= queue.length) return null;
	const order = playOrder(queue, shuffleEnabled, shuffleOrder);
	const curPos = order.indexOf(currentIndex);
	if (curPos < 0) return null;

	const endPos = Math.min(order.length - 1, curPos + BRIDGE_SCAN_AHEAD);
	for (let pos = curPos; pos < endPos; pos++) {
		const tail = queue[order[pos]];
		const head = queue[order[pos + 1]];
		if (!tail || !head) continue;
		if (tail.djMode === 'bridge' || head.djMode === 'bridge') continue;
		if (followsOnAlbum(tail, head)) continue;
		const tailId = localTrackId(tail);
		const headId = localTrackId(head);
		if (!tailId || !headId || !tail.entryId || !head.entryId) continue;
		const key = `${tail.entryId}->${head.entryId}`;
		if (evaluatedKeys?.has(key)) continue;
		return { tail, head, key };
	}
	return null;
}

/** Converts one `POST /api/v3/sound/dj/picks` entry into a playable `QueueItem`. */
export function pickToQueueItem(
	pick: DjPick,
	mode: QueueDjMode,
	batchId: string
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
			queueOrigin: 'context',
			playedFrom: { kind: 'radio', id: `dj:${mode}` },
			djMode: mode,
			djTrace: pick.trace,
			djBatchId: batchId,
			libraryPlace:
				pick.kind === 'server_track' || track.place === 'on_server' ? 'on_server' : 'in_library',
			localAlbumId: track.album_id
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

	// `discover_youtube`: resolved lazily after insertion so picking makes zero outbound HTTP calls.
	return {
		trackSourceId: '',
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

export function createQueueDj(deps: QueueDjDeps) {
	const modeChoice = createUserChoice<QueueDjSelection>({
		keyPrefix: QUEUE_DJ_MODE_KEY_PREFIX,
		fallback: 'off',
		parse: (raw) => (raw && VALID_MODES.has(raw) ? (raw as QueueDjSelection) : 'off')
	});

	const scoutPreviewsChoice = createUserChoice<boolean>({
		keyPrefix: QUEUE_DJ_SCOUT_PREVIEWS_KEY_PREFIX,
		fallback: true,
		parse: (raw) => raw !== 'false'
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
	let failures = 0;
	let retryAt = 0;
	const evaluatedBridgeKeys = new SvelteSet<string>();
	const emptySeedKeys = new SvelteSet<string>();
	const recentPickIds: string[] = [];
	const hydratingEntryIds = new SvelteSet<string>();
	let suppressedSeedKey: string | null = null;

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

	async function hydrateYouTubeEntries(entryIds: readonly string[]): Promise<void> {
		for (const entryId of entryIds) {
			if (hydratingEntryIds.has(entryId)) continue;
			const item = deps.player.queue.find((q) => q.entryId === entryId);
			if (!item || item.sourceType !== 'youtube' || item.trackSourceId) continue;
			const query = item.discoverPreviewQuery ?? {
				artist: item.artistName,
				title: item.trackName
			};
			hydratingEntryIds.add(entryId);
			const ctrl = new AbortController();
			try {
				const videoId = await deps.resolveYouTubeVideo(query.artist, query.title, ctrl.signal);
				if (videoId) {
					deps.player.patchQueueItemByEntryId?.(entryId, { trackSourceId: videoId });
				} else if (scoutPreviewsChoice.value) {
					deps.player.patchQueueItemByEntryId?.(entryId, {
						sourceType: 'preview',
						isPreview: true,
						trackSourceId: item.albumId || `preview:${query.artist}:${query.title}`,
						duration: 30
					});
				} else {
					deps.player.applyQueueEdit({ removeEntryIds: [entryId], recordUndo: false });
				}
			} catch {
				if (scoutPreviewsChoice.value) {
					deps.player.patchQueueItemByEntryId?.(entryId, {
						sourceType: 'preview',
						isPreview: true,
						trackSourceId: item.albumId || `preview:${query.artist}:${query.title}`,
						duration: 30
					});
				} else {
					deps.player.applyQueueEdit({ removeEntryIds: [entryId], recordUndo: false });
				}
			} finally {
				hydratingEntryIds.delete(entryId);
			}
		}
	}

	function isBlockedByPlaybackState(): boolean {
		return deps.player.shared !== null || deps.isRadioActive() || deps.player.repeatMode === 'one';
	}

	async function evaluate(): Promise<void> {
		const activeMode = modeChoice.value;
		if (activeMode === 'off' || !deps.isSoundEnabled()) {
			deferred = false;
			clearTimers();
			return;
		}
		if (isBlockedByPlaybackState()) {
			deferred = false;
			abortInFlight();
			clearTimers();
			return;
		}
		if (deps.player.queue.length === 0 || !deps.player.currentQueueItem) {
			deferred = false;
			return;
		}
		if (busy) return;
		if (Date.now() < retryAt) return;

		if (
			isInTransitionFence(
				deps.player.playbackState,
				deps.player.duration,
				deps.player.progress,
				deps.player.earliestTransitionStart()
			)
		) {
			deferred = true;
			scheduleDeferCheck();
			return;
		}
		deferred = false;

		let request: DjPicksRequest;
		let seedKey: string;
		let insertAfterEntryId: string | undefined;
		let bridgeKey: string | null = null;
		const minRating = deps.getMinRating();

		if (activeMode === 'bridge') {
			const boundary = findBridgeBoundary(
				deps.player.queue,
				deps.player.currentIndex,
				deps.player.shuffleEnabled,
				deps.player.shuffleOrder,
				evaluatedBridgeKeys
			);
			if (!boundary) {
				if (!statusNote) statusNote = 'No album jump ahead to bridge.';
				return;
			}
			bridgeKey = boundary.key;
			seedKey = `bridge:${boundary.key}`;
			if (suppressedSeedKey === seedKey) return;
			insertAfterEntryId = boundary.tail.entryId;
			request = {
				mode: 'bridge',
				current_track_id: localTrackId(boundary.tail)!,
				next_track_id: localTrackId(boundary.head)!,
				exclude_track_ids: buildExcludes(),
				min_rating: minRating ?? null
			};
		} else {
			const upcoming = upcomingItems();
			if (upcoming.length >= REPLENISH_THRESHOLD) return;
			if (upcoming.length > 0 && lastFilledPlayId === deps.player.playId) return;

			if (activeMode === 'freeze') syncFreezeAnchor();

			const seed = resolveLocalSeed();
			if (!seed) {
				statusNote = 'Play a library track to guide the DJ.';
				return;
			}

			const anchorId = activeMode === 'freeze' ? (freezeAnchorTrackId ?? seed.id) : undefined;
			seedKey = `${activeMode}:${deps.player.playId}:${anchorId ?? seed.id}:${scoutPreviewsChoice.value}`;
			if (suppressedSeedKey === seedKey || emptySeedKeys.has(seedKey)) return;

			request = {
				mode: activeMode,
				current_track_id: seed.id,
				anchor_track_id: anchorId ?? null,
				exclude_track_ids: buildExcludes(),
				include_previews: activeMode === 'scout' ? scoutPreviewsChoice.value : null,
				min_rating: minRating ?? null,
				limit: Math.max(1, REPLENISH_THRESHOLD - upcoming.length)
			};
		}

		const gen = ++generation;
		const ctrl = new AbortController();
		inFlight = ctrl;
		busy = true;

		try {
			const response = await deps.fetchPicks(request, ctrl.signal);
			if (gen !== generation || modeChoice.value !== activeMode) return;
			if (isBlockedByPlaybackState()) {
				return;
			}

			failures = 0;
			retryAt = 0;

			// Re-check transition fence after async response so we never mutate inside crossfade.
			if (
				isInTransitionFence(
					deps.player.playbackState,
					deps.player.duration,
					deps.player.progress,
					deps.player.earliestTransitionStart()
				)
			) {
				deferred = true;
				scheduleDeferCheck();
				return;
			}

			const batchId = `dj-${++batchCounter}`;
			const items = (response.picks ?? [])
				.map((pick) => pickToQueueItem(pick, activeMode, batchId))
				.filter((item): item is QueueItem => item !== null);

			if (bridgeKey) evaluatedBridgeKeys.add(bridgeKey);

			if (items.length === 0) {
				emptySeedKeys.add(seedKey);
				statusNote = response.status_note ?? 'No matching tracks found right now.';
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
				statusNote = response.status_note ?? label;

				// Lazily hydrate any Scout `discover_youtube` picks after insertion.
				const ytEntryIds = result.insertedEntryIds.filter((_, idx) => {
					const item = items[idx];
					return item?.sourceType === 'youtube' && !item.trackSourceId;
				});
				if (ytEntryIds.length > 0) {
					void hydrateYouTubeEntries(ytEntryIds);
				}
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
				const queueLen = deps.player.queue.length;
				const currentIndex = deps.player.currentIndex;
				const playbackState = deps.player.playbackState;
				const previews = scoutPreviewsChoice.value;
				void [
					activeMode,
					enabled,
					shared,
					radio,
					repeat,
					playId,
					queueLen,
					currentIndex,
					playbackState,
					previews
				];

				if (activeMode === 'off' || !enabled || shared !== null || radio || repeat === 'one') {
					return;
				}
				void evaluate();
			});
		});
	}

	function setMode(next: QueueDjSelection): void {
		if (!VALID_MODES.has(next)) return;
		if (next === modeChoice.value) return;
		generation += 1;
		abortInFlight();
		clearTimers();
		deferred = false;
		failures = 0;
		retryAt = 0;
		suppressedSeedKey = null;
		evaluatedBridgeKeys.clear();
		emptySeedKeys.clear();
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
		freezeAnchorTrackId = id;
		freezeAnchorTitle = current.trackName;
		emptySeedKeys.clear();
		suppressedSeedKey = null;
		lastFilledPlayId = null;
		statusNote = `Locked to ${current.trackName}`;
	}

	function setScoutIncludePreviews(include: boolean): void {
		if (scoutPreviewsChoice.value === include) return;
		scoutPreviewsChoice.set(include);
		emptySeedKeys.clear();
		suppressedSeedKey = null;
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
		const current = deps.player.currentQueueItem;
		const seed = localTrackId(current) ?? lastLocalSeedId ?? '';
		if (activeMode !== 'off') {
			const anchorId = activeMode === 'freeze' ? (freezeAnchorTrackId ?? seed) : seed;
			suppressedSeedKey = `${activeMode}:${deps.player.playId}:${anchorId}:${scoutPreviewsChoice.value}`;
		}
		const undone = Boolean(deps.player.undoLastQueueEdit());
		if (undone) {
			statusNote = 'Undid last DJ picks.';
		}
		return undone;
	}

	function dispose(): void {
		generation += 1;
		abortInFlight();
		clearTimers();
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
		if (activeMode === 'off') return 'Pick a personality to shape what plays next.';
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
		evaluate,
		ensureRunning,
		dispose
	};
}

export const queueDj = createQueueDj({
	player: playerStore,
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
