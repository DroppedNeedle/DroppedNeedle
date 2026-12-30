import { describe, expect, it, vi } from 'vitest';

const hoisted = vi.hoisted(() => {
	const listeners = new Map<string, Set<EventListener>>();
	const resumeAudioEngine = vi.fn(async () => undefined);
	const audio = {
		src: '',
		volume: 1,
		currentTime: 0,
		duration: 180,
		ended: false,
		paused: true,
		error: null as MediaError | null,
		play: vi.fn(() => Promise.resolve()),
		pause: vi.fn(),
		load: vi.fn(),
		removeAttribute: vi.fn((attr: string) => {
			if (attr === 'src') audio.src = '';
		}),
		addEventListener: vi.fn((event: string, handler: EventListener) => {
			const set = listeners.get(event) ?? new Set<EventListener>();
			set.add(handler);
			listeners.set(event, set);
		}),
		removeEventListener: vi.fn((event: string, handler: EventListener) => {
			listeners.get(event)?.delete(handler);
		})
	};

	const dispatch = (event: string): void => {
		for (const handler of listeners.get(event) ?? []) {
			handler(new Event(event));
		}
	};

	const reset = (): void => {
		listeners.clear();
		audio.src = '';
		audio.volume = 1;
		audio.currentTime = 0;
		audio.duration = 180;
		audio.ended = false;
		audio.paused = true;
		audio.error = null;
		audio.play.mockReset();
		audio.play.mockImplementation(() => Promise.resolve());
		audio.pause.mockReset();
		audio.load.mockReset();
		audio.removeAttribute.mockClear();
		audio.addEventListener.mockClear();
		audio.removeEventListener.mockClear();
		resumeAudioEngine.mockReset();
		resumeAudioEngine.mockResolvedValue(undefined);
	};

	return { audio, dispatch, reset, resumeAudioEngine };
});

vi.mock('./audioElement', async (importActual) => ({
	...(await importActual<typeof import('./audioElement')>()),
	resumeAudioEngine: hoisted.resumeAudioEngine,
	tryGetAudioEngine: () => null
}));

import { NativeAudioSource } from './NativeAudioSource';
import type { DeckLease } from './audioElement';

const deck: DeckLease = {
	element: hoisted.audio as unknown as HTMLAudioElement,
	deck: 0,
	held: () => true,
	played: () => {},
	release: () => {}
};

function fresh(): void {
	hoisted.reset();
	vi.useRealTimers();
}

