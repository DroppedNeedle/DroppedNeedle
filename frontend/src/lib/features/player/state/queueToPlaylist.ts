/**
 * Pure queue-to-playlist mapping for capturing a playing queue session into a
 * personal v3 playlist. Respects active shuffle order, maps local, MusicBrainz,
 * remote-server, and YouTube items to valid `TrackInput` payloads, and skips
 * ephemeral 30-second previews while returning their count so the UI never
 * silently drops tracks.
 */
import type { components } from '$lib/api/v3/openapi';
import type { QueueItem, SourceType } from '$lib/features/player/playback/types';
import { isValidMbid } from '$lib/utils/formatting';

export type TrackInputV3 = components['schemas']['TrackInput'];
export type QueueSaveScope = 'upcoming' | 'all';

export interface MappedQueueTracks {
	tracks: TrackInputV3[];
	skippedPreviews: number;
}

/** Max tracks sent in one `POST /api/v3/playlists/{id}/tracks` request. */
export const PLAYLIST_TRACK_CHUNK_SIZE = 200;

/** Max playlist name length accepted by `POST /api/v3/playlists`. */
export const MAX_PLAYLIST_NAME_LEN = 200;

const MONTHS = [
	'Jan',
	'Feb',
	'Mar',
	'Apr',
	'May',
	'Jun',
	'Jul',
	'Aug',
	'Sep',
	'Oct',
	'Nov',
	'Dec'
] as const;

const SAVABLE_SOURCES = ['local', 'jellyfin', 'navidrome', 'plex', 'youtube'] as const;
type SavableSource = (typeof SAVABLE_SOURCES)[number];

function isSavableSource(source: string): source is SavableSource {
	return (SAVABLE_SOURCES as readonly string[]).includes(source);
}

/**
 * Smart default title for a saved queue playlist. Prefers the active
 * station/Jam/Queue DJ label when present, otherwise `Queue - <Mon D>`.
 */
export function defaultSessionTitle(now: Date, stationLabel?: string | null): string {
	const trimmed = stationLabel?.trim();
	if (trimmed) {
		return trimmed.slice(0, MAX_PLAYLIST_NAME_LEN).trim();
	}
	const month = MONTHS[now.getMonth()] ?? 'Jan';
	return `Queue - ${month} ${now.getDate()}`;
}

function firstValidRecordingMbid(item: QueueItem): string | null {
	const direct = item.recordingIds?.[item.sourceType];
	if (direct && isValidMbid(direct)) return direct;
	if (item.recordingIds) {
		for (const source of [...SAVABLE_SOURCES, 'preview'] as const) {
			const candidate = item.recordingIds[source];
			if (candidate && isValidMbid(candidate)) return candidate;
		}
	}
	return null;
}

function fallbackSavableSource(item: QueueItem): { source: SavableSource; id: string } | null {
	if (!item.sourceIds) return null;
	for (const source of SAVABLE_SOURCES) {
		const id = item.sourceIds[source]?.trim();
		if (id) return { source, id };
	}
	return null;
}

function cleanAvailableSources(sources: readonly SourceType[] | undefined): string[] | null {
	if (!sources || sources.length === 0) return null;
	const seen = new Set<string>();
	const out: string[] = [];
	for (const source of sources) {
		if (!isSavableSource(source) || seen.has(source)) continue;
		seen.add(source);
		out.push(source);
	}
	return out.length > 0 ? out : null;
}

/**
 * Resolves the queue's active play order as queue indices. Uses `shuffleOrder`
 * when active and non-empty, otherwise linear order `0..items.length - 1`.
 */
function resolvePlayOrder(itemCount: number, shuffleOrder?: readonly number[] | null): number[] {
	if (itemCount <= 0) return [];
	if (shuffleOrder && shuffleOrder.length > 0) {
		const seen = new Set<number>();
		const order: number[] = [];
		for (const index of shuffleOrder) {
			if (Number.isInteger(index) && index >= 0 && index < itemCount && !seen.has(index)) {
				seen.add(index);
				order.push(index);
			}
		}
		if (order.length > 0) {
			for (let index = 0; index < itemCount; index += 1) {
				if (!seen.has(index)) {
					order.push(index);
				}
			}
			return order;
		}
	}
	return Array.from({ length: itemCount }, (_, i) => i);
}

