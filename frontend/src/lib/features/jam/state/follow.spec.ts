import { describe, expect, it } from 'vitest';
import { createAim, type Cost } from './aim';
import { follow, type Here, type Move, type Tries } from './follow';
import { placeOf } from './line';
import { SETTLED_S } from './phone';
import { wordDue, type Sounding, type Word } from './word';

/** Songs 1, 2 and 3 are 200 s long. Times are in seconds. */
const LENGTH = 200;
const UNTRIED: Tries = { moves: 0, jumpedAt: -Infinity, waits: 0, asked: false };
const NOTHING: Cost = { start: 0, load: 0, jump: 0 };

interface Line {
	song_id: number;
	position_ms: number;
	at_ms: number;
	is_playing: boolean;
}

describe('what a listener does about the line', () => {
	// Song 2 from 60 s, said at time 0.
	const SAID: Line = { song_id: 2, position_ms: 60_000, at_ms: 0, is_playing: true };
	const PAUSED = { ...SAID, is_playing: false };
	const NEW = { ...SAID, position_ms: 0 };
	const on = (song: number | null, at: number, state: Here['state'] = 'playing'): Here => ({
		song,
		at,
		left: LENGTH - at,
		state,
		converted: false,
		loaded: song === 2
	});
	const converted = (at: number): Here => ({ ...on(2, at), converted: true, loaded: false });
	const jumped = (jumpedAt: number): Tries => ({
		...UNTRIED,
		moves: 1,
		jumpedAt
	});
	/** The line is this far from what is loaded here. */
	const away = (at: number): Here => ({ ...on(2, at), loaded: false });
	const thrice: Tries = { ...UNTRIED, moves: 3 };
	const cost = { start: 3, load: 2, jump: 0.3 };

	it.each<
		[string, Line, Here, number, (string | number)[] | null, Partial<Parameters<typeof follow>[2]>?]
	>([
		['in step', SAID, on(2, 60.2), 0, null],
		['0.4 s behind', SAID, on(2, 59.6), 0, ['jump', 60]],
		['0.4 s ahead', SAID, on(2, 60.4), 0, ['jump', 60]],
		['jumps cost 0.3 s here', SAID, on(2, 59), 0, ['jump', 60.3], { cost }],
		['not loaded that far, nor soon', SAID, away(50), 0, ['jump', 62], { cost }],
		['not loaded that far, but it will be in a moment', SAID, away(56), 0, ['wait']],
		[
			'waited, and it was not',
			SAID,
			away(56),
			0,
			['jump', 60],
			{ tries: { ...UNTRIED, waits: 4 } }
		],
		['ahead of it, and what is before is not here', SAID, away(63), 0, ['jump', 60]],
		['converted, a jump costs a start', SAID, converted(50), 0, ['jump', 62], { cost }],
		['three moves for this word', SAID, on(2, 59), 0, null, { tries: thrice }],
		['a jump 4 s ago, and it is loaded', SAID, on(2, 63), 4, ['jump', 64], { tries: jumped(0) }],
		['a jump 2 s ago, and it has to load', SAID, away(64), 2, null, { tries: jumped(0) }],
		['a jump 10 s ago, and it has to load', SAID, away(72), 10, ['jump', 70], { tries: jumped(0) }],
		['converted, 1.5 s off', SAID, converted(58.5), 0, null],
		['converted, 3 s off', SAID, converted(57), 0, ['jump', 60]],
		['off, with the join 1.4 s away', SAID, on(2, 198.6), 139, null],
		['the host pauses', PAUSED, on(2, 60), 0, ['hold', 60]],
		['he is still paused', PAUSED, on(2, 60, 'paused'), 99, null],
		[
			'he skips here while paused',
			{ ...PAUSED, position_ms: 0 },
			on(1, 60, 'paused'),
			0,
			['hold', 0]
		],
		['he plays on', SAID, on(2, 60, 'paused'), 1, ['play', 61]],
		['he went on 6 s early, in a fade', NEW, on(1, 193), 0, null, { fade: 6 }],
		['he went on, 40 s are left here', NEW, on(1, 160), 0, ['play', 0], { fade: 6 }],
		['this player went on first', SAID, on(3, 1), 138.5, null],
		['it went on first, and the song fails', SAID, on(3, 0, 'failed'), 138.5, null],
		['this player is a song ahead', SAID, on(3, 1), 60, ['play', 120]],
		['the same after three moves', SAID, on(3, 1), 60, null, { tries: thrice }],
		['just switched on', SAID, on(null, 0, 'ended'), 0, ['play', 60]],
		['switched on, and starts cost 3 s', SAID, on(null, 0, 'ended'), 0, ['play', 63], { cost }],
		['buffering, or waiting for the server', SAID, on(2, 50, 'stalled'), 0, null],
		['this song fails here', SAID, on(2, 0, 'failed'), 0, null],
		['the last one failed here', NEW, on(1, 0, 'failed'), 0, ['play', 0]],
		['ended a moment before the next word', NEW, on(1, 200, 'ended'), 0.1, ['play', 0.1]],
		['ran out, and the host plays it again', NEW, on(2, 200, 'ended'), 0.1, ['play', 0.1]],
		['ended a moment before the host', SAID, on(2, 200, 'ended'), 139, null],
		['the line is over, its song still plays here', SAID, on(2, 199.5), 140.5, null],
		['over, 3 s into the next by itself', SAID, on(3, 3), 143, null],
		['over, 5 s into it', SAID, on(3, 5), 145, ['ask']],
		['it has asked', SAID, on(3, 9), 149, null, { tries: { ...UNTRIED, asked: true } }],
		['that one ended too', SAID, on(3, 200, 'ended'), 345, null],
		['switched on when it was over', SAID, on(null, 0, 'ended'), 600, ['hold', 200]]
	])('%s', (_, line, here, at, wanted, around) => {
		const place = placeOf({ player: 'page', ...line }, LENGTH, at * 1000);
		const move = follow(place, here, {
			before: 1,
			after: 3,
			fade: 0,
			tries: UNTRIED,
			cost: NOTHING,
			now: at * 1000,
			...around,
			...(around?.tries && {
				tries: { ...around.tries, jumpedAt: around.tries.jumpedAt * 1000 }
			})
		});
		const [kind, spot] = wanted ?? [];
		if (!wanted) expect(move).toBeNull();
		else
			expect(move).toMatchObject(
				spot === undefined ? { do: kind } : { do: kind, song: 2, at: spot }
			);
	});
});