describe('NativeAudioSource', () => {
	it('loads on canplay, and fails on a timeout, a blocked autoplay or a media error, then plays after a seek', async () => {
		{
			// Loads successfully on canplay.
			fresh();
			const source = new NativeAudioSource('local', { deck, url: '/audio.mp3', seekable: true });
			const loadPromise = source.load();

			expect(hoisted.audio.src).toBe('/audio.mp3');
			hoisted.dispatch('canplay');

			await expect(loadPromise).resolves.toBeUndefined();
		}

		{
			// Fails load when timeout is reached, with what the server says about it.
			fresh();
			vi.useFakeTimers();
			const whyRefused = vi.fn(async () => 'unreachable' as const);
			const source = new NativeAudioSource('local', {
				deck,
				url: '/timeout.mp3',
				seekable: true,
				whyRefused
			});
			const onError = vi.fn();
			source.onError(onError);
			const loadPromise = source.load();

			vi.advanceTimersByTime(15_000);

			await expect(loadPromise).rejects.toThrow('load timed out');
			expect(whyRefused.mock.calls).toEqual([['/timeout.mp3']]);
			expect(onError.mock.calls).toEqual([[{ code: 'STREAM_REFUSED', message: 'unreachable' }]]);
		}

		{
			// Reports autoplay blocked when play promise rejects.
			fresh();
			const source = new NativeAudioSource('local', { deck, url: '/blocked.mp3', seekable: true });
			const onError = vi.fn();
			source.onError(onError);

			hoisted.audio.play.mockImplementationOnce(() =>
				Promise.reject(new DOMException('blocked', 'NotAllowedError'))
			);
			source.play();
			await Promise.resolve();
			await Promise.resolve();

			expect(onError).toHaveBeenCalledWith(expect.objectContaining({ code: 'AUTOPLAY_BLOCKED' }));
		}

		{
			// Rejects load promise on media error event. The play() the browser rejects in
			// the same moment adds no failure of its own while the server is asked.
			fresh();
			let answer: (why: null) => void = () => {};
			const source = new NativeAudioSource('local', {
				deck,
				url: '/bad.mp3',
				seekable: true,
				whyRefused: () => new Promise<null>((resolve) => (answer = resolve))
			});
			const onError = vi.fn();
			source.onError(onError);
			hoisted.audio.play.mockImplementationOnce(() =>
				Promise.reject(new DOMException('no source', 'NotSupportedError'))
			);

			const loadPromise = source.load();
			const states: string[] = [];
			source.onStateChange((s) => states.push(s));
			hoisted.audio.error = { code: 4 } as MediaError;
			hoisted.dispatch('error');
			// Chromium says it paused as well, though nobody paused it.
			hoisted.dispatch('pause');
			expect(states).toEqual(['error']);
			source.play();
			await Promise.resolve();
			await Promise.resolve();
			expect(onError).not.toHaveBeenCalled();

			answer(null);
			await expect(loadPromise).rejects.toThrow('MEDIA_ERR_SRC_NOT_SUPPORTED');
			expect(onError.mock.calls).toEqual([[expect.objectContaining({ code: 'UNPLAYABLE' })]]);
		}

		{
			// Transitions from buffering back to playing after seek via playing event.
			fresh();
			const source = new NativeAudioSource('local', { deck, url: '/seek.mp3', seekable: true });
			const states: string[] = [];
			source.onStateChange((s) => states.push(s));

			const loadPromise = source.load();
			hoisted.dispatch('canplay');
			await loadPromise;

			// Asked to play is not playing: a file that cannot decode gets this far.
			hoisted.dispatch('play');
			expect(states).not.toContain('playing');

			hoisted.dispatch('playing');
			expect(states).toContain('playing');

			hoisted.dispatch('waiting');
			expect(states.at(-1)).toBe('buffering');

			hoisted.dispatch('playing');
			expect(states.at(-1)).toBe('playing');
		}

		{
			// A conversion is asked for at its spot, never at the very end, and counts from there.
			fresh();
			const convert = async (duration: number, start: number) => {
				const urlAt = (seconds: number) => `/pipe?start_seconds=${seconds}`;
				const source = new NativeAudioSource('local', {
					deck,
					url: '/pipe',
					seekable: true,
					transcode: { duration, start, urlAt }
				});
				const loadPromise = source.load();
				hoisted.dispatch('canplay');
				await loadPromise;
				return source;
			};
			await convert(200, 250);
			expect(hoisted.audio.src).toBe('/pipe?start_seconds=199');
			expect((await convert(200, 95)).getCurrentTime()).toBe(95);

			// With no known length, the element's own is what is left of the song.
			hoisted.audio.duration = 60;
			expect((await convert(0, 95)).getDuration()).toBe(155);
		}
	});

	it('claims a playback audio session when a song starts', async () => {
		fresh();
		const audioSession = { type: 'auto' };
		vi.stubGlobal('navigator', { audioSession });
		const source = new NativeAudioSource('local', { deck, url: '/a.mp3', seekable: true });
		expect(audioSession.type).toBe('auto');
		source.play();
		await Promise.resolve();
		expect(audioSession.type).toBe('playback');
		vi.unstubAllGlobals();
	});

	it('never counts a paused deck as stalled, or one whose sound came back', async () => {
		fresh();
		vi.useFakeTimers();
		let answer: (why: 'unreachable') => void = () => {};
		const source = new NativeAudioSource('local', {
			deck,
			url: '/a.mp3',
			seekable: true,
			whyRefused: () => new Promise((resolve) => (answer = resolve))
		});
		const onError = vi.fn();
		source.onError(onError);
		const loadPromise = source.load();
		hoisted.dispatch('canplay');
		await loadPromise;
		source.play();
		hoisted.audio.paused = false;
		hoisted.dispatch('playing');

		// Paused while waiting for data, then iOS stops fetching the paused stream.
		hoisted.dispatch('waiting');
		hoisted.audio.paused = true;
		hoisted.dispatch('pause');
		hoisted.dispatch('stalled');
		vi.advanceTimersByTime(60_000);

		expect(onError).not.toHaveBeenCalled();
		expect(hoisted.audio.play).toHaveBeenCalledTimes(1);

		// Playing again and starved of data for 15 seconds is a stall, unless the sound
		// comes back while the server is asked why.
		const stall = async () => {
			hoisted.dispatch('playing');
			hoisted.dispatch('waiting');
			await vi.advanceTimersByTimeAsync(15_000);
		};
		hoisted.audio.paused = false;
		await stall();
		hoisted.dispatch('playing');
		answer('unreachable');
		await vi.advanceTimersByTimeAsync(0);
		expect(onError).not.toHaveBeenCalled();

		await stall();
		answer('unreachable');
		await vi.advanceTimersByTimeAsync(0);
		expect(onError.mock.calls).toEqual([[{ code: 'STREAM_REFUSED', message: 'unreachable' }]]);
		vi.useRealTimers();
	});

	it('destroy cancels load timeout, settles pending load, and clears src via removeAttribute', async () => {
		fresh();
		vi.useFakeTimers();
		const release = vi.fn();
		const srcSets: string[] = [];
		let currentSrc = '';
		const trackedAudio = {
			...hoisted.audio,
			get src() {
				return currentSrc;
			},
			set src(v: string) {
				srcSets.push(v);
				currentSrc = v;
			},
			removeAttribute: vi.fn((attr: string) => {
				if (attr === 'src') currentSrc = '';
			}),
			load: vi.fn()
		};
		const trackedDeck: DeckLease = {
			element: trackedAudio as unknown as HTMLAudioElement,
			deck: 0,
			held: () => true,
			played: () => {},
			release
		};

		const source = new NativeAudioSource('local', {
			deck: trackedDeck,
			url: '/slow.mp3',
			seekable: true
		});
		const onError = vi.fn();
		source.onError(onError);
		const loadPromise = source.load();

		// Destroy while load is still pending: settles loadPromise cleanly without assigning src = ''.
		let settled = false;
		void loadPromise.then(() => {
			settled = true;
		});
		source.destroy();
		await Promise.resolve();
		await Promise.resolve();

		expect(settled).toBe(true);
		expect(trackedAudio.removeAttribute).toHaveBeenCalledWith('src');
		expect(trackedAudio.load).toHaveBeenCalledTimes(2);
		expect(srcSets).toEqual(['/slow.mp3']);
		expect(release).toHaveBeenCalledTimes(1);

		// Advancing past the 15s load timeout must never fire an error or clear the recycled deck.
		trackedAudio.removeAttribute.mockClear();
		vi.advanceTimersByTime(20_000);
		expect(onError).not.toHaveBeenCalled();
		expect(trackedAudio.removeAttribute).not.toHaveBeenCalled();
		expect(srcSets).toEqual(['/slow.mp3']);
		vi.useRealTimers();
	});

	it('clears audio element via removeAttribute rather than src = empty string on load timeout', async () => {
		fresh();
		vi.useFakeTimers();
		const srcSets: string[] = [];
		let currentSrc = '';
		const trackedAudio = {
			...hoisted.audio,
			get src() {
				return currentSrc;
			},
			set src(v: string) {
				srcSets.push(v);
				currentSrc = v;
			},
			removeAttribute: vi.fn((attr: string) => {
				if (attr === 'src') currentSrc = '';
			}),
			load: vi.fn()
		};
		const trackedDeck: DeckLease = {
			element: trackedAudio as unknown as HTMLAudioElement,
			deck: 0,
			held: () => true,
			played: () => {},
			release: vi.fn()
		};
		const source = new NativeAudioSource('local', {
			deck: trackedDeck,
			url: '/hang.mp3',
			seekable: true
		});
		const loadPromise = source.load();
		vi.advanceTimersByTime(15_000);
		await expect(loadPromise).rejects.toThrow('load timed out');
		expect(trackedAudio.removeAttribute).toHaveBeenCalledWith('src');
		expect(srcSets).toEqual(['/hang.mp3']);
		vi.useRealTimers();
	});
});
