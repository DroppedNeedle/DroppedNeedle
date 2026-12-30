import { describe, it, expect, vi } from 'vitest';

vi.mock('$lib/utils/errorHandling', () => ({
	getCoverUrl: (url: string | null, albumId: string) => url ?? `/cover/${albumId}`
}));

import type { LocalTrackInfo, TrackView } from '$lib/features/player/playback/types';
import type { PlaylistTrack } from '$lib/api/playlists';
import type { RemoteSource, RemoteTrack } from '$lib/features/remote-library/queries/types';
import type { TrackMeta, TrackSourceData } from './queueHelpers';
import { streamUrlFor } from './streamUrl';
import {
	selectBestSource,
	buildQueueItem,
	buildQueueItemsFromLocal,
	buildRemoteQueueItems,
	buildDiscoveryQueueFromLocal,
	buildQueueItemFromYouTube,
	compareDiscTrack,
	getDiscTrackKey,
	playlistTrackToQueueItem
} from './queueHelpers';

const baseMeta: TrackMeta = {
	albumId: 'album-1',
	albumName: 'Test Album',
	artistName: 'Artist A',
	coverUrl: '/cover.jpg',
	artistId: 'artist-1'
};

const localTrack: LocalTrackInfo = {
	track_file_id: '42',
	title: 'Local Song',
	track_number: 1,
	format: 'FLAC',
	size_bytes: 30_000_000,
	duration_seconds: 240,
	bit_depth: 16,
	bitrate: 940,
	sample_rate: 44100,
	channels: 2
};

const jellyfinTrack: RemoteTrack = {
	id: 'jf-123',
	source: 'jellyfin',
	title: 'JF Song',
	track_number: 2,
	duration_secs: 180,
	album_name: 'Test Album',
	artist_name: 'Artist A'
};

describe('selectBestSource', () => {
	it('prefers local over jellyfin (Local > Jellyfin priority)', () => {
		expect.assertions(1);
		const data: TrackSourceData = {
			trackPosition: 1,
			trackTitle: 'Track',
			localTrack,
			jellyfinTrack
		};
		expect(selectBestSource(data)!.sourceType).toBe('local');
	});
});

describe('buildQueueItem', () => {
	it('builds a queue item from local track data, keeping its disc number', () => {
		{
			// Builds a queue item from local track data.
			const data: TrackSourceData = {
				trackPosition: 1,
				trackTitle: 'Local Song',
				trackLength: 240,
				localTrack
			};
			const item = buildQueueItem(baseMeta, data);
			expect(item).not.toBeNull();
			expect(item!.trackName).toBe('Local Song');
			expect(item!.sourceType).toBe('local');
			expect(item!.albumId).toBe('album-1');
			expect(item!.availableSources).toEqual(['local']);
			expect(item!.duration).toBe(240);
			expect(item!.bitDepth).toBe(16);
			expect(item!.bitRate).toBe(940);
			expect(item!.sampleRate).toBe(44100);
			expect(item!.audioChannels).toBe(2);
			expect(item!.sourceQuality).toEqual({
				local: { bitDepth: 16, bitRate: 940, sampleRate: 44100, audioChannels: 2 }
			});
		}

		{
			// Preserves disc number on queue items.
			const item = buildQueueItem(baseMeta, {
				trackPosition: 1,
				discNumber: 2,
				trackTitle: 'Disc Two Song',
				localTrack
			});
			expect(item!.discNumber).toBe(2);
		}

		{
			// Matches buildQueueItemsFromLocal on artistId fallback order and empty-string handling.
			const withBoth: LocalTrackInfo = {
				...localTrack,
				album_artist_mbid: 'mbid-artist-1',
				album_artist_id: 'local-artist-1'
			};
			const withLocalOnly: LocalTrackInfo = {
				...localTrack,
				album_artist_mbid: null,
				album_artist_id: 'local-artist-1'
			};
			const dataFor = (track: LocalTrackInfo): TrackSourceData => ({
				trackPosition: 1,
				trackTitle: 'Local Song',
				localTrack: track
			});
			expect(
				buildQueueItem({ ...baseMeta, artistId: undefined }, dataFor(withBoth))!.artistId
			).toBe('mbid-artist-1');
			expect(buildQueueItem({ ...baseMeta, artistId: '' }, dataFor(withBoth))!.artistId).toBe(
				'mbid-artist-1'
			);
			expect(
				buildQueueItem({ ...baseMeta, artistId: undefined }, dataFor(withLocalOnly))!.artistId
			).toBe('local-artist-1');
			expect(buildQueueItem(baseMeta, dataFor(withBoth))!.artistId).toBe('artist-1');
			expect(
				buildQueueItem({ ...baseMeta, artistId: '' }, dataFor(localTrack))!.artistId
			).toBeUndefined();
		}
	});
});

