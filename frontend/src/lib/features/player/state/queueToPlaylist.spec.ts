import { describe, expect, it } from 'vitest';
import type { QueueItem } from '$lib/features/player/playback/types';
import {
	defaultSessionTitle,
	mapQueueToPlaylistTracks,
	MAX_PLAYLIST_NAME_LEN
} from './queueToPlaylist';

const REC_MBID = '11111111-2222-4333-8444-555555555555';
const ALBUM_MBID = 'aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee';
const ARTIST_MBID = '99999999-8888-4777-8666-555555555555';

function makeItem(overrides: Partial<QueueItem> = {}): QueueItem {
	return {
		trackSourceId: 'local-1',
		trackName: 'Song A',
		artistName: 'Artist A',
		trackNumber: 1,
		discNumber: 1,
		albumId: 'album-1',
		albumName: 'Album A',
		coverUrl: '/api/v3/library/albums/album-1/artwork?size=250',
		sourceType: 'local',
		duration: 210,
		format: 'flac',
		...overrides
	};
}

describe('defaultSessionTitle', () => {
	it('returns the active station or session label when present', () => {
		const now = new Date(2026, 11, 28, 14, 0, 0);
		expect(defaultSessionTitle(now, '  Boards of Canada Radio  ')).toBe('Boards of Canada Radio');
		expect(defaultSessionTitle(now, 'Queue DJ - Deep Cut')).toBe('Queue DJ - Deep Cut');
	});

	it('falls back to "Queue - <Mon D>" when no label is active', () => {
		expect(defaultSessionTitle(new Date(2026, 11, 28))).toBe('Queue - Dec 28');
		expect(defaultSessionTitle(new Date(2026, 0, 5), null)).toBe('Queue - Jan 5');
		expect(defaultSessionTitle(new Date(2026, 6, 14), '   ')).toBe('Queue - Jul 14');
	});

	it('caps oversized station labels to the server playlist name limit', () => {
		const oversized = 'A'.repeat(MAX_PLAYLIST_NAME_LEN + 40);
		expect(defaultSessionTitle(new Date(2026, 11, 28), oversized)).toHaveLength(
			MAX_PLAYLIST_NAME_LEN
		);
	});
});

