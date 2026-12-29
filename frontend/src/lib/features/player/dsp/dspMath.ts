/**
 * Pure RBJ Audio EQ Cookbook DSP math for Web Audio `IIRFilterNode` exact
 * shelf-Q filters, combined frequency response evaluation (20 Hz - 20 kHz),
 * and worst-case boost headroom calculation. Zero Web Audio runtime dependency.
 */

export type ParametricFilterType = 'peaking' | 'lowshelf' | 'highshelf';

export interface ParametricBand {
	readonly type: ParametricFilterType;
	readonly frequency: number;
	readonly gain: number;
	readonly q: number;
}

export interface BiquadCoeffs {
	readonly b: [number, number, number];
	readonly a: [number, number, number];
}

/**
 * Computes exact normalized RBJ Audio EQ Cookbook biquad coefficients for
 * `peaking`, `lowshelf`, and `highshelf` with arbitrary Q (fixing Web Audio's
 * `BiquadFilterNode`, which ignores `.Q` on `lowshelf` and `highshelf`).
 */
export function computeRbjCoeffs(
	type: ParametricFilterType,
	freqHz: number,
	gainDb: number,
	q: number,
	sampleRate: number
): BiquadCoeffs {
	const fs = Math.max(8000, sampleRate);
	const fc = Math.max(20, Math.min(freqHz, fs * 0.45));
	const safeQ = Math.max(0.1, Math.min(30, q));
	const A = 10 ** (gainDb / 40);
	const w0 = (2 * Math.PI * fc) / fs;
	const cosW0 = Math.cos(w0);
	const sinW0 = Math.sin(w0);

	let b0: number;
	let b1: number;
	let b2: number;
	let a0: number;
	let a1: number;
	let a2: number;

	if (type === 'peaking') {
		const alpha = sinW0 / (2 * safeQ);
		b0 = 1 + alpha * A;
		b1 = -2 * cosW0;
		b2 = 1 - alpha * A;
		a0 = 1 + alpha / A;
		a1 = -2 * cosW0;
		a2 = 1 - alpha / A;
	} else if (type === 'lowshelf') {
		const alpha = sinW0 / (2 * safeQ);
		const twoSqrtAAlpha = 2 * Math.sqrt(A) * alpha;
		b0 = A * (A + 1 - (A - 1) * cosW0 + twoSqrtAAlpha);
		b1 = 2 * A * (A - 1 - (A + 1) * cosW0);
		b2 = A * (A + 1 - (A - 1) * cosW0 - twoSqrtAAlpha);
		a0 = A + 1 + (A - 1) * cosW0 + twoSqrtAAlpha;
		a1 = -2 * (A - 1 + (A + 1) * cosW0);
		a2 = A + 1 + (A - 1) * cosW0 - twoSqrtAAlpha;
	} else {
		const alpha = sinW0 / (2 * safeQ);
		const twoSqrtAAlpha = 2 * Math.sqrt(A) * alpha;
		b0 = A * (A + 1 + (A - 1) * cosW0 + twoSqrtAAlpha);
		b1 = -2 * A * (A - 1 + (A + 1) * cosW0);
		b2 = A * (A + 1 + (A - 1) * cosW0 - twoSqrtAAlpha);
		a0 = A + 1 - (A - 1) * cosW0 + twoSqrtAAlpha;
		a1 = 2 * (A - 1 - (A + 1) * cosW0);
		a2 = A + 1 - (A - 1) * cosW0 - twoSqrtAAlpha;
	}

	const invA0 = a0 !== 0 ? 1 / a0 : 1;
	return {
		b: [b0 * invA0, b1 * invA0, b2 * invA0],
		a: [1, a1 * invA0, a2 * invA0]
	};
}

/** Evaluates a single biquad's magnitude response in dB at frequency `freqHz`. */
export function biquadMagDb(coeffs: BiquadCoeffs, freqHz: number, sampleRate: number): number {
	const w = (2 * Math.PI * freqHz) / Math.max(8000, sampleRate);
	const cosW = Math.cos(w);
	const cos2W = Math.cos(2 * w);
	const sinW = Math.sin(w);
	const sin2W = Math.sin(2 * w);

	const [b0, b1, b2] = coeffs.b;
	const [a0, a1, a2] = coeffs.a;

	const numRe = b0 + b1 * cosW + b2 * cos2W;
	const numIm = -(b1 * sinW + b2 * sin2W);
	const denRe = a0 + a1 * cosW + a2 * cos2W;
	const denIm = -(a1 * sinW + a2 * sin2W);

	const numSq = numRe * numRe + numIm * numIm;
	const denSq = Math.max(1e-24, denRe * denRe + denIm * denIm);
	return 10 * Math.log10(Math.max(1e-12, numSq / denSq));
}

/** Generates `count` logarithmically spaced frequencies from `minHz` to `maxHz`. */
export function logFrequencyGrid(count = 96, minHz = 20, maxHz = 20000): Float32Array<ArrayBuffer> {
	const out = new Float32Array(count);
	const logMin = Math.log10(minHz);
	const logSpan = Math.log10(maxHz) - logMin;
	for (let i = 0; i < count; i++) {
		const frac = count > 1 ? i / (count - 1) : 0;
		out[i] = 10 ** (logMin + frac * logSpan);
	}
	return out;
}

/**
 * Evaluates the combined magnitude response (in dB) of a chain of parametric
 * bands plus `preampDb` across `freqs`.
 */
export function evaluateChainResponseDb(
	bands: readonly ParametricBand[],
	preampDb: number,
	freqs: Float32Array,
	sampleRate = 48000
): Float32Array {
	const out = new Float32Array(freqs.length);
	out.fill(preampDb);
	const activeCoeffs = bands
		.filter((b) => Math.abs(b.gain) > 0.001)
		.map((b) => computeRbjCoeffs(b.type, b.frequency, b.gain, b.q, sampleRate));
	if (activeCoeffs.length === 0) return out;

	for (let i = 0; i < freqs.length; i++) {
		let sum = preampDb;
		const f = freqs[i];
		for (let c = 0; c < activeCoeffs.length; c++) {
			sum += biquadMagDb(activeCoeffs[c], f, sampleRate);
		}
		out[i] = sum;
	}
	return out;
}

/**
 * Computes the worst-case positive boost peak (in dB, >= 0) across 20 Hz - 20 kHz
 * for a set of filters, useful for auto-headroom preamp calculation.
 */
export function computePeakBoostDb(
	bands: readonly ParametricBand[],
	preampDb = 0,
	sampleRate = 48000
): number {
	const freqs = logFrequencyGrid(128, 20, 20000);
	const resp = evaluateChainResponseDb(bands, preampDb, freqs, sampleRate);
	let maxDb = 0;
	for (let i = 0; i < resp.length; i++) {
		if (resp[i] > maxDb) maxDb = resp[i];
	}
	return Math.round(maxDb * 10) / 10;
}

/**
 * Converts EqualizerAPO octave bandwidth (`BW Oct`) into Q factor using the
 * exact RBJ formula: `Q = sqrt(2^BW) / (2^BW - 1)`.
 */
export function bandwidthOctavesToQ(bwOct: number): number {
	const safe = Math.max(0.05, Math.min(10, bwOct));
	const twoPow = 2 ** safe;
	return Math.sqrt(twoPow) / (twoPow - 1);
}