/**
 * A whole evening: a host and a listener as small models, the host's words on
 * a network between them. What the host's page does about its player is
 * `wordDue`, what the listener's does is `follow`, and nothing else.
 */
interface Evening {
	songs?: number;
	/** How long a song is, and how long the library says. */
	length?: number;
	listed?: number;
	fade?: number;
	/** Ms a word takes to the server, and a message or an answer back. */
	up?: number;
	down?: number;
	/** Seconds a start takes on the listener's device, going to a spot not loaded yet, and a jump. */
	start?: number;
	load?: number;
	jump?: number;
	/** How many seconds of a song are loaded in one. */
	speed?: number;
	converted?: boolean;
	/** How much later a converted song starts than the host's, each time. */
	later?: number;
	/** The event stream is dead after the first word. */
	deaf?: boolean;
	/** The host jumps: at which second, to which spot. */
	scrubs?: [number, number][];
}

type Spoken = Line & { player: string };

const STEP = 50;
const FADE = { seconds: 0, smart: false, inside_albums: false };

function evening({
	songs = 10,
	length = LENGTH,
	listed = length,
	fade = 0,
	up = 40,
	down = 40,
	start = 0.8,
	load = start,
	jump = 0.02,
	speed = Infinity,
	converted = false,
	later = 0,
	deaf = false,
	scrubs = []
}: Evening) {
	// The two clocks are 45 ms apart.
	const HOST_AHEAD = 20;
	const LISTENER_AHEAD = -25;
	const host = { song: 1, at: 0, state: 'playing' as Sounding['state'] };
	let said: Word | null = null;
	let line: Spoken | null = null;
	let words = 0;

	const me = { song: null as number | null, at: 0, state: 'ended' as Here['state'], soundsAt: 0 };
	// What is loaded of its song: from which spot, and since when it loads.
	let buffer = { from: 0, since: 0 };
	let held: Spoken | null = null;
	let last = 0;
	let tries = UNTRIED;
	const aim = createAim();
	let lookAt = Infinity;

	const post: { at: number; run: () => void }[] = [];
	const count = { starts: 0, jumps: 0, questions: 0, off: 0 };
	// The furthest it was off after the first minute.
	let worst = 0;
	// What was done for each word: null for a start, or when a jump ran and whether it had to load.
	const moves: ({ at: number; load: boolean } | null)[][] = [];

	function look(now: number): void {
		if (!held) return;
		const clock = now + LISTENER_AHEAD;
		const place = placeOf(held, listed, clock);
		if (me.state === 'playing' && me.song === place.song && !place.over) {
			aim.seen(place.at - me.at);
		}
		const loadedTo =
			buffer.from + (speed === Infinity ? length : ((now - buffer.since) / 1000) * speed);
		const here: Here = {
			...me,
			left: me.song ? length - me.at : 0,
			converted,
			loaded: !converted && me.song === place.song && place.at >= buffer.from && place.at < loadedTo
		};
		const move: Move | null = follow(place, here, {
			before: place.song > 1 ? place.song - 1 : null,
			after: place.song < songs ? place.song + 1 : null,
			fade,
			tries,
			cost: aim.cost(converted),
			now: clock
		});
		if (!move) return;
		if (move.do === 'wait') {
			tries = { ...tries, waits: tries.waits + 1 };
			lookAt = now + SETTLED_S * 1000;
			return;
		}
		if (move.do === 'ask') {
			tries = { ...tries, asked: true };
			count.questions++;
			const answer = { ...line! };
			const number = words;
			post.push({ at: now + up + down, run: () => hear(answer, number, now + up + down) });
			return;
		}
		me.song = move.song;
		me.at = Math.min(move.at, length - 0.1);
		if (move.do === 'hold') {
			me.state = 'paused';
			return;
		}
		const jumps = move.do === 'jump';
		(moves[last] ??= []).push(jumps ? { at: now, load: move.by === 'load' } : null);
		count[jumps ? 'jumps' : 'starts']++;
		tries = { ...tries, moves: tries.moves + 1 };
		if (jumps) tries = { ...tries, jumpedAt: clock };
		aim.moved(move.by, move.at - place.at);
		me.state = 'stalled';
		me.soundsAt = now + { start, load, jump }[move.by] * 1000;
		if (move.by !== 'jump') buffer = { from: speed === Infinity ? 0 : me.at, since: me.soundsAt };
		lookAt = me.soundsAt + SETTLED_S * 1000;
	}

	function hear(next: Spoken, number: number, now: number): void {
		if (number !== last) {
			tries = UNTRIED;
			aim.forget();
		}
		held = next;
		last = number;
		look(now);
	}

	for (let now = 0; now < (songs * length + 60) * 1000; now += STEP) {
		for (const { run } of post.filter((one) => one.at <= now)) run();
		post.splice(0, post.length, ...post.filter((one) => one.at > now));

		for (const [at, spot] of scrubs) if (now === at * 1000) host.at = spot;
		if (host.state === 'playing') {
			host.at += STEP / 1000;
			const isLast = host.song === songs;
			if (host.at >= length - (isLast ? 0 : fade)) {
				if (isLast) host.state = 'ended';
				else [host.song, host.at] = [host.song + 1, 0];
			}
		}
		// The player tells its spot about four times a second.
		const told = now % 250 === 0;
		const word: Word | null = told ? wordDue({ ...host, since: 0, fade: FADE }, said, now) : null;
		if (word) {
			said = word;
			const number = ++words;
			const next = {
				player: 'page',
				song_id: word.song,
				position_ms: word.at * 1000,
				at_ms: now + HOST_AHEAD,
				is_playing: word.playing
			};
			post.push({ at: now + up, run: () => (line = next) });
			if (number === 1 || !deaf) {
				const then = now + up + down;
				post.push({ at: then, run: () => hear(next, number, then) });
			}
		}

		if (me.state === 'stalled' && now >= me.soundsAt) me.state = 'playing';
		if (me.state === 'playing') {
			me.at += STEP / 1000;
			// Its list ends one song after the line's.
			const isLast = me.song === songs || me.song! > held!.song_id;
			if (me.at >= length - (isLast ? 0 : fade)) {
				if (isLast) [me.state, me.at] = ['ended', length];
				else {
					// The next one was loaded ahead, from where it is to begin.
					[me.song, me.at] = [me.song! + 1, converted ? aim.passes() - later : 0];
					lookAt = now + SETTLED_S * 1000;
				}
			}
			if (now >= lookAt) {
				lookAt = now + 5000;
				look(now);
			}
		}
		if (now <= 3000 || host.state !== 'playing') continue;
		// A song's difference is nothing: one of them may be at the join already.
		const apart = (host.song - me.song!) * (length - fade) + host.at - me.at;
		const close = (converted ? 2 : 0.25) + 0.045;
		if (me.state !== 'playing' || Math.abs(apart) > close) count.off += STEP / 1000;
		if (now > 60_000) worst = Math.max(worst, Math.abs(apart));
	}
	count.off = Math.round(count.off * 10) / 10;
	return { count, moves, worst };
}

