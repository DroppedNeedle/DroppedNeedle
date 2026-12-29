import { getApiUrl } from '$lib/api/api-utils';
import type { components } from '$lib/api/v3/openapi';
import { libraryCoverPath } from '$lib/features/library/queries/LocalV3Adapters';
import { followsOnAlbum } from '$lib/features/player/playback/albumOrder';
import type {
	PlaybackState,
	QueueDjMode,
	QueueItem
} from '$lib/features/player/playback/types';
import { getCoverUrl } from '$lib/utils/errorHandling';

export type DjPick = components['schemas']['DjPick'];

/** Seconds before `transition.earliestStart(duration)` during which DJs hold off. */
export const DJ_DEFER_WINDOW_S = 5.0;

/** Maximum queue positions ahead Bridge scans for the next album boundary. */
const BRIDGE_SCAN_AHEAD = 20;

export interface BridgeBoundary {
	tail: QueueItem;
	head: QueueItem;
	key: string;
}

export type BridgeScanResult =
	| { kind: 'boundary'; boundary: BridgeBoundary }
	| { kind: 'staged' }
	| { kind: 'none' };

/** Play order as queue indices (matching `shuffleOrder` when shuffle is active). */
export function playOrder(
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
export function localTrackId(item: QueueItem | null | undefined): string | null {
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

export function scanBridgeAhead(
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

export function youtubeCacheKey(artist: string, title: string): string {
	return `${artist.trim().toLowerCase()}::${title.trim().toLowerCase()}`;
}

/** Shared seed key used by both Queue DJ evaluate() and undo() suppression. */
export function buildDjSeedKey(params: {
	mode: QueueDjMode;
	playId: number;
	anchorId: string;
	currentTrackId: string;
	includePreviews: boolean;
	playUnrated: boolean | null;
	drift: string;
	familiarity: string;
	arcDirection: string;
}): string {
	return `${params.mode}:${params.playId}:${params.anchorId}:${params.currentTrackId}:${params.includePreviews}:${params.playUnrated ?? ''}:${params.drift}:${params.familiarity}:${params.mode === 'arc' ? params.arcDirection : ''}`;
}

export function formatQueueDjInsertedNote(
	mode: QueueDjMode,
	count: number,
	freezeAnchorTitle: string | null,
	arcDirection: string
): string {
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
		case 'arc':
			return arcDirection === 'wind_down'
				? `Added ${count} wind-down pick${plural}`
				: `Added ${count} energy-rise pick${plural}`;
		case 'timepiece':
			return `Added ${count} era-matched pick${plural}`;
		case 'scout':
			return `Added ${count} scout pick${plural}`;
	}
}

export function isBridgeBoundaryStillAdjacentInQueue(
	queue: readonly QueueItem[],
	currentIndex: number,
	shuffleEnabled: boolean,
	shuffleOrder: readonly number[],
	boundary: BridgeBoundary
): boolean {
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

export function formatQueueDjStatusLine(params: {
	mode: string;
	jamPaused: boolean;
	radioPaused: boolean;
	repeatOnePaused: boolean;
	repeatQueuePaused: boolean;
	busy: boolean;
	swappingEntryId: string | null;
	statusNote: string | null;
	freezeAnchorTitle: string | null;
	defaultHint: string;
}): string {
	if (params.mode === 'off') return params.defaultHint;
	if (params.jamPaused) return 'Paused during Jam';
	if (params.radioPaused) return 'Paused while Radio is playing';
	if (params.repeatOnePaused) return 'Paused while Repeat One is on';
	if (params.repeatQueuePaused) return 'Paused while Repeat Queue is on';
	if (params.busy) {
		if (params.swappingEntryId) return 'Swapping next pick...';
		return params.mode === 'bridge' ? 'Finding bridge tracks...' : 'Picking next tracks...';
	}
	if (params.statusNote) return params.statusNote;
	if (params.mode === 'freeze' && params.freezeAnchorTitle) {
		return `Locked to ${params.freezeAnchorTitle}`;
	}
	return params.defaultHint;
}