describe('mapQueueToPlaylistTracks', () => {
	it('slices upcoming vs all in linear order when shuffle is inactive', () => {
		const queue = [0, 1, 2, 3].map((n) =>
			makeItem({ trackSourceId: `t-${n}`, trackName: `Song ${n}`, trackNumber: n + 1 })
		);

		const upcoming = mapQueueToPlaylistTracks(queue, 1, 'upcoming', null);
		expect(upcoming.skippedPreviews).toBe(0);
		expect(upcoming.tracks.map((t) => t.track_name)).toEqual(['Song 1', 'Song 2', 'Song 3']);

		const all = mapQueueToPlaylistTracks(queue, 1, 'all', null);
		expect(all.skippedPreviews).toBe(0);
		expect(all.tracks.map((t) => t.track_name)).toEqual(['Song 0', 'Song 1', 'Song 2', 'Song 3']);
	});

	it('respects active shuffleOrder for both upcoming and all scopes', () => {
		const queue = [0, 1, 2, 3].map((n) =>
			makeItem({ trackSourceId: `t-${n}`, trackName: `Song ${n}` })
		);
		const shuffleOrder = [3, 2, 0, 1];

		// Playing index 2 (position 1 in shuffleOrder): upcoming is [2, 0, 1].
		const upcoming = mapQueueToPlaylistTracks(queue, 2, 'upcoming', shuffleOrder);
		expect(upcoming.tracks.map((t) => t.track_name)).toEqual(['Song 2', 'Song 0', 'Song 1']);

		// All follows the full shuffle order [3, 2, 0, 1].
		const all = mapQueueToPlaylistTracks(queue, 2, 'all', shuffleOrder);
		expect(all.tracks.map((t) => t.track_name)).toEqual(['Song 3', 'Song 2', 'Song 0', 'Song 1']);
	});

	it('repairs duplicate, partial, and out-of-bounds shuffleOrder entries and handles boundary currentIndex values', () => {
		const queue = [0, 1, 2, 3].map((n) =>
			makeItem({ trackSourceId: `t-${n}`, trackName: `Song ${n}` })
		);

		// Duplicate index 2, out-of-bounds 99 / -1, and missing indices 0 and 3 -> [2, 1, 0, 3].
		const repairedAll = mapQueueToPlaylistTracks(queue, 3, 'all', [2, 2, 99, -1, 1]);
		expect(repairedAll.tracks.map((t) => t.track_name)).toEqual([
			'Song 2',
			'Song 1',
			'Song 0',
			'Song 3'
		]);

		// Missing currentIndex (3) was appended to the repaired permutation, so upcoming includes only [3].
		const repairedLast = mapQueueToPlaylistTracks(queue, 3, 'upcoming', [2, 2, 1]);
		expect(repairedLast.tracks.map((t) => t.track_name)).toEqual(['Song 3']);

		// Boundary currentIndex values: -1 starts at 0, 0 starts at head, last includes only last.
		expect(
			mapQueueToPlaylistTracks(queue, -1, 'upcoming', null).tracks.map((t) => t.track_name)
		).toEqual(['Song 0', 'Song 1', 'Song 2', 'Song 3']);
		expect(
			mapQueueToPlaylistTracks(queue, 0, 'upcoming', null).tracks.map((t) => t.track_name)
		).toEqual(['Song 0', 'Song 1', 'Song 2', 'Song 3']);
		expect(
			mapQueueToPlaylistTracks(queue, 3, 'upcoming', null).tracks.map((t) => t.track_name)
		).toEqual(['Song 3']);
	});

	it('maps local, remote servers, YouTube, and MusicBrainz-backed items accurately', () => {
		const queue: QueueItem[] = [
			makeItem({
				sourceType: 'local',
				trackSourceId: 'file-1',
				trackName: 'Local Song',
				artistId: ARTIST_MBID,
				albumId: '',
				localAlbumId: 'local-album-9',
				format: 'mp3',
				sourceFormats: { local: 'flac' },
				trackNumber: 1.5,
				discNumber: Number.NaN,
				availableSources: ['local', 'preview']
			}),
			makeItem({
				sourceType: 'jellyfin',
				trackSourceId: 'jf-42',
				trackName: 'Jellyfin Song',
				availableSources: ['jellyfin']
			}),
			makeItem({
				sourceType: 'navidrome',
				trackSourceId: 'nd-7',
				trackName: 'Navidrome Song',
				availableSources: ['navidrome']
			}),
			makeItem({
				sourceType: 'plex',
				trackSourceId: '/library/parts/99/file.flac',
				plexRatingKey: 'rk-555',
				trackName: 'Plex Song',
				availableSources: ['plex']
			}),
			makeItem({
				sourceType: 'youtube',
				trackSourceId: 'dQw4w9WgXcQ',
				trackName: 'YouTube Song',
				albumName: '',
				recordingIds: { youtube: REC_MBID }
			}),
			// Unhydrated radio YouTube placeholder with recording MBID becomes an unsourced MBID entry.
			makeItem({
				sourceType: 'youtube',
				trackSourceId: '',
				trackName: 'Radio Catalog Song',
				albumId: ALBUM_MBID,
				albumName: 'Radio Album',
				trackNumber: 0,
				recordingIds: { youtube: REC_MBID }
			}),
			// Preview carrying a valid MusicBrainz recording MBID is savable as an unsourced entry.
			makeItem({
				sourceType: 'preview',
				isPreview: true,
				trackSourceId: 'preview:id',
				trackName: 'Preview With MBID',
				albumId: ALBUM_MBID,
				recordingIds: { preview: REC_MBID }
			})
		];

		const { tracks, skippedPreviews } = mapQueueToPlaylistTracks(queue, 0, 'all');
		expect(skippedPreviews).toBe(0);
		expect(tracks).toHaveLength(7);

		expect(tracks[0]).toMatchObject({
			source_type: 'local',
			track_source_id: 'file-1',
			album_id: 'local-album-9',
			artist_id: ARTIST_MBID,
			format: 'flac',
			track_number: null,
			disc_number: null,
			available_sources: ['local']
		});
		expect(tracks[1]).toMatchObject({ source_type: 'jellyfin', track_source_id: 'jf-42' });
		expect(tracks[2]).toMatchObject({ source_type: 'navidrome', track_source_id: 'nd-7' });
		expect(tracks[3]).toMatchObject({
			source_type: 'plex',
			track_source_id: '/library/parts/99/file.flac',
			plex_rating_key: 'rk-555'
		});
		expect(tracks[4]).toMatchObject({
			source_type: 'youtube',
			track_source_id: 'dQw4w9WgXcQ',
			album_name: 'Unknown Album',
			recording_mbid: REC_MBID
		});
		expect(tracks[5]).toMatchObject({
			source_type: '',
			track_source_id: null,
			album_id: ALBUM_MBID,
			track_number: null,
			recording_mbid: REC_MBID
		});
		expect(tracks[6]).toMatchObject({
			source_type: '',
			track_source_id: null,
			album_id: ALBUM_MBID,
			recording_mbid: REC_MBID
		});
	});

	it('skips ephemeral 30-second previews without a savable source or MBID and reports their count', () => {
		const queue: QueueItem[] = [
			makeItem({ trackSourceId: 'local-1', trackName: 'Kept 1' }),
			makeItem({
				sourceType: 'preview',
				isPreview: true,
				trackSourceId: 'preview:artist:one',
				trackName: 'Ephemeral Preview 1',
				recordingIds: undefined
			}),
			makeItem({
				sourceType: 'preview',
				isPreview: true,
				trackSourceId: 'preview:artist:two',
				trackName: 'Ephemeral Preview 2',
				recordingIds: { preview: 'not-a-valid-mbid' }
			}),
			makeItem({
				sourceType: 'preview',
				isPreview: true,
				trackSourceId: 'preview:fallback',
				sourceIds: { local: 'local-fallback-9' },
				trackName: 'Preview With Local Fallback'
			})
		];

		const mapped = mapQueueToPlaylistTracks(queue, 0, 'all');
		expect(mapped.skippedPreviews).toBe(2);
		expect(mapped.tracks.map((t) => [t.track_name, t.source_type, t.track_source_id])).toEqual([
			['Kept 1', 'local', 'local-1'],
			['Preview With Local Fallback', 'local', 'local-fallback-9']
		]);
	});

	it('handles empty and all-preview queues cleanly', () => {
		expect(mapQueueToPlaylistTracks([], 0, 'upcoming')).toEqual({
			tracks: [],
			skippedPreviews: 0
		});

		const previewsOnly = [
			makeItem({ sourceType: 'preview', isPreview: true, trackName: 'Clip 1' }),
			makeItem({ sourceType: 'preview', isPreview: true, trackName: 'Clip 2' })
		];
		expect(mapQueueToPlaylistTracks(previewsOnly, 0, 'all')).toEqual({
			tracks: [],
			skippedPreviews: 2
		});
	});
});
