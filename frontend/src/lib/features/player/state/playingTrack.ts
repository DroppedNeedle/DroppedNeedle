import { playerStore } from './player.svelte';
import { libraryTrackId } from './skipByRating.svelte';

/** The library track playing: its own id, or its library copy's. */
export function playingTrackId(): string | null {
	const np = playerStore.nowPlaying;
	const item = playerStore.currentQueueItem;
	if (item && item.trackSourceId === np?.trackSourceId) return libraryTrackId(item);
	return np?.sourceType === 'local' ? (np.trackSourceId ?? null) : null;
}