/**
 * Slices queue items in play order for the chosen scope:
 * - `upcoming`: current track plus all remaining tracks in play order
 * - `all`: entire queue session in play order
 */
function sliceQueueInPlayOrder(
	items: readonly QueueItem[],
	currentIndex: number,
	scope: QueueSaveScope,
	shuffleOrder?: readonly number[] | null
): QueueItem[] {
	if (items.length === 0) return [];
	const order = resolvePlayOrder(items.length, shuffleOrder);
	if (scope === 'all') {
		return order.map((index) => items[index]);
	}
	const pos = order.indexOf(currentIndex);
	const start = pos >= 0 ? pos : currentIndex <= 0 ? 0 : Math.min(currentIndex, order.length);
	return order.slice(start).map((index) => items[index]);
}

function mapQueueItemToTrackInput(item: QueueItem): TrackInputV3 | null {
	const recordingMbid = firstValidRecordingMbid(item);
	const availableSources = cleanAvailableSources(item.availableSources);
	const previewOnly = item.sourceType === 'preview' || Boolean(item.isPreview);

	let sourceType: SavableSource | '';
	let trackSourceId: string | null;

	if (previewOnly) {
		const fallback = fallbackSavableSource(item);
		if (fallback) {
			sourceType = fallback.source;
			trackSourceId = fallback.id;
		} else if (recordingMbid) {
			sourceType = '';
			trackSourceId = null;
		} else {
			return null;
		}
	} else if (isSavableSource(item.sourceType)) {
		const rawId = (item.sourceIds?.[item.sourceType] ?? item.trackSourceId ?? '').trim();
		if (item.sourceType === 'youtube' && !rawId) {
			// Unhydrated YouTube placeholder: save as unsourced MusicBrainz/catalog entry.
			sourceType = '';
			trackSourceId = null;
		} else {
			sourceType = item.sourceType;
			trackSourceId = rawId || null;
		}
	} else if (recordingMbid) {
		sourceType = '';
		trackSourceId = null;
	} else {
		return null;
	}

	return {
		track_name: item.trackName.trim() || 'Unknown Track',
		artist_name: item.artistName.trim() || 'Unknown Artist',
		album_name: item.albumName.trim() || 'Unknown Album',
		album_id: item.albumId?.trim() || item.localAlbumId?.trim() || null,
		artist_id: item.artistId?.trim() || null,
		track_source_id: trackSourceId,
		cover_url: item.coverUrl ?? null,
		source_type: sourceType,
		available_sources: availableSources,
		format: sourceType ? (item.sourceFormats?.[sourceType] ?? item.format ?? null) : null,
		track_number:
			Number.isInteger(item.trackNumber) && item.trackNumber > 0 ? item.trackNumber : null,
		disc_number:
			item.discNumber != null && Number.isInteger(item.discNumber) && item.discNumber > 0
				? item.discNumber
				: null,
		duration:
			item.duration != null && Number.isFinite(item.duration) && item.duration > 0
				? item.duration
				: null,
		plex_rating_key: sourceType === 'plex' ? (item.plexRatingKey ?? null) : null,
		recording_mbid: recordingMbid
	};
}

/**
 * Maps the selected scope of the queue into valid v3 `TrackInput` payloads in
 * active play order, counting ephemeral previews that cannot be saved.
 */
export function mapQueueToPlaylistTracks(
	items: readonly QueueItem[],
	currentIndex: number,
	scope: QueueSaveScope,
	shuffleOrder?: readonly number[] | null
): MappedQueueTracks {
	const selected = sliceQueueInPlayOrder(items, currentIndex, scope, shuffleOrder);
	const tracks: TrackInputV3[] = [];
	let skippedPreviews = 0;

	for (const item of selected) {
		const mapped = mapQueueItemToTrackInput(item);
		if (mapped) {
			tracks.push(mapped);
		} else {
			skippedPreviews += 1;
		}
	}

	return { tracks, skippedPreviews };
}
