import { describe, expect, it } from 'vitest';
import { placeOf } from './line';

// Song 7, from 10 s in, said at 1,000,000 by the server's clock.
const line = (is_playing = true) => ({
	player: 'page',
	song_id: 7,
	position_ms: 10_000,
	at_ms: 1_000_000,
	is_playing
});
const at = (seconds: number) => 1_000_000 + seconds * 1000;

describe('where the line has the Jam', () => {
	it.each([
		['running', line(), 200, at(50), { at: 60, left: 140, playing: true, over: 0 }],
		['paused', line(false), 200, at(50), { at: 10, left: 190, playing: false, over: 0 }],
		['over for 5 s', line(), 200, at(195), { at: 200, left: 0, playing: true, over: 5000 }],
		['paused past its end', line(false), 8, at(50), { at: 8, left: 0, playing: false, over: 0 }],
		['length unknown', line(), null, at(900), { at: 910, left: Infinity, playing: true, over: 0 }],
		['a clock a little behind', line(), 200, at(-2), { at: 10, left: 190, playing: true, over: 0 }]
	])('%s', (_, said, length, now, place) => {
		expect(placeOf(said, length, now)).toEqual({ song: 7, ...place });
	});
});
