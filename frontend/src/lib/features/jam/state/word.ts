/**
 * When the host's page speaks. The server's line says which song plays, from
 * which spot, since when; only the page that plays may move it. So that page
 * gives its word whenever its last one no longer says what its player does,
 * and stays quiet otherwise.
 *
 * It compares with its own last word, not with the line in its copy of the
 * Jam. That one goes by the server's clock, which a page knows only roughly,
 * so a host would go on putting right what is not his player's doing.
 */
import type { components } from '$lib/api/v3/openapi';
import { SLACK_S } from './phone';

/** How the page that plays goes from one song to the next. */
export type JamFade = components['schemas']['JamFade'];

/** How long the sound may be away before it is a pause to everyone else, ms. */
export const STALL_MS = 3000;

/** What this page's player does. */
export interface Sounding {
	/** The Jam's song in the player, null for none. */
	song: number | null;
	/** Seconds into it. */
	at: number;
	/** `stalled`: it wants to play, and there is no sound. `ended`: it waits for a song to come in. */
	state: 'playing' | 'paused' | 'stalled' | 'ended';
	/** When it got into this state, ms. */
	since: number;
	/** The crossfade it plays with. */
	fade: JamFade;
}

/** The last word the server took from this page. */
export interface Word {
	song: number;
	at: number;
	playing: boolean;
	/** When it was true here, ms. */
	when: number;
	fade: JamFade;
}

const sameFade = (a: JamFade, b: JamFade) =>
	a.seconds === b.seconds && a.smart === b.smart && a.inside_albums === b.inside_albums;

/** The word this page owes, or null when its last one still says what it does. */
export function wordDue(player: Sounding, said: Word | null, now: number): Word | null {
	const { song, at, state, since, fade } = player;
	// Running out is not a pause: the line is over by itself, and the next song says the rest.
	if (song === null || state === 'ended') return null;
	if (state === 'stalled' && now - since < STALL_MS) return null;
	const playing = state === 'playing';
	if (said?.song === song && said.playing === playing && sameFade(said.fade, fade)) {
		const there = said.at + (said.playing ? (now - said.when) / 1000 : 0);
		if (Math.abs(at - there) <= SLACK_S) return null;
	}
	return { song, at, playing, when: now, fade };
}
