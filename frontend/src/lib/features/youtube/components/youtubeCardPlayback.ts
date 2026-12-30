import { v3 } from '$lib/api/v3/endpoint';
import { api } from '$lib/api/client';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { toastStore } from '$lib/stores/toast';
import {
	buildQueueItemsFromYouTube,
	type TrackMeta
} from '$lib/features/player/playback/queueHelpers';
import { openGlobalPlaylistModal } from '$lib/features/playlists/state/playlistModal.svelte';
import { getCoverUrl } from '$lib/utils/errorHandling';
import type { QueueItem } from '$lib/features/player/playback/types';
import type { YouTubeLink } from '$lib/features/youtube/queries/types';

function buildMeta(link: YouTubeLink): TrackMeta {
	return {
		albumId: link.album_id,
		albumName: link.album_name,
		artistName: link.artist_name,
		coverUrl: getCoverUrl(link.cover_url, link.album_id)
	};
}

/** A link's songs, or none once it has said why there are none. */
export async function linkedItems(link: YouTubeLink): Promise<QueueItem[]> {
	try {
		const tracks = await api.v3.GET(
			v3('/api/v3/youtube/track-links/{album_id}', { path: { album_id: link.album_id } })
		);
		if (tracks.length === 0) toastStore.notify('No tracks linked yet', 'info');
		return buildQueueItemsFromYouTube(tracks, buildMeta(link));
	} catch (error) {
		toastStore.fromError(error, "Couldn't load the track list");
		return [];
	}
}

export async function ytCardQuickPlay(link: YouTubeLink): Promise<boolean> {
	const items = await linkedItems(link);
	if (items.length === 0) return false;
	playerStore.playQueue(items, 0, false);
	return true;
}

export async function ytCardQuickShuffle(link: YouTubeLink): Promise<boolean> {
	const items = await linkedItems(link);
	if (items.length === 0) return false;
	playerStore.playQueue(items, 0, true);
	return true;
}

export async function ytCardAddToPlaylist(link: YouTubeLink): Promise<void> {
	const items = await linkedItems(link);
	if (items.length > 0) openGlobalPlaylistModal(items);
}