describe('an evening of listening along', () => {
	// The budget it must hold: starts and jumps, questions, and seconds out of step. Ten songs
	// of 200 s, unless told.
	it.each<[string, Evening, [starts: number, jumps: number, questions: number, off: number]]>([
		['plain', {}, [1, 1, 0, 0]],
		['a crossfade of 6 s', { fade: 6 }, [1, 1, 0, 0]],
		['a network of 0.7 s', { up: 400, down: 300 }, [1, 1, 0, 0]],
		['songs listed 2 s short', { listed: 198 }, [1, 1, 0, 0]],
		['songs listed 2 s long', { listed: 202 }, [1, 1, 0, 0]],
		['songs listed 20 s short', { listed: 180 }, [1, 1, 0, 0]],
		['the event stream is dead', { deaf: true }, [1, 1, 9, 0]],
		[
			'the host jumps six times in an hour long mix',
			{
				songs: 1,
				length: 3600,
				scrubs: [
					[300, 900],
					[600, 100],
					[900, 2000],
					[1200, 1500],
					[1500, 3000],
					[1800, 200]
				]
			},
			[1, 7, 0, 0.6]
		],
		[
			'converted here, a start takes 2.5 s',
			{ converted: true, start: 2.5, load: 1 },
			[1, 1, 0, 1.6]
		],
		['the same, and beginning anew too', { converted: true, start: 2.5 }, [1, 2, 0, 16.6]],
		['starts and jumps take 5 s here', { start: 5, jump: 5 }, [1, 2, 0, 14.1]],
		// The first start takes far longer than going to another spot does. It waits until the sound
		// it wants is loaded, rather than go past it.
		['a slow line', { up: 400, down: 300, start: 4, load: 1, speed: 4 }, [1, 1, 0, 3.7]]
	])('%s', (_, night, [starts, jumps, questions, off]) => {
		const { count, moves } = evening(night);
		expect(count).toEqual({ starts, jumps, questions, off });
		for (const each of moves.filter(Boolean)) {
			expect(each.length).toBeLessThanOrEqual(3);
			const jumped = each.filter((one): one is { at: number; load: boolean } => one !== null);
			const apart = jumped.slice(1).flatMap((one, i) => (one.load ? [one.at - jumped[i].at] : []));
			expect(Math.min(10_000, ...apart)).toBe(10_000);
		}
	});

	it('does not fall further behind with each converted song', () => {
		const night = { converted: true, start: 0.4, later: 0.1, songs: 20 };
		const { count, worst } = evening(night);
		expect([count.starts, count.jumps]).toEqual([1, 0]);
		expect(worst).toBeLessThan(0.5);
	});
});
