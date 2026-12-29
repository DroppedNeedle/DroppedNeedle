import type {
	AudioQuality,
	LocalTrackInfo,
	PlayedFrom,
	TrackView,
	QueueItem,
	SourceType,
	YouTubeTrackLink
} from '$lib/features/player/playback/types';
import type { RemoteTrack } from '$lib/features/remote-library/queries/types';
import type { PlaylistTrack } from '$lib/api/playlists';
import { getCoverUrl } from '$lib/utils/errorHandling';
import { getApiUrl } from '$lib/api/api-utils';
import { libraryCoverPath } from '$lib/features/library/queries/LocalV3Adapters';

/** The key a remote track streams by: Plex streams a media part, the others the item. */
export function remoteStreamKey(track: RemoteTrack): string | null {
	return track.source === 'plex' ? (track.part_key ?? null) : track.id;
}

export interface TrackMeta {
	albumId: string;
	albumName: string;
	artistName: string;
	coverUrl: string | null;
	artistId?: string;
}

/** Marks every item of a queue with what it was started from. */
export function withPlayedFrom(items: QueueItem[], playedFrom: PlayedFrom): QueueItem[] {
	return items.map((item) => ({ ...item, playedFrom }));
}

/** An album's queue says it was started from that album. */
function fromAlbum(meta: TrackMeta): PlayedFrom {
	return meta.albumId ? { kind: 'album', id: meta.albumId } : { kind: 'album' };
}

/** Picks the explicit artist id, else the album artist's MBID, else its local id. */
function resolveArtistId(meta: TrackMeta, track?: LocalTrackInfo | null): string | undefined {
	return meta.artistId || track?.album_artist_mbid || track?.album_artist_id || undefined;
}

export interface TrackSourceData {
	trackPosition: number;
	discNumber?: number;
	trackTitle: string;
	trackLength?: number;
	jellyfinTrack?: RemoteTrack | null;
	navidromeTrack?: RemoteTrack | null;
	localTrack?: LocalTrackInfo | null;
	plexTrack?: RemoteTrack | null;
}

export function normalizeDiscNumber(discNumber: number | null | undefined): number {
	return Number.isFinite(Number(discNumber)) && Number(discNumber) > 0 ? Number(discNumber) : 1;
}

export function getDiscTrackKey(track: {
	disc_number?: number | null;
	track_number?: number | null;
	position?: number | null;
}): string {
	const discNumber = normalizeDiscNumber(track.disc_number);
	const trackNumber = Number(track.track_number ?? track.position ?? 0);
	return `${discNumber}:${trackNumber}`;
}

export function compareDiscTrack(
	a: { disc_number?: number | null; track_number?: number | null; position?: number | null },
	b: { disc_number?: number | null; track_number?: number | null; position?: number | null }
): number {
	const discDiff = normalizeDiscNumber(a.disc_number) - normalizeDiscNumber(b.disc_number);
	if (discDiff !== 0) return discDiff;
	return Number(a.track_number ?? a.position ?? 0) - Number(b.track_number ?? b.position ?? 0);
}

export function selectBestSource(
	data: TrackSourceData
): { sourceType: SourceType; trackSourceId: string; format?: string } | null {
	if (data.localTrack) {
		const format = data.localTrack.format.toLowerCase();
		return {
			sourceType: 'local',
			trackSourceId: String(data.localTrack.track_file_id),
			format
		};
	}
	const remote = data.navidromeTrack ?? data.jellyfinTrack ?? data.plexTrack;
	if (!remote) return null;
	const key = remoteStreamKey(remote);
	if (!key) return null;
	return {
		sourceType: remote.source,
		trackSourceId: key,
		format: remote.format ?? undefined
	};
}

/**
 * The recording a source gave for its file, kept under that source only so
 * switching an item to another source never carries it along.
 */
export function recordingFor(
	source: SourceType,
	recordingMbid: string | null | undefined
): Partial<Record<SourceType, string>> | undefined {
	return recordingMbid ? { [source]: recordingMbid } : undefined;
}

function getAvailableSources(data: TrackSourceData): SourceType[] {
	const sources: SourceType[] = [];
	if (data.localTrack) sources.push('local');
	if (data.navidromeTrack) sources.push('navidrome');
	if (data.jellyfinTrack) sources.push('jellyfin');
	if (data.plexTrack?.part_key) sources.push('plex');
	return sources;
}