describe('disc-aware track helpers', () => {
	it('keys, sorts and carries tracks by disc before track number', () => {
		{
			// Builds a stable composite key from disc and track number.
			expect(getDiscTrackKey({ disc_number: 2, position: 5 })).toBe('2:5');
			expect(getDiscTrackKey({ track_number: 3 })).toBe('1:3');
		}

		{
			// Sorts tracks by disc before track number.
			const sorted = [
				{ disc_number: 2, track_number: 1 },
				{ disc_number: 1, track_number: 3 },
				{ disc_number: 1, track_number: 1 }
			].sort(compareDiscTrack);
			expect(sorted.map((track) => getDiscTrackKey(track))).toEqual(['1:1', '1:3', '2:1']);
		}

		{
			// Carries disc number through youtube queue items.
			const item = buildQueueItemFromYouTube(
				{
					album_id: 'album-1',
					album_name: 'Test Album',
					artist_name: 'Artist A',
					track_name: 'Disc Two Song',
					track_number: 1,
					disc_number: 2,
					video_id: 'video-1',
					embed_url: 'https://example.com/embed/video-1',
					created_at: '2024-01-01T00:00:00Z'
				},
				baseMeta
			);
			expect(item.discNumber).toBe(2);
		}
	});
});

describe('buildRemoteQueueItems', () => {
	it('streams a Jellyfin track by its item id', () => {
		expect.assertions(1);
		const items = buildRemoteQueueItems([jellyfinTrack], baseMeta);
		expect(streamUrlFor(items[0])).toBe('/api/v3/stream/jellyfin/jf-123');
	});
});

describe('buildQueueItemsFromLocal', () => {
	it('keeps a remote https cover and drops a local proxy path', () => {
		{
			// Nulls coverRemoteUrl for local proxy paths.
			const items = buildQueueItemsFromLocal([localTrack], {
				...baseMeta,
				coverUrl: '/api/v3/covers/release-group/album-1?size=250'
			});
			expect(items[0].coverRemoteUrl).toBeNull();
			expect(items[0].bitRate).toBe(940);
			expect(items[0].sampleRate).toBe(44100);
			expect(items[0].audioChannels).toBe(2);
		}

		{
			// Preserves coverRemoteUrl for https remote covers.
			const remoteCover = 'https://r2.theaudiodb.com/images/media/album/thumb/abc123.jpg';
			const items = buildQueueItemsFromLocal([localTrack], { ...baseMeta, coverUrl: remoteCover });
			expect(items[0].coverRemoteUrl).toBe(remoteCover);
		}

		{
			// Carries the real local album id and art_missing separately from an MBID albumId.
			const items = buildQueueItemsFromLocal(
				[{ ...localTrack, album_id: 'local-alb-42', art_missing: true }],
				{ ...baseMeta, albumId: '11111111-2222-4333-8444-555555555555' }
			);
			expect(items[0].localAlbumId).toBe('local-alb-42');
			expect(items[0].artMissing).toBe(true);
		}
	});

	it("links the album's artist when the play names none, preferring its MBID", () => {
		const withBoth: LocalTrackInfo = {
			...localTrack,
			album_artist_mbid: 'mbid-artist-1',
			album_artist_id: 'local-artist-1'
		};
		const withLocalOnly: LocalTrackInfo = {
			...localTrack,
			album_artist_mbid: null,
			album_artist_id: 'local-artist-1'
		};
		expect(
			buildQueueItemsFromLocal([withBoth], { ...baseMeta, artistId: undefined })[0].artistId
		).toBe('mbid-artist-1');
		expect(buildQueueItemsFromLocal([withBoth], { ...baseMeta, artistId: '' })[0].artistId).toBe(
			'mbid-artist-1'
		);
		expect(
			buildQueueItemsFromLocal([withLocalOnly], { ...baseMeta, artistId: undefined })[0].artistId
		).toBe('local-artist-1');
		expect(buildQueueItemsFromLocal([withBoth], baseMeta)[0].artistId).toBe('artist-1');
		expect(
			buildQueueItemsFromLocal([localTrack], { ...baseMeta, artistId: '' })[0].artistId
		).toBeUndefined();
	});
});

