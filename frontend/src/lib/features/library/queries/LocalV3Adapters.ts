import { getApiUrl } from '$lib/api/api-utils';
import { preferredAlbumCoverPath } from '$lib/api/covers';
import type { QueueItem, SourceType } from '$lib/features/player/playback/types';
import type { components } from '$lib/api/v3/openapi';
import type { CrateTrack, TrackView } from '$lib/features/library/queries/types';
import type { AlbumCardV3, SuggestionTrackV3 } from './LocalV3Queries.svelte';

type SearchItemV3 = components['schemas']['SearchResultItem'];

// What playing or queueing a library album needs. Every library album has a
// local id; only a linked one has a release group.
export type SpinAlbum = Pick<
	AlbumCardV3,
	'id' | 'title' | 'artist_name' | 'release_group_mbid' | 'year' | 'art_missing'
>;

// Adapters from v3 local-library views to the listening room's track and
// album shapes. The crate, search card, and turntable trade these shapes
// through callbacks and drag payloads, so the page adapts at the query
// edge instead of retyping every component.

// Skip requests for covers the server already knows are missing.
export function libraryCoverPath(albumId: string, artMissing: boolean): string | null {
	return artMissing ? null : preferredAlbumCoverPath(albumId, 250);
}

export function crateCoverUrl(track: Pick<CrateTrack, 'cover_url'>): string | null {
	return track.cover_url ? getApiUrl(track.cover_url) : null;
}

export function albumCoverUrl(album: SpinAlbum): string | null {
	const path = libraryCoverPath(album.id, album.art_missing);
	return path ? getApiUrl(path) : null;
}

// A library album hit from search, or null for a hit without its library id.
export function searchAlbumToSpin(item: SearchItemV3): SpinAlbum | null {
	if (!item.id) return null;
	return {
		id: item.id,
		title: item.title,
		artist_name: item.artist ?? '',
		release_group_mbid: item.musicbrainz_id,
		year: item.year,
		art_missing: item.art_missing
	};
}

// A library song hit from search, or null for a hit without its library
// details.
export function searchTrackToCrateTrack(item: SearchItemV3): CrateTrack | null {
	const detail = item.track;
	if (!detail || !item.id) return null;
	const albumMbid = detail.release_group_mbid ?? null;
	return {
		track_file_id: item.id,
		title: item.title,
		album_name: detail.album_title,
		artist_name: item.artist ?? '',
		artist_id: detail.artist_id ?? null,
		album_id: detail.album_id,
		album_mbid: albumMbid,
		cover_url: libraryCoverPath(
			detail.album_id,
			item.art_missing || (!albumMbid && !detail.cover_available)
		),
		format: detail.format,
		bit_depth: detail.bit_depth ?? null,
		bit_rate: detail.bit_rate ?? null,
		sample_rate: detail.sample_rate ?? null,
		channels: detail.channels ?? null,
		year: item.year,
		track_number: detail.track_number,
		disc_number: detail.disc_number,
		duration_seconds: detail.duration_seconds,
		reason: 'surprise'
	};
}

export function suggestionToCrateTrack(suggestion: SuggestionTrackV3): CrateTrack {
	const albumMbid = suggestion.release_group_mbid ?? null;
	return {
		track_file_id: suggestion.track_id,
		title: suggestion.title,
		album_name: suggestion.album_title,
		artist_name: suggestion.artist_name,
		artist_id: suggestion.artist_id ?? null,
		album_id: suggestion.album_id,
		album_mbid: albumMbid,
		cover_url: libraryCoverPath(suggestion.album_id, suggestion.art_missing),
		format: suggestion.format,
		bit_depth: suggestion.bit_depth ?? null,
		bit_rate: suggestion.bit_rate ?? null,
		sample_rate: suggestion.sample_rate ?? null,
		channels: suggestion.channels ?? null,
		year: suggestion.year,
		track_number: suggestion.track_number ?? null,
		disc_number: suggestion.disc_number ?? null,
		duration_seconds: suggestion.duration_seconds,
		reason: suggestion.reason
	};
}

// Queue item for one matched album track. The v3 track id is the stream
// key, matching the discovery queue builder for local tracks.
export function matchTrackToQueueItem(track: TrackView, coverUrl: string | null): QueueItem {
	return {
		trackSourceId: track.id,
		trackName: track.title,
		artistName: track.artist_name,
		trackNumber: track.track_number,
		discNumber: track.disc_number,
		albumId: track.release_group_mbid ?? track.album_id,
		albumName: track.album_title,
		coverUrl,
		coverRemoteUrl: null,
		sourceType: 'local',
		artistId: track.artist_id ?? undefined,
		format: track.format.toLowerCase(),
		bitDepth: track.bit_depth ?? null,
		bitRate: track.bit_rate ?? null,
		sampleRate: track.sample_rate ?? null,
		audioChannels: track.channels ?? null,
		availableSources: ['local'] as SourceType[],
		duration: track.duration_seconds ?? undefined,
		localAlbumId: track.album_id,
		artMissing: track.art_missing
	};
}
