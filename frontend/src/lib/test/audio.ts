import { setAudioDecks } from '$lib/features/player/playback/audioElement';

const MEDIA_ERR_NETWORK = 2;
const MEDIA_ERR_SRC_NOT_SUPPORTED = 4;

/** How long every song is, in seconds. */
const LENGTH = 200;

/** What `error.code` a load of `url` ends with, or null when it plays. */
export type LoadResult = (url: string) => number | null;

/** A LoadResult for an element that plays only what `plays` says. */
export const playsOnly =
	(plays: (url: string) => boolean): LoadResult =>
	(url) =>
		plays(url) ? null : MEDIA_ERR_SRC_NOT_SUPPORTED;

export interface FakeDeck {
	element: HTMLAudioElement;
	/** What it was asked to play, in order. */
	plays: string[];
	playing(): boolean;
	/** Moves the play head and says so, as the element does a few times a second. */
	at(seconds: number): void;
	/** The song plays to its end. */
	end(): void;
	/** The connection breaks. */
	fail(): void;
}

type Play = { resolve(): void; reject(reason: DOMException): void };

/**
 * One deck, with what the player hears of it as Chromium tells it for an
 * element that is in the page (one that is not stays quiet about a failure):
 * a load that fails fires `error`, rejects the play() waiting on it, and, when
 * it was asked to play, goes back to 0:00 and fires `pause`, though nobody
 * paused it. All of that comes before any server could answer a question.
 * A song that ends fires `pause` first as well; from then on a pause() says
 * nothing, and a play() starts it over. A conversion has no length.
 * `loads` gets every address asked for.
 */
export function fakeDeck(result: LoadResult = () => null, loads: string[] = []): FakeDeck {
	const element = new Audio();
	const plays: string[] = [];
	let src = '';
	let addressed = false;
	let error: { code: number } | null = null;
	let time = 0;
	let paused = true;
	let ended = false;
	let ready = false;
	let load = 0;
	let waiting: Play[] = [];
	const settle = (each: (play: Play) => void) => {
		const asked = waiting;
		waiting = [];
		asked.forEach(each);
	};
	const abort = (why: string) => settle((play) => play.reject(new DOMException(why, 'AbortError')));
	const fire = (...events: string[]) =>
		events.forEach((event) => element.dispatchEvent(new Event(event)));
	const length = () => (!ready ? NaN : src.includes('format=') ? Infinity : LENGTH);
	Object.defineProperty(element, 'src', {
		get: () => src,
		set(url: string) {
			src = url;
			addressed = true;
		}
	});
	element.removeAttribute = (name) => {
		if (name !== 'src') return;
		src = '';
		addressed = false;
	};
	Object.defineProperty(element, 'error', { get: () => error });
	Object.defineProperty(element, 'paused', { get: () => paused });
	Object.defineProperty(element, 'ended', { get: () => ended });
	Object.defineProperty(element, 'duration', { get: length });
	Object.defineProperty(element, 'readyState', { get: () => (ready ? 4 : 0) });
	Object.defineProperty(element, 'buffered', {
		get: () => ({ length: ready ? 1 : 0, start: () => 0, end: () => LENGTH })
	});
	Object.defineProperty(element, 'currentTime', {
		get: () => time,
		set(seconds: number) {
			time = seconds;
			ended = false;
		}
	});

	function fail(code: number): void {
		const asked = !paused;
		error = { code };
		time = 0;
		paused = true;
		fire('error');
		settle((play) => play.reject(new DOMException('no source', 'NotSupportedError')));
		if (asked) fire('timeupdate', 'pause');
	}

	element.load = () => {
		const mine = ++load;
		error = null;
		time = 0;
		paused = true;
		ended = false;
		ready = false;
		abort('a new load');
		// With no address at all there is nothing to load, and nothing fails.
		if (!addressed) return;
		if (src) loads.push(src);
		// A deck let go is given an empty address, which fails as well.
		const code = src ? result(src) : MEDIA_ERR_SRC_NOT_SUPPORTED;
		setTimeout(() => {
			if (load !== mine) return;
			if (code !== null) return fail(code);
			ready = true;
			fire('canplay');
			if (paused) return;
			settle((play) => play.resolve());
			fire('playing');
		}, 1);
	};
	element.play = () => {
		plays.push(src);
		if (error) return Promise.reject(new DOMException('no source', 'NotSupportedError'));
		if (ended) element.currentTime = 0;
		if (paused) {
			paused = false;
			fire('play');
			if (!ready) fire('waiting');
			else setTimeout(() => !paused && fire('playing'), 1);
		}
		if (ready) return Promise.resolve();
		return new Promise((resolve, reject) => waiting.push({ resolve, reject }));
	};
	element.pause = () => {
		if (paused) return;
		paused = true;
		abort('paused');
		fire('timeupdate', 'pause');
	};
	return {
		element,
		plays,
		playing: () => !paused && src !== '',
		at(seconds) {
			time = seconds;
			fire('timeupdate');
		},
		end() {
			time = LENGTH;
			paused = true;
			ended = true;
			fire('timeupdate', 'pause', 'ended');
		},
		fail: () => fail(MEDIA_ERR_NETWORK)
	};
}

/**
 * Mounts both decks, whose loads end as `result` says. `element` is the one a
 * first song plays on; `loads` lists every address asked for, on either.
 */
export function fakeAudio(result: LoadResult): { element: HTMLAudioElement; loads: string[] } {
	const loads: string[] = [];
	const decks = [fakeDeck(result, loads).element, fakeDeck(result, loads).element];
	setAudioDecks(decks);
	return { element: decks[0], loads };
}