describe('buildDiscoveryQueueFromLocal', () => {
	const nativeTrack: TrackView = {
		id: 'file-7',
		title: 'Flat Song',
		album_id: 'local-album-9',
		album_title: 'Cross Album',
		artist_id: 'local-artist-9',
		artist_name: 'Flat Artist',
		album_artist_id: 'local-artist-9',
		album_artist_name: 'Flat Artist',
		recording_mbid: null,
		release_group_mbid: 'rg-9',
		artist_mbid: null,
		album_artist_mbid: null,
		format: 'FLAC',
		track_number: 3,
		disc_number: 2,
		year: null,
		genre: null,
		duration_seconds: 200,
		bit_rate: 1024,
		sample_rate: 48000,
		bit_depth: 16,
		channels: 2,
		file_size_bytes: 1,
		date_added: 1,
		cover_available: true,
		art_missing: false,
		favorite: false,
		place: 'yours',
		row_revision: 1
	};

	it("carries each row's own context and stream, keeping the local album id and a valid disc", () => {
		{
			// Carries per-row album/artist/cover context and a local stream url.
			const [item] = buildDiscoveryQueueFromLocal([nativeTrack]);
			expect(item.trackSourceId).toBe('file-7');
			expect(item.trackName).toBe('Flat Song');
			expect(item.artistName).toBe('Flat Artist');
			expect(item.albumName).toBe('Cross Album');
			expect(item.albumId).toBe('local-album-9');
			expect(item.localAlbumId).toBe('local-album-9');
			expect(item.artMissing).toBe(false);
			expect(item.sourceType).toBe('local');
			expect(streamUrlFor(item)).toBe('/api/v3/stream/local/file-7');
			expect(item.format).toBe('flac');
			expect(item.bitRate).toBe(1024);
			expect(item.sampleRate).toBe(48000);
			expect(item.audioChannels).toBe(2);
			expect(item.discNumber).toBe(2);
			expect(item.duration).toBe(200);
		}

		{
			// Keeps the local album ID and normalizes an invalid disc number.
			const [item] = buildDiscoveryQueueFromLocal([{ ...nativeTrack, disc_number: 0 }]);
			expect(item.albumId).toBe('local-album-9');
			expect(item.discNumber).toBe(1);
		}
	});

	it("covers a row with its album's release group, else the album's own art, else none", () => {
		const albumId = '0b6f5f7e-3f4c-4d3a-9d2e-6a1c8e5b7d10';
		const rgMbid = '8a7b6c5d-1234-4abc-9def-0123456789ab';
		const track = { ...nativeTrack, album_id: albumId };
		const coverOf = (view: TrackView) => buildDiscoveryQueueFromLocal([view])[0].coverUrl;

		// The album id selects the server's preferred cover for either kind of album.
		expect(coverOf({ ...track, release_group_mbid: rgMbid })).toBe(
			`/api/v3/covers/album/${albumId}?size=250`
		);
		// No release group: the library's own art for the album.
		expect(coverOf({ ...track, release_group_mbid: null })).toBe(
			`/api/v3/covers/album/${albumId}?size=250`
		);
		// The server knows the album has no art.
		expect(coverOf({ ...track, release_group_mbid: null, art_missing: true })).toBeNull();
		expect(coverOf({ ...track, release_group_mbid: rgMbid, art_missing: true })).toBeNull();
	});
});