export function buildQueueItem(meta: TrackMeta, data: TrackSourceData): QueueItem | null {
	const best = selectBestSource(data);
	if (!best) return null;

	const localCover = best.sourceType === 'local' ? data.localTrack?.cover_url : undefined;
	const normalizedCoverUrl =
		localCover === undefined
			? getCoverUrl(meta.coverUrl, meta.albumId)
			: localCover && getApiUrl(localCover);

	const sourceIds: Partial<
		Record<import('$lib/features/player/playback/types').SourceType, string>
	> = {};
	if (data.localTrack) sourceIds.local = String(data.localTrack.track_file_id);
	if (data.navidromeTrack) sourceIds.navidrome = data.navidromeTrack.id;
	if (data.jellyfinTrack) sourceIds.jellyfin = data.jellyfinTrack.id;
	if (data.plexTrack?.part_key) sourceIds.plex = data.plexTrack.part_key;

	const recordingIds: Partial<Record<SourceType, string>> = {
		...recordingFor('navidrome', data.navidromeTrack?.recording_mbid),
		...recordingFor('jellyfin', data.jellyfinTrack?.recording_mbid),
		...(data.plexTrack?.part_key ? recordingFor('plex', data.plexTrack.recording_mbid) : {})
	};

	const sourceFormats: Partial<Record<SourceType, string>> = {};
	if (data.localTrack) sourceFormats.local = data.localTrack.format.toLowerCase();
	if (data.navidromeTrack?.format) sourceFormats.navidrome = data.navidromeTrack.format;
	if (data.jellyfinTrack?.format) sourceFormats.jellyfin = data.jellyfinTrack.format;
	if (data.plexTrack?.part_key && data.plexTrack.format) sourceFormats.plex = data.plexTrack.format;

	const sourceQuality: Partial<Record<SourceType, AudioQuality>> = {};
	if (data.localTrack) {
		const quality: AudioQuality = {
			bitDepth: data.localTrack.bit_depth ?? null,
			bitRate: data.localTrack.bitrate ?? null,
			sampleRate: data.localTrack.sample_rate ?? null,
			audioChannels: data.localTrack.channels ?? null
		};
		if (
			quality.bitDepth != null ||
			quality.bitRate != null ||
			quality.sampleRate != null ||
			quality.audioChannels != null
		) {
			sourceQuality.local = quality;
		}
	}
	if (data.navidromeTrack?.bit_depth != null) {
		sourceQuality.navidrome = { bitDepth: data.navidromeTrack.bit_depth };
	}
	if (data.jellyfinTrack?.bit_depth != null) {
		sourceQuality.jellyfin = { bitDepth: data.jellyfinTrack.bit_depth };
	}
	if (data.plexTrack?.part_key && data.plexTrack.bit_depth != null) {
		sourceQuality.plex = { bitDepth: data.plexTrack.bit_depth };
	}
	const activeQuality = sourceQuality[best.sourceType];

	return {
		trackSourceId: best.trackSourceId,
		trackName: data.trackTitle,
		artistName: meta.artistName,
		trackNumber: data.trackPosition,
		discNumber: data.discNumber ?? 1,
		albumId: meta.albumId,
		albumName: meta.albumName,
		coverUrl: normalizedCoverUrl,
		sourceType: best.sourceType,
		artistId: resolveArtistId(meta, data.localTrack),
		format: best.format,
		bitDepth: activeQuality?.bitDepth ?? null,
		bitRate: activeQuality?.bitRate ?? null,
		sampleRate: activeQuality?.sampleRate ?? null,
		audioChannels: activeQuality?.audioChannels ?? null,
		availableSources: getAvailableSources(data),
		sourceIds,
		sourceFormats,
		sourceQuality: Object.keys(sourceQuality).length > 0 ? sourceQuality : undefined,
		recordingIds: Object.keys(recordingIds).length > 0 ? recordingIds : undefined,
		duration: data.trackLength,
		plexRatingKey: data.plexTrack?.id,
		playedFrom: fromAlbum(meta),
		localAlbumId: data.localTrack?.album_id ?? undefined,
		artMissing: best.sourceType === 'local' ? data.localTrack?.art_missing : undefined
	};
}

