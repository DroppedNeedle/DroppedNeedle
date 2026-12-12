import { describe, expect, it } from 'vitest';
import { wordDue, type Sounding, type Word } from './word';

const OFF = { seconds: 0, smart: true, inside_albums: false };
const SIX = { ...OFF, seconds: 6 };
/** Times are in seconds here; the songs are 200 s long. */
const player = (
	song: number | null,
	state: Sounding['state'],
	at: number,
	since = 0,
	fade = OFF
): Sounding => ({ song, at, state, since: since * 1000, fade });
const word = (song: number, playing: boolean, at: number, when: number, fade = OFF): Word => ({
	song,
	at,
	playing,
	when: when * 1000,
	fade
});
/** Song 1, playing from its start at time 0. */
const FIRST = word(1, true, 0, 0);
const PAUSED = word(1, false, 60, 60);
const STALLED = word(1, false, 60, 63);

describe("the word a host's page owes", () => {
	it.each<[string, Sounding, Word | null, number, [number, boolean, number] | null, typeof OFF?]>([
		['another crossfade', player(1, 'playing', 60, 0, SIX), FIRST, 60, [1, true, 60], SIX],
		['nothing said yet', player(1, 'playing', 3), null, 3, [1, true, 3]],
		['in step', player(1, 'playing', 60), FIRST, 60, null],
		['0.3 s off is in step', player(1, 'playing', 59.7), FIRST, 60, null],
		['0.4 s behind', player(1, 'playing', 59.6), FIRST, 60, [1, true, 59.6]],
		['a jump', player(1, 'playing', 120), FIRST, 60, [1, true, 120]],
		['the next song, 60 ms after', player(2, 'playing', 0), FIRST, 200.06, [2, true, 0]],
		['the next song, early in a fade', player(2, 'playing', 0), FIRST, 194, [2, true, 0]],
		['Next, 0.2 s into a song', player(2, 'playing', 0), FIRST, 0.2, [2, true, 0]],
		['the same song from its start', player(1, 'playing', 0), FIRST, 100, [1, true, 0]],
		['Pause', player(1, 'paused', 60, 60), FIRST, 60, [1, false, 60]],
		['still paused, minutes later', player(1, 'paused', 60, 60), PAUSED, 300, null],
		['a jump while paused', player(1, 'paused', 90, 60), PAUSED, 300, [1, false, 90]],
		['Play', player(1, 'playing', 60, 300), PAUSED, 300, [1, true, 60]],
		['buffers for 2 s', player(1, 'stalled', 60, 60), FIRST, 62, null],
		['buffers for 3 s', player(1, 'stalled', 60, 60), FIRST, 63, [1, false, 60]],
		['still buffering after that word', player(1, 'stalled', 60, 60), STALLED, 90, null],
		['sound is back', player(1, 'playing', 60.1, 90), STALLED, 90, [1, true, 60.1]],
		['sound is back after 2 s', player(1, 'playing', 60.1, 62), FIRST, 62.1, [1, true, 60.1]],
		['the next song loads for 2 s', player(2, 'stalled', 0, 200), FIRST, 202, null],
		['the next song loads for 3 s', player(2, 'stalled', 0, 200), FIRST, 203, [2, false, 0]],
		['longer than listed', player(1, 'playing', 205), FIRST, 205, null],
		['ran out half a minute ago', player(1, 'ended', 200, 200), FIRST, 230, null],
		['ran out, then a song came in', player(3, 'playing', 0, 600), FIRST, 600, [3, true, 0]],
		['no song of the Jam here', player(null, 'paused', 0), FIRST, 60, null],
		['no word got through for a minute', player(2, 'playing', 58), FIRST, 258, [2, true, 58]]
	])('%s', (_, sounding, said, at, owed, fade) => {
		expect(wordDue(sounding, said, at * 1000)).toEqual(owed && word(...owed, at, fade));
	});
});
