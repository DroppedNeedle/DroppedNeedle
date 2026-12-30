import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';

function createMockParam(initial = 0) {
	return {
		value: initial,
		cancelScheduledValues: vi.fn(),
		setValueAtTime: vi.fn(),
		linearRampToValueAtTime: vi.fn()
	};
}

function createMockFilter() {
	return {
		type: '' as string,
		frequency: createMockParam(0),
		Q: createMockParam(0),
		gain: createMockParam(0),
		connect: vi.fn(),
		disconnect: vi.fn()
	};
}

function createMockSource() {
	return {
		connect: vi.fn(),
		disconnect: vi.fn()
	};
}

function createMockGain() {
	return {
		channelCount: 2,
		channelCountMode: 'max' as string,
		channelInterpretation: 'speakers' as string,
		gain: createMockParam(1),
		connect: vi.fn(),
		disconnect: vi.fn()
	};
}

function createMockNode() {
	return {
		connect: vi.fn(),
		disconnect: vi.fn()
	};
}

function createMockAnalyser() {
	return {
		fftSize: 0,
		frequencyBinCount: 64,
		smoothingTimeConstant: 0,
		connect: vi.fn(),
		disconnect: vi.fn(),
		getByteFrequencyData: vi.fn(),
		getFloatTimeDomainData: vi.fn((buf: Float32Array) => {
			buf.fill(0.5);
		})
	};
}

function createMockContext(
	mockSource: ReturnType<typeof createMockSource>,
	mockFilterFactory: () => ReturnType<typeof createMockFilter>,
	mockAnalyserFactory: () => ReturnType<typeof createMockAnalyser>,
	mockGainFactory: () => ReturnType<typeof createMockGain>
) {
	return {
		state: 'suspended' as AudioContextState,
		sampleRate: 48000,
		currentTime: 0,
		destination: {},
		addEventListener: vi.fn(),
		createMediaElementSource: vi.fn(() => mockSource),
		createGain: vi.fn(mockGainFactory),
		createBiquadFilter: vi.fn(mockFilterFactory),
		createIIRFilter: vi.fn(() => createMockNode()),
		createChannelSplitter: vi.fn(() => createMockNode()),
		createChannelMerger: vi.fn(() => createMockNode()),
		createAnalyser: vi.fn(mockAnalyserFactory),
		resume: vi.fn(() => Promise.resolve()),
		close: vi.fn(() => Promise.resolve())
	};
}

vi.stubGlobal('AudioContext', vi.fn());

import { AudioEngine, claimPlaybackSession } from './audioEngine';
import { AutoEqStage } from './autoEqStage';
import { Bs2bStage } from './bs2b';
import { setAudioDecks } from './audioElement';

