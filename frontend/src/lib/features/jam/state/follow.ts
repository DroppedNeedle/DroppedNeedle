/**
 * What a listener's player does about the line. It plays the Jam's list by
 * itself, as it plays any queue, and goes from song to song on its own. This
 * only puts it right where it is out of step: looked at as each word of the
 * host comes, and while its own sound runs.
 *
 * It never gives a word, so nothing here can move the host. And it stops by
 * itself: for one word it starts or jumps three times at most, and jumps
 * that have to load stay ten seconds apart.
 */
import type { Cost } from './aim';
import type { Place } from './line';
import { ASK_S, CLOSE_CONVERTED_S, CLOSE_S } from './phone';

/** Starts and jumps for one word. A file that ends early here must not start over and over. */
const MOVES = 3;
/** Between two jumps for one word, ms. */
const APART_MS = 10_000;
/** This close ahead of what is loaded, the load gets there by itself soon: seconds, and how many looks that is given. */
const NEAR_S = 8;
const WAITS = 4;
/** This much longer than the crossfade before a song's end, it is about to join the next: seconds. */
const JOIN_S = 2;

/** What this page's player does. */
export interface Here {
	/** The Jam's song in it, null for none. */
	song: number | null;
	/** Seconds into it. */
	at: number;
	/** Seconds until it is over. */
	left: number;
	/** `stalled`: it wants to play, and its sound has not run for a moment yet. */
	state: 'playing' | 'paused' | 'stalled' | 'ended' | 'failed';
	/** The server converts it, so a jump is a conversion started anew. */
	converted: boolean;
	/** The line's song is in it, and the sound where the line is now: going there waits for nothing. */
	loaded: boolean;
}

/** What was done about the word that stands. A new word starts it again. */
export interface Tries {
	/** Starts and jumps. */
	moves: number;
	/** When it jumped last, ms. */
	jumpedAt: number;
	/** Looks that left it to the load to get there. */
	waits: number;
	/** Whether the Jam was asked for since the line was over. */
	asked: boolean;
}

export type Move =
	/** `by`: what it has to wait for, and is aimed ahead by. */
	| { do: 'play' | 'jump'; song: number; at: number; by: keyof Cost }
	| { do: 'hold'; song: number; at: number }
	/** Look again in a moment: the sound it wants is being loaded. */
	| { do: 'wait' }
	/** Read the Jam: a word may have passed this page by. */
	| { do: 'ask' };

interface Around {
	/** The songs round the line's that can play, null for none. */
	before: number | null;
	after: number | null;
	/** The host's crossfade, seconds. */
	fade: number;
	tries: Tries;
	cost: Cost;
	/** Ms, by any clock that `tries` goes by too. */
	now: number;
}

/** What to do now, or null to leave it alone. */
export function follow(
	place: Place,
	here: Here,
	{ before, after, fade, tries, cost, now }: Around
): Move | null {
	const { song } = place;
	const by = here.loaded ? 'jump' : here.song === song ? 'load' : 'start';
	const move = (kind: 'play' | 'jump'): Move | null =>
		tries.moves < MOVES ? { do: kind, song, at: place.at + cost[by], by } : null;
	if (!place.playing) {
		return here.song === song && here.state === 'paused'
			? null
			: { do: 'hold', song, at: place.at };
	}
	if (place.over > 0) {
		// Its song's time is up. This player goes one song on by itself, asks once, then waits.
		if (here.song === null) return { do: 'hold', song, at: place.at };
		const alone = here.song === after && here.state === 'playing' && here.at >= ASK_S;
		return alone && !tries.asked ? { do: 'ask' } : null;
	}
	const joins = fade + JOIN_S;
	if (here.song !== song) {
		const sounds = here.state === 'playing' || here.state === 'stalled';
		const joining = here.song === before && sounds && here.left < joins;
		const joined = here.song === after && place.left < joins;
		return joining || joined ? null : move('play');
	}
	if (here.state === 'paused') return move('play');
	// The host went back in a song that is over here.
	if (here.state === 'ended' && here.at - place.at > joins) return move('play');
	// A jump now would cut the join short that puts everyone in step anyway.
	if (here.state !== 'playing' || here.left < joins) return null;
	const behind = place.at - here.at;
	if (Math.abs(behind) <= (here.converted ? CLOSE_CONVERTED_S : CLOSE_S)) return null;
	// Once it has loaded that far, a jump lands where it is aimed. One that waits for a load does not.
	const nears = !here.loaded && !here.converted && behind > 0 && behind < NEAR_S;
	if (nears && tries.waits < WAITS) return { do: 'wait' };
	// A jump that landed off, as one that had to load does, is put right once that waits for nothing.
	return here.loaded || now - tries.jumpedAt >= APART_MS ? move('jump') : null;
}
