import { setAudioDecks } from '$lib/features/player/playback/audioElement';

const MEDIA_ERR_SRC_NOT_SUPPORTED = 4;

/** What `error.code` a load of `url` ends with, or null when it plays. */
export type LoadResult = (url: string) => number | null;

/** A LoadResult for an element that plays only what `plays` says. */
export const playsOnly =
	(plays: (url: string) => boolean): LoadResult =>
	(url) =>
		plays(url) ? null : MEDIA_ERR_SRC_NOT_SUPPORTED;

type Play = { resolve(): void; reject(reason: DOMException): void };

/**
 * One deck, with what the player hears of it as Chromium tells it for an
 * element that is in the page (one that is not stays quiet about a failure):
 * a load that fails fires `error`, rejects the play() waiting on it, and, when
 * it was asked to play, goes back to 0:00 and fires `pause`, though nobody
 * paused it. All of that comes before any server could answer a question.
 */
function fakeDeck(result: LoadResult, loads: string[]): HTMLAudioElement {
	const element = new Audio();
	let src = '';
	let error: { code: number } | null = null;
	let paused = true;
	let ready = false;
	let load = 0;
	let waiting: Play[] = [];
	const settle = (each: (play: Play) => void) => {
		const plays = waiting;
		waiting = [];
		plays.forEach(each);
	};
	const abort = (why: string) => settle((play) => play.reject(new DOMException(why, 'AbortError')));
	const fire = (...events: string[]) =>
		events.forEach((event) => element.dispatchEvent(new Event(event)));
	Object.defineProperty(element, 'src', { get: () => src, set: (url: string) => (src = url) });
	Object.defineProperty(element, 'error', { get: () => error });
	Object.defineProperty(element, 'paused', { get: () => paused });

	function fail(code: number): void {
		const asked = !paused;
		error = { code };
		paused = true;
		fire('error');
		settle((play) => play.reject(new DOMException('no source', 'NotSupportedError')));
		if (asked) fire('timeupdate', 'pause');
	}

	element.load = () => {
		const mine = ++load;
		error = null;
		paused = true;
		ready = false;
		abort('a new load');
		if (src) loads.push(src);
		// A deck let go is given no address, which fails as well.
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
		if (error) return Promise.reject(new DOMException('no source', 'NotSupportedError'));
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
	return element;
}

/**
 * Mounts both decks, whose loads end as `result` says. `element` is the one a
 * first song plays on; `loads` lists every address asked for, on either.
 */
export function fakeAudio(result: LoadResult): { element: HTMLAudioElement; loads: string[] } {
	const loads: string[] = [];
	const decks = [fakeDeck(result, loads), fakeDeck(result, loads)];
	setAudioDecks(decks);
	return { element: decks[0], loads };
}
