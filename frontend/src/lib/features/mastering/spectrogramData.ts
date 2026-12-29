import type { components } from '$lib/api/v3/openapi';

export type SpectrogramView = components['schemas']['SpectrogramView'];

export interface DecodedSpectrogram {
	readonly width: number;
	readonly height: number;
	readonly nyquistHz: number;
	readonly sampleRate: number;
	readonly durationMs: number;
	readonly minDb: number;
	readonly maxDb: number;
	readonly cutoffHz: number | null;
	/** Row-major `width * height` bytes (row 0 = 0 Hz, row `height - 1` = Nyquist). */
	readonly pixels: Uint8Array;
}

export interface SpectrogramReadout {
	readonly timeSec: number;
	readonly freqHz: number;
	readonly db: number;
	readonly col: number;
	readonly row: number;
}

/** Decodes standard base64 into a Uint8Array without Buffer dependency. */
export function decodeBase64Bytes(b64: string): Uint8Array {
	const cleaned = b64.replace(/\s+/g, '');
	if (!cleaned) return new Uint8Array(0);
	const binary = atob(cleaned);
	const bytes = new Uint8Array(binary.length);
	for (let i = 0; i < binary.length; i++) {
		bytes[i] = binary.charCodeAt(i);
	}
	return bytes;
}

/** Parses a `SpectrogramView` payload into a typed matrix ready for canvas painting. */
export function decodeSpectrogram(view: SpectrogramView): DecodedSpectrogram {
	const pixels = decodeBase64Bytes(view.data_base64);
	return {
		width: Math.max(1, view.width),
		height: Math.max(1, view.height),
		nyquistHz: Math.max(1000, view.nyquist_hz),
		sampleRate: Math.max(2000, view.sample_rate),
		durationMs: Math.max(0, view.duration_ms),
		minDb: Number.isFinite(view.min_db) ? view.min_db : -120,
		maxDb: Number.isFinite(view.max_db) ? view.max_db : 0,
		cutoffHz: view.cutoff_hz ?? null,
		pixels
	};
}

/**
 * Controlled Chaos print-thermal 256-entry RGB LUT:
 * Deep archival forest-black -> dark sepia/olive -> warm ochre -> amber -> cream.
 * Zero neon rainbow gradients; high legibility for spectral shelves and rolloff.
 */
const THERMAL_STOPS: readonly [number, number, number, number][] = [
	[0, 9, 14, 11], // #090e0b dark ground
	[48, 22, 34, 24], // deep archival pine
	[104, 62, 68, 38], // olive-sepia mid-floor
	[156, 148, 108, 44], // warm ochre
	[206, 224, 166, 76], // print amber
	[238, 244, 214, 134], // warm parchment gold
	[255, 246, 243, 232] // #f6f3e8 cream peak
];

let cachedLut: Uint8ClampedArray | null = null;

export function getPrintThermalLut(): Uint8ClampedArray {
	if (cachedLut) return cachedLut;
	const lut = new Uint8ClampedArray(256 * 4);
	for (let v = 0; v < 256; v++) {
		let lo = THERMAL_STOPS[0];
		let hi = THERMAL_STOPS[THERMAL_STOPS.length - 1];
		for (let s = 0; s < THERMAL_STOPS.length - 1; s++) {
			if (v >= THERMAL_STOPS[s][0] && v <= THERMAL_STOPS[s + 1][0]) {
				lo = THERMAL_STOPS[s];
				hi = THERMAL_STOPS[s + 1];
				break;
			}
		}
		const span = Math.max(1, hi[0] - lo[0]);
		const t = (v - lo[0]) / span;
		const off = v * 4;
		lut[off] = Math.round(lo[1] + (hi[1] - lo[1]) * t);
		lut[off + 1] = Math.round(lo[2] + (hi[2] - lo[2]) * t);
		lut[off + 2] = Math.round(lo[3] + (hi[3] - lo[3]) * t);
		lut[off + 3] = 255;
	}
	cachedLut = lut;
	return lut;
}

/**
 * Samples the decoded spectrogram at normalized `(u, v)` coordinates where
 * `u in [0, 1]` is time (left -> right) and `v in [0, 1]` is canvas Y
 * (top = Nyquist -> bottom = 0 Hz).
 */
export function sampleSpectrogramAt(
	spec: DecodedSpectrogram,
	u: number,
	v: number
): SpectrogramReadout {
	const cu = Math.max(0, Math.min(1, u));
	const cv = Math.max(0, Math.min(1, v));
	const col = Math.min(spec.width - 1, Math.floor(cu * spec.width));
	// Row 0 is 0 Hz (bottom), row height - 1 is Nyquist (top).
	const freqFrac = 1 - cv;
	const row = Math.min(spec.height - 1, Math.floor(freqFrac * spec.height));
	const idx = row * spec.width + col;
	const byte = idx < spec.pixels.length ? spec.pixels[idx] : 0;
	const db = spec.minDb + (byte / 255) * (spec.maxDb - spec.minDb);
	const timeSec = (cu * spec.durationMs) / 1000;
	const freqHz = freqFrac * spec.nyquistHz;
	return { timeSec, freqHz, db, col, row };
}

/**
 * Computes evenly spaced frequency axis ticks (kHz) from 0 up to `nyquistHz`
 * with exact fractional positions (`0` at 0 Hz, `1` at Nyquist).
 */
export function frequencyAxisTicks(
	nyquistHz: number
): { hz: number; label: string; ratio: number }[] {
	const safeNyquist = Math.max(1000, nyquistHz);
	const nyquistKhz = safeNyquist / 1000;
	// Pick clean human steps: 4 kHz for CD/48k, 10 kHz for 88/96k, 20 kHz for 192k.
	const stepKhz = nyquistKhz <= 26 ? 4 : nyquistKhz <= 55 ? 10 : 20;
	const ticks: { hz: number; label: string; ratio: number }[] = [{ hz: 0, label: '0', ratio: 0 }];
	for (let khz = stepKhz; khz < nyquistKhz - stepKhz * 0.35; khz += stepKhz) {
		const hz = khz * 1000;
		// Drop the penultimate tick if it sits within 12% of Nyquist so labels
		// like 20k and 22.1k never collide on 390px phones.
		if ((safeNyquist - hz) / safeNyquist < 0.12) continue;
		ticks.push({
			hz,
			label: `${khz}k`,
			ratio: hz / safeNyquist
		});
	}
	const nyqLabel = nyquistKhz % 1 === 0 ? `${nyquistKhz.toFixed(0)}k` : `${nyquistKhz.toFixed(1)}k`;
	ticks.push({ hz: safeNyquist, label: nyqLabel, ratio: 1 });
	return ticks;
}
