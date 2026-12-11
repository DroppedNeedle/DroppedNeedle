// The one saved play queue the web player shares with Subsonic apps.
import { api } from '$lib/api/client';
import { getApiUrl } from '$lib/api/api-utils';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { libraryCoverPath } from '$lib/features/library/queries/LocalV3Adapters';
import type { QueueItem } from '../playback/types';
import type { StoredSession } from '../state/playerUtils';
import { buildNowPlayingMetadata } from '../state/playerSourceResolver';

export type PlayQueue = components['schemas']['PlayQueue'];
export type PlayQueueSave = components['schemas']['PlayQueueSave'];

const endpoint = v3('/api/v3/me/play-queue');

export function readPlayQueue(): Promise<PlayQueue> {
	return api.v3.GET(endpoint);
}

/** `keepalive` lets the save finish while the tab closes. */
export function writePlayQueue(save: PlayQueueSave, keepalive = false) {
	return api.v3.PUT(endpoint, save, { keepalive });
}

function queueItem(track: PlayQueue['tracks'][number]): QueueItem {
	const cover = libraryCoverPath(track.album_id, false);
	return {
		trackSourceId: track.id,
		trackName: track.title,
		artistName: track.artist_name,
		artistId: track.artist_id ?? undefined,
		albumId: track.album_id,
		albumName: track.album_title,
		trackNumber: track.track_number,
		discNumber: track.disc_number,
		duration: track.duration_seconds ?? undefined,
		format: track.format,
		bitRate: track.bit_rate ?? null,
		sampleRate: track.sample_rate ?? null,
		audioChannels: track.channels ?? null,
		coverUrl: cover ? getApiUrl(cover) : null,
		sourceType: 'local',
		availableSources: ['local']
	};
}

/** The saved queue as a session the player resumes, paused; null when it is empty. */
export function sessionOf(queue: PlayQueue, userId: string): StoredSession | null {
	const items = queue.tracks.map(queueItem);
	const currentIndex = queue.current_index ?? 0;
	const current = items[currentIndex];
	if (!current) return null;
	return {
		userId,
		nowPlaying: buildNowPlayingMetadata(current),
		queue: items,
		currentIndex,
		progress: queue.position_ms / 1000,
		shuffleEnabled: false,
		shuffleOrder: []
	};
}