/** Queue items for one album's remote tracks; a track that cannot stream is left out. */
export function buildRemoteQueueItems(tracks: RemoteTrack[], meta: TrackMeta): QueueItem[] {
	const normalizedCoverUrl = getCoverUrl(meta.coverUrl, meta.albumId);
	return tracks.flatMap((t) => {
		const key = remoteStreamKey(t);
		if (!key) return [];
		return [
			{
				trackSourceId: key,
				trackName: t.title,
				artistName: meta.artistName,
				trackNumber: t.track_number ?? 0,
				discNumber: normalizeDiscNumber(t.disc_number),
				albumId: meta.albumId,
				albumName: meta.albumName,
				coverUrl: normalizedCoverUrl,
				sourceType: t.source,
				artistId: meta.artistId,
				format: t.format ?? undefined,
				bitDepth: t.bit_depth ?? null,
				availableSources: [t.source] as SourceType[],
				recordingIds: recordingFor(t.source, t.recording_mbid),
				duration: t.duration_secs ?? 0,
				plexRatingKey: t.source === 'plex' ? t.id : undefined,
				playedFrom: fromAlbum(meta)
			}
		];
	});
}

export function buildQueueItemsFromLocal(tracks: LocalTrackInfo[], meta: TrackMeta): QueueItem[] {
	const normalizedCoverUrl = getCoverUrl(meta.coverUrl, meta.albumId);
	return tracks.map((t) => ({
		trackSourceId: String(t.track_file_id),
		trackName: t.title,
		artistName: meta.artistName,
		trackNumber: t.track_number,
		discNumber: normalizeDiscNumber(t.disc_number),
		albumId: meta.albumId,
		albumName: meta.albumName,
		coverUrl:
			t.cover_url === undefined ? normalizedCoverUrl : t.cover_url && getApiUrl(t.cover_url),
		coverRemoteUrl:
			t.cover_url === undefined && meta.coverUrl?.startsWith('http') ? meta.coverUrl : null,
		sourceType: 'local' as const,
		artistId: resolveArtistId(meta, t),
		format: t.format.toLowerCase(),
		bitDepth: t.bit_depth ?? null,
		bitRate: t.bitrate ?? null,
		sampleRate: t.sample_rate ?? null,
		audioChannels: t.channels ?? null,
		availableSources: ['local'] as SourceType[],
		duration: t.duration_seconds ?? undefined,
		playedFrom: fromAlbum(meta),
		localAlbumId: t.album_id ?? undefined,
		artMissing: t.art_missing
	}));
}

export function buildQueueItemFromYouTube(track: YouTubeTrackLink, meta: TrackMeta): QueueItem {
	const normalizedCoverUrl = getCoverUrl(meta.coverUrl, meta.albumId);
	return {
		trackSourceId: track.video_id,
		trackName: track.track_name,
		artistName: meta.artistName,
		trackNumber: track.track_number,
		discNumber: normalizeDiscNumber(track.disc_number),
		albumId: meta.albumId,
		albumName: meta.albumName,
		coverUrl: normalizedCoverUrl,
		sourceType: 'youtube' as const,
		artistId: meta.artistId,
		availableSources: ['youtube'] as SourceType[],
		recordingIds: recordingFor('youtube', track.recording_mbid),
		playedFrom: fromAlbum(meta)
	};
}

export function buildQueueItemsFromYouTube(
	tracks: YouTubeTrackLink[],
	meta: TrackMeta
): QueueItem[] {
	return tracks.map((t) => buildQueueItemFromYouTube(t, meta));
}

function rowSources(track: PlaylistTrack): SourceType[] {
	return (track.available_sources ?? [track.source_type]) as SourceType[];
}

/**
 * The source a playlist row plays from, which its source chip shows, or null
 * when it has nothing to play. A row with a library file that lists local
 * plays the file, whatever its own source; the source it came from stays in
 * `sourceIds`.
 */
export function playlistRowSource(track: PlaylistTrack): SourceType | null {
	if (track.library_file_id && rowSources(track).includes('local')) return 'local';
	return track.track_source_id ? (track.source_type as SourceType) : null;
}

