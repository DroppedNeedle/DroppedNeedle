// Brings the person's own queue back: when the page opens, and once the player
// is let go by a queue that was not theirs.
import { launchYouTubePlayback } from '$lib/features/player/playback/launchYouTubePlayback';
import { hasStoredSession, loadStoredSession, restoreSessionData } from './playerSessionManager';
import { playerStore } from './player.svelte';
import { followSavedQueue } from './queueSync.svelte';

/**
 * A queue another app or tab saved since this one wins; else the stored one
 * resumes, paused, unless something started while it looked. After a shared
 * queue (`pageOpen` false) a player that was closed stays closed, and so does
 * one with a video on its own: that can't wait paused, it starts as it loads.
 */
export async function restoreOwnQueue(pageOpen: boolean): Promise<void> {
	if (!pageOpen && !hasStoredSession()) return;
	await loadStoredSession();
	if (await followSavedQueue(playerStore)) return;
	await loadStoredSession();
	const { shared, playbackState, isPlayerVisible } = playerStore;
	if (shared || playbackState !== 'idle' || isPlayerVisible) return;
	const session = restoreSessionData();
	if (!session || session.queue.length > 0) return playerStore.resumeSession();
	const { nowPlaying } = session;
	if (!pageOpen || !nowPlaying.trackSourceId) return;
	try {
		await launchYouTubePlayback({
			albumId: nowPlaying.albumId,
			albumName: nowPlaying.albumName,
			artistName: nowPlaying.artistName,
			coverUrl: nowPlaying.coverUrl,
			videoId: nowPlaying.trackSourceId,
			embedUrl: nowPlaying.embedUrl
		});
	} catch {
		// A video that can't load leaves the player closed.
	}
}
