import { describe, expect, it } from 'vitest';
import type { Jam } from './copy';
import { noAnswer, placeOf, statusOf } from './line';

// Song 7, from 10 s in, said at 1,000,000 by the server's clock.
const line = (is_playing = true, player = 'page') => ({
	player,
	song_id: 7,
	position_ms: 10_000,
	at_ms: 1_000_000,
	is_playing
});
const at = (seconds: number) => 1_000_000 + seconds * 1000;
const jamWith = (playing: Jam['playing']): Jam => ({
	id: 'J',
	revision: 1,
	now_ms: at(0),
	expires_at: at(3600),
	name: "Harvey's Jam",
	songs_wait: true,
	members_steer: false,
	playing,
	people: [{ id: 1, user_id: 'harvey', name: 'Harvey', host: true, state: 'joined' }],
	queue: [7, 8],
	waiting: [],
	songs: []
});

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

	it.each([
		['app playing', line(true, 'app:0123456789abcdef'), at(50), 'Playing in your app'],
		['app quiet', line(true, 'app:0123456789abcdef'), at(195), 'Your app went quiet'],
		['app paused', line(false, 'app:0123456789abcdef'), at(50), 'Paused']
	])('host status: %s', (_, said, now, text) => {
		expect(statusOf(jamWith(said), placeOf(said, 200, now), true)).toBe(text);
	});

	it('names app playback for members only when steer is on, and formats noAnswer', () => {
		const app = line(true, 'app:0123456789abcdef');
		const place = placeOf(app, 200, at(50));
		const off = jamWith(app);
		expect(statusOf(off, place, false)).toBe('Harvey is playing');
		expect(statusOf({ ...off, members_steer: true }, place, false)).toBe(
			'Harvey is playing from an app'
		);
		expect(noAnswer(off, false)).toBe("Harvey's device didn't answer");
		expect(noAnswer(off, true)).toBe("Your other device or tab didn't answer");
	});
});