describe('AudioEngine', () => {
	let engine: AudioEngine;
	let mockSource: ReturnType<typeof createMockSource>;
	let mockFilters: ReturnType<typeof createMockFilter>[];
	let mockAnalysers: ReturnType<typeof createMockAnalyser>[];
	let mockGains: ReturnType<typeof createMockGain>[];
	let mockCtx: ReturnType<typeof createMockContext>;
	const mockAudio = { src: '' } as unknown as HTMLAudioElement;

	beforeEach(() => {
		vi.clearAllMocks();
		vi.stubGlobal('navigator', {});
		engine = new AudioEngine();
		mockSource = createMockSource();
		mockFilters = [];
		mockAnalysers = [];
		mockGains = [];

		const filterFactory = () => {
			const f = createMockFilter();
			mockFilters.push(f);
			return f;
		};

		const gainFactory = () => {
			const g = createMockGain();
			mockGains.push(g);
			return g;
		};

		const analyserFactory = () => {
			const a = createMockAnalyser();
			mockAnalysers.push(a);
			return a;
		};

		mockCtx = createMockContext(mockSource, filterFactory, analyserFactory, gainFactory);
		vi.mocked(AudioContext).mockImplementation(function () {
			return mockCtx as unknown as AudioContext;
		});
	});

	afterEach(() => {
		vi.useRealTimers();
	});

	describe('connect', () => {
		it('wires decks -> deckBus -> 10-band EQ -> masterOut -> destination with lazy AutoEQ & BS2B slots, rebuilding for others', () => {
			engine.connect([mockAudio]);

			expect(mockCtx.createMediaElementSource).toHaveBeenCalledWith(mockAudio);
			// Zero idle AutoEQ biquads until AutoEQ is enabled; 10 graphic EQ filters created.
			expect(mockCtx.createBiquadFilter).toHaveBeenCalledTimes(10);
			expect(mockFilters).toHaveLength(10);
			expect(mockFilters[8].connect).toHaveBeenCalledWith(mockFilters[9]);
			// Master out taps analyser BEFORE post-meter volumeGain -> destination
			// (deckBus=0, dspWetIn=1, dspDryBypass=2, autoEqOut=3, bs2bIn=4, masterOut=5, volumeGain=6)
			const masterOut = mockGains[5];
			const volumeGain = mockGains[6];
			expect(masterOut.connect).toHaveBeenCalledWith(mockAnalysers[0]);
			expect(masterOut.connect).toHaveBeenCalledWith(volumeGain);
			expect(volumeGain.connect).toHaveBeenCalledWith(mockCtx.destination);
			expect(engine.sampleRate).toBe(48000);
			expect(engine.supportsCrossfeed).toBe(true);

			// Enabling AutoEQ lazily installs exact RBJ IIRFilterNode for shelf bands + biquads for peaking.
			engine.setAutoEq(
				{
					enabled: true,
					preampDb: -6.1,
					filters: [
						{ type: 'lowshelf', frequency: 105, gain: 6.4, q: 0.7 },
						{ type: 'peaking', frequency: 1200, gain: -2.0, q: 1.8 }
					]
				},
				AutoEqStage
			);
			expect(mockCtx.createIIRFilter).toHaveBeenCalledTimes(1);
			expect(mockCtx.createBiquadFilter).toHaveBeenCalledTimes(11);

			engine.connect([{ src: 'other' } as unknown as HTMLAudioElement]);

			expect(mockSource.disconnect).toHaveBeenCalled();
			expect(AudioContext).toHaveBeenCalledTimes(2);
		});
	});

	describe('stereo meter refcounted tap', () => {
		it('connects dual L/R analysers only while acquired and returns RMS + peak levels', () => {
			engine.connect([mockAudio]);
			expect(engine.getStereoLevels()).toBeNull();
			expect(mockCtx.createChannelSplitter).not.toHaveBeenCalled();

			const release1 = engine.acquireStereoMeter();
			const release2 = engine.acquireStereoMeter();
			expect(mockCtx.createChannelSplitter).toHaveBeenCalledTimes(1);
			expect(mockCtx.createAnalyser).toHaveBeenCalledTimes(3); // 1 spectrum + 2 stereo

			const levels = engine.getStereoLevels();
			expect(levels).not.toBeNull();
			expect(levels!.leftPeak).toBeCloseTo(0.5, 5);
			expect(levels!.leftRmsDb).toBeCloseTo(20 * Math.log10(0.5), 4);

			release1();
			expect(engine.getStereoLevels()).not.toBeNull();
			release2();
			expect(engine.getStereoLevels()).toBeNull();
		});
	});

	describe('BS2B crossfeed and mono bypass', () => {
		it('creates 4 IIRFilterNodes when enabled and disconnects wet slot on mono bypass', () => {
			engine.connect([mockAudio]);
			expect(mockCtx.createIIRFilter).not.toHaveBeenCalled();

			engine.setCrossfeed('default', Bs2bStage);
			expect(mockCtx.createIIRFilter).toHaveBeenCalledTimes(4);

			engine.setMonoBypass(true);
			// Since context is suspended, wet slot is disconnected synchronously; re-enabling stereo recreates it.
			engine.setMonoBypass(false);
			expect(mockCtx.createIIRFilter).toHaveBeenCalledTimes(8);
		});

		it('ramps dry/wet linearly over 30 ms, retires outgoing wet slots after 50 ms, and cancels pending retire timers on destroy', () => {
			vi.useFakeTimers();
			mockCtx.state = 'running';
			engine.connect([mockAudio]);

			const gainsBeforeBs2b = mockGains.length;
			engine.setCrossfeed('default', Bs2bStage);
			// Bs2bStage allocates: input (+0), dryGain (+1), output (+2), wetSlot1.wetGain (+3).
			const dryGain = mockGains[gainsBeforeBs2b + 1];
			const wetGain1 = mockGains[gainsBeforeBs2b + 3];

			expect(dryGain.gain.linearRampToValueAtTime).toHaveBeenCalledWith(0, 0.03);
			expect(wetGain1.gain.linearRampToValueAtTime).toHaveBeenCalledWith(1, 0.03);

			// Rapid preset switches: default -> cmoy -> jmeier
			engine.setCrossfeed('cmoy', Bs2bStage);
			const wetGain2 = mockGains[gainsBeforeBs2b + 4];
			engine.setCrossfeed('jmeier', Bs2bStage);
			const wetGain3 = mockGains[gainsBeforeBs2b + 5];

			expect(wetGain1.gain.linearRampToValueAtTime).toHaveBeenCalledWith(0, 0.03);
			expect(wetGain2.gain.linearRampToValueAtTime).toHaveBeenCalledWith(0, 0.03);
			expect(wetGain3.gain.linearRampToValueAtTime).toHaveBeenCalledWith(1, 0.03);
			// Outgoing slots stay connected until the 50 ms retire timer fires.
			expect(wetGain1.disconnect).not.toHaveBeenCalled();
			expect(wetGain2.disconnect).not.toHaveBeenCalled();

			vi.advanceTimersByTime(50);
			expect(wetGain1.disconnect).toHaveBeenCalledTimes(1);
			expect(wetGain2.disconnect).toHaveBeenCalledTimes(1);
			expect(wetGain3.disconnect).not.toHaveBeenCalled();

			// Turning off schedules a 50 ms retire timer; destroy() must cancel it and disconnect once.
			engine.setCrossfeed('off', Bs2bStage);
			expect(dryGain.gain.linearRampToValueAtTime).toHaveBeenCalledWith(1, 0.03);
			expect(wetGain3.gain.linearRampToValueAtTime).toHaveBeenCalledWith(0, 0.03);
			expect(wetGain3.disconnect).not.toHaveBeenCalled();

			engine.destroy();
			expect(wetGain3.disconnect).toHaveBeenCalledTimes(1);
			vi.advanceTimersByTime(100);
			expect(wetGain3.disconnect).toHaveBeenCalledTimes(1);
		});

		it('is a safe no-op when the browser lacks createIIRFilter', () => {
			const noIirCtx = mockCtx as Partial<typeof mockCtx>;
			delete noIirCtx.createIIRFilter;
			engine.connect([mockAudio]);

			expect(engine.supportsCrossfeed).toBe(false);
			expect(() => engine.setCrossfeed('default', Bs2bStage)).not.toThrow();
			expect(mockCtx.createChannelSplitter).not.toHaveBeenCalled();
			expect(mockCtx.createChannelMerger).not.toHaveBeenCalled();
		});
	});

	describe('AutoEQ double-buffered wet slot crossfade', () => {
		it('crossfades wet slots directly without spiking dryGain, retires outgoing slots after 50 ms, and uses IIRFilterNode for shelf Q', () => {
			vi.useFakeTimers();
			mockCtx.state = 'running';
			engine.connect([mockAudio]);

			const gainsBeforeAutoEq = mockGains.length;

			engine.setAutoEq(
				{
					enabled: true,
					preampDb: -6,
					filters: [{ type: 'lowshelf', frequency: 105, gain: 6, q: 0.7 }]
				},
				AutoEqStage
			);
			// AutoEqStage allocates: input (+0), dryGain (+1), output (+2), slot1.preamp (+3), slot1.wetGain (+4).
			const dryGain = mockGains[gainsBeforeAutoEq + 1];
			const wetGain1 = mockGains[gainsBeforeAutoEq + 4];

			expect(mockCtx.createIIRFilter).toHaveBeenCalledTimes(1);
			expect(dryGain.gain.linearRampToValueAtTime).toHaveBeenCalledWith(0, 0.025);
			expect(wetGain1.gain.linearRampToValueAtTime).toHaveBeenCalledWith(1, 0.025);

			dryGain.gain.linearRampToValueAtTime.mockClear();

			// Rapid swap A -> B -> C builds fresh wet slots and retires outgoing slots cleanly.
			engine.setAutoEq(
				{
					enabled: true,
					preampDb: -3,
					filters: [{ type: 'peaking', frequency: 2500, gain: -4, q: 2.1 }]
				},
				AutoEqStage
			);
			const wetGain2 = mockGains[gainsBeforeAutoEq + 6];
			engine.setAutoEq(
				{
					enabled: true,
					preampDb: -4.5,
					filters: [{ type: 'highshelf', frequency: 8000, gain: 3.5, q: 0.71 }]
				},
				AutoEqStage
			);
			const wetGain3 = mockGains[gainsBeforeAutoEq + 8];

			// Shelf C also used exact RBJ IIRFilterNode (2 total: lowshelf A + highshelf C).
			expect(mockCtx.createIIRFilter).toHaveBeenCalledTimes(2);
			// dryGain NEVER spiked back to 1.0 during active profile swaps.
			const dryTargets = dryGain.gain.linearRampToValueAtTime.mock.calls.map((c) => c[0]);
			expect(dryTargets.every((v) => v === 0)).toBe(true);

			// Outgoing slots ramp to 0 and disconnect after the 50 ms retire timer.
			expect(wetGain1.gain.linearRampToValueAtTime).toHaveBeenCalledWith(0, 0.025);
			expect(wetGain2.gain.linearRampToValueAtTime).toHaveBeenCalledWith(0, 0.025);
			expect(wetGain3.gain.linearRampToValueAtTime).toHaveBeenCalledWith(1, 0.025);
			expect(wetGain1.disconnect).not.toHaveBeenCalled();

			vi.advanceTimersByTime(50);
			expect(wetGain1.disconnect).toHaveBeenCalledTimes(1);
			expect(wetGain2.disconnect).toHaveBeenCalledTimes(1);
			expect(wetGain3.disconnect).not.toHaveBeenCalled();

			// Turning off ramps dryGain back to 1 and retires slot 3 cleanly.
			engine.setAutoEq({ enabled: false, preampDb: 0, filters: [] }, AutoEqStage);
			expect(dryGain.gain.linearRampToValueAtTime).toHaveBeenLastCalledWith(1, 0.025);
			engine.destroy();
			expect(wetGain3.disconnect).toHaveBeenCalledTimes(1);
		});
	});

	describe('stale statechange guard on rebuild', () => {
		it('ignores statechange events fired by a previous closed AudioContext', () => {
			const listeners: Array<() => void> = [];
			mockCtx.state = 'running';
			mockCtx.addEventListener.mockImplementation((event: string, cb: () => void) => {
				if (event === 'statechange') listeners.push(cb);
			});

			const emitted: Array<AudioContextState | null> = [];
			engine.onStateChange((state) => emitted.push(state));

			engine.connect([mockAudio]);
			const firstCtx = mockCtx;
			const firstListener = listeners[0];
			expect(firstListener).toBeDefined();

			// Rebuild with a second AudioContext.
			const secondCtx = createMockContext(
				createMockSource(),
				() => createMockFilter(),
				() => createMockAnalyser(),
				() => createMockGain()
			);
			secondCtx.state = 'running';
			vi.mocked(AudioContext).mockImplementationOnce(function () {
				return secondCtx as unknown as AudioContext;
			});

			engine.connect([{ src: 'deck-2' } as unknown as HTMLAudioElement]);
			emitted.length = 0;

			// Stale context emits suspended -> must be ignored.
			firstCtx.state = 'suspended';
			firstListener();
			expect(emitted).toEqual([]);
			expect(engine.state).toBe('running');
		});
	});

	describe('audio session', () => {
		it('claims a playback session where the browser has one', () => {
			expect.assertions(1);
			const audioSession = { type: 'auto' };
			vi.stubGlobal('navigator', { audioSession });
			claimPlaybackSession();
			expect(audioSession.type).toBe('playback');
		});

		it('sets nothing where the browser has none, or refuses the type', () => {
			expect.assertions(3);
			const nav = {};
			vi.stubGlobal('navigator', nav);
			expect(() => claimPlaybackSession()).not.toThrow();
			expect(nav).toEqual({});

			const refusing = {
				set type(_: string) {
					throw new DOMException('no page', 'InvalidStateError');
				}
			};
			vi.stubGlobal('navigator', { audioSession: refusing });
			expect(() => claimPlaybackSession()).not.toThrow();
		});

		it('is not claimed by building the engine, which happens at load', () => {
			expect.assertions(1);
			const audioSession = { type: 'auto' };
			vi.stubGlobal('navigator', { audioSession });
			engine.connect([mockAudio]);
			expect(audioSession.type).toBe('auto');
		});
	});

	describe('a deck that starts playing', () => {
		function deck(): HTMLAudioElement {
			return Object.assign(new EventTarget(), { src: '' }) as unknown as HTMLAudioElement;
		}

		it('wakes an interrupted engine once and leaves a running one alone', () => {
			expect.assertions(2);
			const a = deck();
			setAudioDecks([a, deck()]);

			mockCtx.state = 'interrupted' as AudioContextState;
			a.dispatchEvent(new Event('playing'));
			expect(mockCtx.resume).toHaveBeenCalledTimes(1);

			mockCtx.resume.mockClear();
			mockCtx.state = 'running';
			a.dispatchEvent(new Event('playing'));
			expect(mockCtx.resume).not.toHaveBeenCalled();
		});
	});

	describe('setBandGain', () => {
		it('clamps gain to [-12, 12]', () => {
			expect.assertions(2);
			engine.connect([mockAudio]);
			engine.setBandGain(0, 20);
			expect(mockFilters[0].gain.value).toBe(12);

			engine.setBandGain(0, -20);
			expect(mockFilters[0].gain.value).toBe(-12);
		});
	});

	describe('setEnabled', () => {
		it('zeros every gain when off and restores the stored ones when on', () => {
			expect.assertions(3);
			engine.connect([mockAudio]);
			engine.setAllGains([5, 5, 5, 5, 5, 5, 5, 5, 5, 5]);
			engine.setEnabled(false, [5, 5, 5, 5, 5, 5, 5, 5, 5, 5]);

			expect(mockFilters.every((f) => f.gain.value === 0)).toBe(true);

			const stored = [3, -2, 1, 0, 4, -1, 2, 5, -3, 6];
			engine.setEnabled(true, stored);

			expect(mockFilters[0].gain.value).toBe(3);
			expect(mockFilters[9].gain.value).toBe(6);
		});
	});
});