export function playlistTrackToQueueItem(track: PlaylistTrack): QueueItem | null {
	// A restricted person's own song waiting for approval doesn't play yet.
	if (track.place === 'waiting') return null;
	const availableSources = rowSources(track);
	const sourceType = playlistRowSource(track);
	if (!sourceType) return null;
	const trackSourceId =
		sourceType === 'local' && track.library_file_id
			? track.library_file_id
			: track.track_source_id!;

	const sourceIds: Partial<Record<SourceType, string>> = {};
	if (track.track_source_id) sourceIds[track.source_type as SourceType] = track.track_source_id;
	if (track.library_file_id) sourceIds.local = track.library_file_id;

	return {
		trackSourceId,
		trackName: track.track_name,
		artistName: track.artist_name,
		trackNumber: track.track_number ?? track.position,
		discNumber: track.disc_number ?? 1,
		albumId: track.album_id ?? '',
		albumName: track.album_name,
		coverUrl: track.cover_url,
		sourceType,
		artistId: track.artist_id ?? undefined,
		format: track.format ?? undefined,
		availableSources,
		sourceIds,
		recordingIds: recordingFor(track.source_type as SourceType, track.recording_mbid),
		duration: track.duration ?? undefined,
		playlistTrackId: track.id,
		plexRatingKey: track.source_type === 'plex' ? (track.plex_rating_key ?? undefined) : undefined,
		localAlbumId: track.local_album_id ?? undefined,
		artMissing: sourceType === 'local' ? !track.cover_url : undefined
	};
}

/** The library track fields a queue item is built from; `art_missing` where the view knows it. */
type LocalQueueTrack = Pick<
	TrackView,
	| 'id'
	| 'title'
	| 'artist_name'
	| 'artist_id'
	| 'track_number'
	| 'disc_number'
	| 'album_id'
	| 'album_title'
	| 'format'
	| 'bit_depth'
	| 'bit_rate'
	| 'sample_rate'
	| 'channels'
	| 'duration_seconds'
> & { art_missing?: boolean };

export function buildDiscoveryQueueFromLocal(tracks: LocalQueueTrack[]): QueueItem[] {
	return tracks.map((t) => {
		const coverPath = libraryCoverPath(t.album_id, t.art_missing ?? false);
		return {
			trackSourceId: t.id,
			trackName: t.title,
			artistName: t.artist_name,
			trackNumber: t.track_number,
			discNumber: normalizeDiscNumber(t.disc_number),
			albumId: t.album_id,
			albumName: t.album_title,
			coverUrl: coverPath ? getApiUrl(coverPath) : null,
			coverRemoteUrl: null,
			sourceType: 'local' as const,
			artistId: t.artist_id ?? undefined,
			format: (t.format ?? '').toLowerCase(),
			bitDepth: t.bit_depth ?? null,
			bitRate: t.bit_rate ?? null,
			sampleRate: t.sample_rate ?? null,
			audioChannels: t.channels ?? null,
			availableSources: ['local'] as SourceType[],
			duration: t.duration_seconds ?? undefined,
			localAlbumId: t.album_id,
			artMissing: t.art_missing ?? false
		};
	});
}

/** Queue items for loose remote tracks (a list, a mix, a genre), each with its own album. */
export function buildRemoteDiscoveryQueue(tracks: RemoteTrack[]): QueueItem[] {
	return tracks.flatMap((t) => {
		const key = remoteStreamKey(t);
		if (!key) return [];
		return [
			{
				trackSourceId: key,
				trackName: t.title,
				artistName: t.artist_name,
				trackNumber: t.track_number ?? 0,
				discNumber: normalizeDiscNumber(t.disc_number),
				albumId: t.source === 'jellyfin' ? (t.album_id ?? '') : '',
				albumName: t.album_name,
				coverUrl: t.image_url ?? null,
				sourceType: t.source,
				format: t.format ?? undefined,
				bitDepth: t.bit_depth ?? null,
				availableSources: [t.source] as SourceType[],
				recordingIds: recordingFor(t.source, t.recording_mbid),
				duration: t.duration_secs ?? 0
			}
		];
	});
}
