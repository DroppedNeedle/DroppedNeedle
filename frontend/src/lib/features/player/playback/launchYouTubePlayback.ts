import { tick } from 'svelte';
import { playerStore } from '$lib/features/player/state/player.svelte';
import {
	createPlaybackSource,
	ensureSourceModule
} from '$lib/features/player/playback/createSource';
import { getCoverUrl } from '$lib/utils/errorHandling';

export type YouTubePlaybackPayload = {
	albumId: string;
	albumName: string;
	artistName: string;
	videoId: string;
	coverUrl?: string | null;
	embedUrl?: string;
	artistId?: string;
};

type LaunchYouTubePlaybackOptions = {
	onLoadError?: (error: unknown) => void;
	stopOnError?: boolean;
};

export async function launchYouTubePlayback(
	payload: YouTubePlaybackPayload,
	options: LaunchYouTubePlaybackOptions = {}
): Promise<void> {
	const { stopOnError = true, onLoadError } = options;
	const normalizedCoverUrl = getCoverUrl(payload.coverUrl ?? null, payload.albumId);

	await ensureSourceModule('youtube');
	const source = createPlaybackSource('youtube');
	const plays = playerStore.playAlbum(source, {
		albumId: payload.albumId,
		albumName: payload.albumName,
		artistName: payload.artistName,
		coverUrl: normalizedCoverUrl,
		sourceType: 'youtube',
		trackSourceId: payload.videoId,
		embedUrl: payload.embedUrl ?? `https://www.youtube.com/embed/${payload.videoId}`,
		artistId: payload.artistId
	});
	if (!plays) return;

	await tick();

	try {
		await source.load({ trackSourceId: payload.videoId });
	} catch (error) {
		// Something else may have the player by now.
		if (stopOnError && playerStore.currentSource === source) {
			playerStore.stop();
		}
		onLoadError?.(error);
		throw error;
	}
}