describe('playlistTrackToQueueItem', () => {
	const basePlaylistTrack: PlaylistTrack = {
		id: 'pt-1',
		position: 0,
		track_name: 'Test Track',
		artist_name: 'Test Artist',
		album_name: 'Test Album',
		album_id: 'album-1',
		artist_id: 'artist-1',
		track_source_id: '42',
		cover_url: '/cover.jpg',
		source_type: 'local',
		available_sources: ['local', 'jellyfin'],
		format: 'flac',
		track_number: 1,
		disc_number: 2,
		duration: 240,
		created_at: '2026-01-01T00:00:00Z',
		plex_rating_key: null,
		library_file_id: null,
		recording_mbid: null
	};

	it('maps playlist rows to queue items, preferring a local copy, and skips rows with nothing to play', () => {
		{
			// Maps local track to QueueItem with its stream address.
			const item = playlistTrackToQueueItem(basePlaylistTrack)!;
			expect(item).not.toBeNull();
			expect(item.sourceType).toBe('local');
			expect(streamUrlFor(item)).toBe('/api/v3/stream/local/42');
			expect(item.trackName).toBe('Test Track');
		}

		{
			// Maps jellyfin track to QueueItem with its stream address.
			const track: PlaylistTrack = {
				...basePlaylistTrack,
				source_type: 'jellyfin',
				track_source_id: 'jf-123',
				format: 'opus'
			};
			const item = playlistTrackToQueueItem(track)!;
			expect(item.sourceType).toBe('jellyfin');
			expect(streamUrlFor(item)).toBe('/api/v3/stream/jellyfin/jf-123');
			expect(item.format).toBe('opus');
		}

		{
			// Returns null for tracks with null track_source_id.
			const track: PlaylistTrack = { ...basePlaylistTrack, track_source_id: null };
			expect(playlistTrackToQueueItem(track)).toBeNull();
		}

		{
			// Prefers local when library_file_id set and available_sources includes local.
			const track: PlaylistTrack = {
				...basePlaylistTrack,
				source_type: 'jellyfin',
				track_source_id: 'jf-123',
				available_sources: ['jellyfin', 'local'],
				library_file_id: '77'
			};
			const item = playlistTrackToQueueItem(track)!;
			expect(item.sourceType).toBe('local');
			expect(item.trackSourceId).toBe('77');
			expect(streamUrlFor(item)).toBe('/api/v3/stream/local/77');
			expect(item.sourceIds).toEqual({ jellyfin: 'jf-123', local: '77' });
		}

		{
			// Plays linked row with empty track_source_id via library_file_id local fallback.
			const track: PlaylistTrack = {
				...basePlaylistTrack,
				source_type: 'spotify',
				track_source_id: null,
				available_sources: ['local'],
				library_file_id: '42'
			};
			const item = playlistTrackToQueueItem(track)!;
			expect(item).not.toBeNull();
			expect(item.sourceType).toBe('local');
			expect(item.trackSourceId).toBe('42');
			expect(streamUrlFor(item)).toBe('/api/v3/stream/local/42');
			expect(item.sourceIds).toEqual({ local: '42' });
		}

		{
			// Returns null for empty row with no track_source_id and no local link.
			const track: PlaylistTrack = {
				...basePlaylistTrack,
				track_source_id: null,
				available_sources: [],
				library_file_id: null
			};
			expect(playlistTrackToQueueItem(track)).toBeNull();
		}
	});
});

describe('remote recording ids', () => {
	const view = (source: RemoteSource): RemoteTrack => ({
		id: 'item-1',
		title: 'Song',
		album_name: 'Album',
		artist_name: 'Artist',
		source,
		part_key: source === 'plex' ? '/library/parts/1/file.flac' : null,
		recording_mbid: 'rec-1'
	});

	it.each(['jellyfin', 'navidrome', 'plex'] as const)(
		'%s keeps the recording it gave under its own source',
		(source) => {
			const [item] = buildRemoteQueueItems([view(source)], baseMeta);
			expect(item.recordingIds).toStrictEqual({ [source]: 'rec-1' });
		}
	);
});
