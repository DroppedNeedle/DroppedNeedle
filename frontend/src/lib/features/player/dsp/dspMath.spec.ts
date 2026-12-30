import { describe, expect, it, vi } from 'vitest';
import {
	bandwidthOctavesToQ,
	biquadMagDb,
	computePeakBoostDb,
	computeRbjCoeffs,
	evaluateChainResponseDb,
	logFrequencyGrid
} from './dspMath';
import { AutoEqStage } from '../playback/autoEqStage';
import { ParamRamps } from '../playback/paramRamp';

describe('DSP RBJ shelf-Q and frequency response math', () => {
	it('honors custom Q on lowshelf and highshelf filters (unlike Web Audio BiquadFilterNode)', () => {
		const gentle = computeRbjCoeffs('lowshelf', 105, 6, 0.5, 48000);
		const resonant = computeRbjCoeffs('lowshelf', 105, 6, 1.4, 48000);
		// Away from the exact midpoint corner (where |H(fc)| = sqrt(A) for any Q),
		// higher Q exhibits distinct resonant overshoot below fc and dip above fc.
		const magGentle = biquadMagDb(gentle, 70, 48000);
		const magResonant = biquadMagDb(resonant, 70, 48000);
		expect(Math.abs(magResonant - magGentle)).toBeGreaterThan(0.5);

		const dcGain = biquadMagDb(gentle, 20, 48000);
		expect(dcGain).toBeGreaterThan(5.0);
		expect(dcGain).toBeLessThan(6.5);

		const hsGentle = computeRbjCoeffs('highshelf', 8000, -4, 0.5, 48000);
		const hsResonant = computeRbjCoeffs('highshelf', 8000, -4, 1.5, 48000);
		expect(
			Math.abs(biquadMagDb(hsGentle, 5500, 48000) - biquadMagDb(hsResonant, 5500, 48000))
		).toBeGreaterThan(0.4);
	});

	it('converts EqualizerAPO octave bandwidth to Q accurately', () => {
		// 1-octave bandwidth -> Q ≈ 1.4142
		expect(bandwidthOctavesToQ(1)).toBeCloseTo(1.4142, 3);
		expect(bandwidthOctavesToQ(0.5)).toBeCloseTo(2.8709, 3);
	});

	it('evaluates combined chain response and worst-case positive boost peak', () => {
		const freqs = logFrequencyGrid(64, 20, 20000);
		expect(freqs.length).toBe(64);
		expect(freqs[0]).toBeCloseTo(20, 1);
		expect(freqs[63]).toBeCloseTo(20000, 0);

		const bands = [{ type: 'peaking' as const, frequency: 1000, gain: 6, q: 1.4 }];
		const response = evaluateChainResponseDb(bands, -3, freqs, 48000);
		// Near 1000 Hz, +6 dB peaking - 3 dB preamp ≈ +3 dB.
		const idx1k = Array.from(freqs).reduce(
			(best, f, i) => (Math.abs(f - 1000) < Math.abs(freqs[best] - 1000) ? i : best),
			0
		);
		expect(response[idx1k]).toBeCloseTo(3.0, 0);

		const peak = computePeakBoostDb(bands, 0, 48000);
		expect(peak).toBeCloseTo(6.0, 0);
	});
});

describe('AutoEqStage double-buffered wet slot & shelf-Q IIR node', () => {
	function makeFakeAudioContext() {
		const gainNodes: Array<{
			gain: {
				value: number;
				cancelScheduledValues: ReturnType<typeof vi.fn>;
				setValueAtTime: ReturnType<typeof vi.fn>;
				linearRampToValueAtTime: ReturnType<typeof vi.fn>;
				exponentialRampToValueAtTime: ReturnType<typeof vi.fn>;
			};
			connect: ReturnType<typeof vi.fn>;
			disconnect: ReturnType<typeof vi.fn>;
		}> = [];

		const makeGain = () => {
			const node = {
				gain: {
					value: 1,
					cancelScheduledValues: vi.fn(),
					setValueAtTime: vi.fn((v: number) => {
						node.gain.value = v;
					}),
					linearRampToValueAtTime: vi.fn((v: number) => {
						node.gain.value = v;
					}),
					exponentialRampToValueAtTime: vi.fn((v: number) => {
						node.gain.value = v;
					})
				},
				connect: vi.fn(),
				disconnect: vi.fn()
			};
			gainNodes.push(node);
			return node;
		};

		const createIIRFilter = vi.fn((_b: number[], _a: number[]) => ({
			connect: vi.fn(),
			disconnect: vi.fn(),
			getFrequencyResponse: vi.fn()
		}));

		const createBiquadFilter = vi.fn(() => ({
			type: 'peaking',
			frequency: { value: 1000 },
			gain: { value: 0 },
			Q: { value: 1 },
			connect: vi.fn(),
			disconnect: vi.fn(),
			getFrequencyResponse: vi.fn()
		}));

		const ctx = {
			state: 'running',
			currentTime: 0,
			sampleRate: 48000,
			createGain: vi.fn(makeGain),
			createIIRFilter,
			createBiquadFilter
		} as unknown as AudioContext;

		return { ctx, gainNodes, createIIRFilter, createBiquadFilter };
	}

	it('crossfades wet slots without spiking dryGain to 1.0 during active profile swaps and uses IIRFilterNode for shelves', () => {
		const { ctx, gainNodes, createIIRFilter, createBiquadFilter } = makeFakeAudioContext();
		const ramps = new ParamRamps(() => ctx);
		const stage = new AutoEqStage(ctx, ramps);
		// gainNodes[0] = input, [1] = dryGain, [2] = output
		const dryGain = gainNodes[1];

		stage.apply({
			enabled: true,
			preampDb: -6,
			filters: [
				{ type: 'lowshelf', frequency: 105, gain: 5.5, q: 0.71 },
				{ type: 'peaking', frequency: 1200, gain: -2, q: 2.1 }
			]
		});
		expect(createIIRFilter).toHaveBeenCalledTimes(1);
		expect(createBiquadFilter).toHaveBeenCalledTimes(1);
		expect(dryGain.gain.value).toBe(0);

		dryGain.gain.linearRampToValueAtTime.mockClear();
		dryGain.gain.setValueAtTime.mockClear();

		// Swap to a second active profile: dryGain must stay at 0 (no +6 dB dry blast!).
		stage.apply({
			enabled: true,
			preampDb: -4,
			filters: [{ type: 'highshelf', frequency: 8000, gain: 3.5, q: 0.9 }]
		});
		expect(createIIRFilter).toHaveBeenCalledTimes(2);
		const rampedDryTargets = dryGain.gain.linearRampToValueAtTime.mock.calls.map((c) => c[0]);
		expect(rampedDryTargets.every((v) => v === 0)).toBe(true);

		// Standalone headroom trim works even when AutoEQ profile is disabled with zero bands.
		stage.apply({ enabled: false, preampDb: -6, filters: [] });
		expect(dryGain.gain.value).toBe(0);

		stage.destroy();
	});
});
