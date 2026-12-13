/**
 * What a Jam's line says now. The line is the host's word: this song, from
 * this spot, since this time. Between words the clock moves the spot inside
 * that one song, and once its time is up the line is over. It never runs on
 * into another song.
 */
import type { Jam, JamChanged } from './copy';
import { hostOf } from './jamItems';

/** How long a line is over, or the server out of reach, before the panel says so. */
export const QUIET_MS = 5000;

/** Where the line has the Jam. */
export interface Place {
	song: number;
	/** Seconds into it, never past its end. */
	at: number;
	/** Seconds until its end; Infinity while its length is not known. */
	left: number;
	playing: boolean;
	/** How long ago its time was up, ms; 0 while it is not. */
	over: number;
}

/** Where the line has the Jam at `now`, a server time, for a song `length` seconds long. */
export function placeOf(
	line: JamChanged['playing'],
	length: number | null | undefined,
	now: number
): Place {
	const { song_id: song, is_playing: playing } = line;
	// A clock a little behind the server's must not put the spot before the word.
	const spot = line.position_ms + (playing ? Math.max(0, now - line.at_ms) : 0);
	if (!length) return { song, at: spot / 1000, left: Infinity, playing, over: 0 };
	const past = Math.max(0, spot - length * 1000);
	const at = (spot - past) / 1000;
	return { song, at, left: length - at, playing, over: playing ? past : 0 };
}

/** Whether a Jam's line is driven by one of the host's music apps. */
export const fromApp = (line: JamChanged['playing']): boolean => line.player.startsWith('app:');

/** What the panel says when a skip or seek got no answer in 5 s. */
export const noAnswer = (jam: Jam, own: boolean): string =>
	own ? "Your other device or tab didn't answer" : `${hostOf(jam, true)}'s device didn't answer`;

/**
 * The one line that says what the Jam does, on a page that does not play it:
 * a member's, or with `own` another of the host's.
 */
export function statusOf(jam: Jam, { song, playing, over }: Place, own: boolean): string {
	const isLast = jam.queue.at(-1) === song;
	if (!playing) return own ? 'Paused' : `${hostOf(jam, true)} paused`;
	if (over > 0 && isLast) return own ? 'Nothing next' : 'Nothing next. Add a song.';
	const app = fromApp(jam.playing);
	if (over >= QUIET_MS) {
		if (own) return app ? 'Your app went quiet' : 'Your other device or tab went quiet';
		return `Waiting for ${hostOf(jam)}`;
	}
	if (own) return app ? 'Playing in your app' : 'Playing on another device or tab';
	if (app && jam.members_steer) return `${hostOf(jam, true)} is playing from an app`;
	return `${hostOf(jam, true)} is playing`;
}
