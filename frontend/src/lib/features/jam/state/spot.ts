/** This page's player in the Jam's words: where it is, and how it goes from one song to the next. */
import { crossfade } from '$lib/features/player/state/crossfade.svelte';
import { playerStore } from '$lib/features/player/state/player.svelte';
import type { JamFade } from './word';

/**
 * Seconds into the song in the player, as it is this moment. The player hears
 * of it about four times a second; between those the audio element knows.
 */
export function spotNow(): number {
	const { currentSource, isPlaying, progress } = playerStore;
	const at = isPlaying && currentSource ? currentSource.getCurrentTime() : progress;
	// A song that starts further in is not there yet: its element still counts from its start.
	return Math.abs(at - progress) < 1 ? at : progress;
}

/** The crossfade this player goes by. */
export function fadeNow(): JamFade {
	const { seconds, smart, insideAlbums } = crossfade.inForce;
	return { seconds, smart, inside_albums: insideAlbums };
}

const NONE: JamFade = { seconds: 0, smart: false, inside_albums: false };

/** Plays with the host's crossfade, or with none where his word named none. */
export function borrowFade({ seconds, smart, inside_albums }: JamFade = NONE): void {
	crossfade.borrow({ seconds, smart, insideAlbums: inside_albums });
}
