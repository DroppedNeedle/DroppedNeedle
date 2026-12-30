import { describe, expect, it } from 'vitest';
import { BS2B_PRESETS, computeBs2bCoeffs } from './bs2b';

/** Evaluates a 1st-order IIR transfer function H(e^{j*omega}) = (b0 + b1*z^-1) / (1 + a1*z^-1). */
function evalFirstOrder(
	ff: readonly [number, number],
	fb: readonly [number, number],
	freqHz: number,
	sampleRate: number
): { re: number; im: number; mag: number } {
	const w = (2 * Math.PI * freqHz) / sampleRate;
	const c = Math.cos(w);
	const s = -Math.sin(w); // e^{-jw} = cos(w) - j*sin(w)
	const numRe = ff[0] + ff[1] * c;
	const numIm = ff[1] * s;
	const denRe = fb[0] + fb[1] * c;
	const denIm = fb[1] * s;
	const denMagSq = denRe * denRe + denIm * denIm;
	const re = (numRe * denRe + numIm * denIm) / denMagSq;
	const im = (numIm * denRe - numRe * denIm) / denMagSq;
	return { re, im, mag: Math.hypot(re, im) };
}

describe('computeBs2bCoeffs', () => {
	const SAMPLE_RATES = [44100, 48000, 96000, 192000] as const;
	const PRESETS = Object.entries(BS2B_PRESETS) as [
		keyof typeof BS2B_PRESETS,
		(typeof BS2B_PRESETS)[keyof typeof BS2B_PRESETS]
	][];

	it('maintains exact unity mono identity H_hi(z) + H_lo(z) === 1 across sample rates and frequencies', () => {
		const testFreqs = [0, 20, 100, 350, 700, 1400, 4000, 12000, 20000];
		for (const sr of SAMPLE_RATES) {
			for (const [, spec] of PRESETS) {
				const { ffLo, ffHi, fb } = computeBs2bCoeffs(spec.fcutHz, spec.feedDb, sr);
				// Coefficient-level identity: (ffHi + ffLo) === fb
				expect(ffHi[0] + ffLo[0]).toBeCloseTo(fb[0], 12);
				expect(ffHi[1] + ffLo[1]).toBeCloseTo(fb[1], 12);
				for (const f of testFreqs) {
					if (f >= sr / 2) continue;
					const hi = evalFirstOrder(ffHi, fb, f, sr);
					const lo = evalFirstOrder(ffLo, fb, f, sr);
					expect(hi.re + lo.re).toBeCloseTo(1, 10);
					expect(hi.im + lo.im).toBeCloseTo(0, 10);
				}
			}
		}
	});

	it('uses negative Web Audio feedback coefficient fb[1] in (-1, 0) for a stable low-pass pole', () => {
		for (const sr of SAMPLE_RATES) {
			for (const [, spec] of PRESETS) {
				const { fb } = computeBs2bCoeffs(spec.fcutHz, spec.feedDb, sr);
				expect(fb[0]).toBe(1);
				expect(fb[1]).toBeLessThan(0);
				expect(fb[1]).toBeGreaterThan(-1);
			}
		}
	});

	it('produces the exact DC stereo separation (4.5, 6.0, 9.5 dB) and zero crossfeed at Nyquist', () => {
		for (const sr of SAMPLE_RATES) {
			for (const [, spec] of PRESETS) {
				const { ffLo, ffHi, fb } = computeBs2bCoeffs(spec.fcutHz, spec.feedDb, sr);
				const hiDc = evalFirstOrder(ffHi, fb, 0, sr);
				const loDc = evalFirstOrder(ffLo, fb, 0, sr);
				const dcSepDb = 20 * Math.log10(hiDc.mag / loDc.mag);
				expect(dcSepDb).toBeCloseTo(spec.feedDb, 9);

				const hiNyq = evalFirstOrder(ffHi, fb, sr / 2, sr);
				const loNyq = evalFirstOrder(ffLo, fb, sr / 2, sr);
				expect(hiNyq.mag).toBeCloseTo(1, 10);
				expect(loNyq.mag).toBeCloseTo(0, 10);
			}
		}
	});
});
