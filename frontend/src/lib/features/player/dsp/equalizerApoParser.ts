/**
 * Parser for EqualizerAPO ParametricEQ `.txt` files (AutoEq, Squiglink,
 * oratory1990 PDFs, REW exports).
 *
 * Accepts `Preamp:` lines and `Filter N: ON|OFF PK|LS|LSC|LSQ|HS|HSC|HSQ ...`,
 * handles decimal commas, `kHz` units, missing shelf `Q` (defaults to `0.71`),
 * clamps out-of-range values with warnings, and caps at 10 active filters.
 */
import { AUTOEQ_BAND_COUNT, type AutoEqBand, type AutoEqFilterType } from '../playback/autoEqStage';

export type EqualizerApoParseResult =
	| {
			readonly ok: true;
			readonly preampDb: number;
			readonly filters: readonly AutoEqBand[];
			readonly warnings: readonly string[];
	  }
	| {
			readonly ok: false;
			readonly error: string;
	  };

const MIN_FREQ_HZ = 20;
const MAX_FREQ_HZ = 20000;
const MIN_GAIN_DB = -24;
const MAX_GAIN_DB = 24;
const MIN_Q = 0.1;
const MAX_Q = 30;
const MIN_PREAMP_DB = -24;
const MAX_PREAMP_DB = 12;
const DEFAULT_SHELF_Q = 0.71;
const DEFAULT_PEAKING_Q = 1.41;

const FILTER_TYPE_MAP: Record<string, AutoEqFilterType> = {
	PK: 'peaking',
	PEQ: 'peaking',
	LS: 'lowshelf',
	LSC: 'lowshelf',
	LSQ: 'lowshelf',
	HS: 'highshelf',
	HSC: 'highshelf',
	HSQ: 'highshelf'
};

const PREAMP_RE = /^\s*Preamp\s*:\s*([+-]?\d+(?:[.,]\d+)?)\s*(?:dB)?\s*$/i;
const FILTER_RE =
	/^\s*Filter(?:\s+\d+)?\s*:\s*(ON|OFF)\s+([A-Z]+)\s+Fc\s+([+-]?\d+(?:[.,]\d+)?)\s*(k?Hz)?\s+Gain\s+([+-]?\d+(?:[.,]\d+)?)\s*(?:dB)?(?:\s+Q\s+([+-]?\d+(?:[.,]\d+)?))?\s*$/i;

function parseNum(raw: string): number {
	return Number(raw.replace(',', '.'));
}

function clampWarn(
	value: number,
	min: number,
	max: number,
	label: string,
	warnings: string[]
): number {
	if (value < min) {
		warnings.push(`${label} ${value} clamped to ${min}.`);
		return min;
	}
	if (value > max) {
		warnings.push(`${label} ${value} clamped to ${max}.`);
		return max;
	}
	return value;
}

export function parseEqualizerApo(text: string): EqualizerApoParseResult {
	const warnings: string[] = [];
	const filters: AutoEqBand[] = [];
	let preampDb = 0;
	let truncatedCount = 0;

	const lines = text.split(/\r?\n/);
	for (let i = 0; i < lines.length; i++) {
		const raw = lines[i].replace(/#.*$/, '').trim();
		if (!raw) continue;

		const preampMatch = PREAMP_RE.exec(raw);
		if (preampMatch) {
			const parsed = parseNum(preampMatch[1]);
			if (Number.isFinite(parsed)) {
				preampDb = clampWarn(parsed, MIN_PREAMP_DB, MAX_PREAMP_DB, 'Preamp', warnings);
			}
			continue;
		}

		if (!/^Filter\b/i.test(raw)) continue;

		const match = FILTER_RE.exec(raw);
		if (!match) {
			warnings.push(`Line ${i + 1} could not be parsed and was skipped.`);
			continue;
		}

		const [, state, rawType, rawFreq, rawUnit, rawGain, rawQ] = match;
		if (state.toUpperCase() === 'OFF') continue;

		const type = FILTER_TYPE_MAP[rawType.toUpperCase()];
		if (!type) {
			warnings.push(`Line ${i + 1}: unsupported filter type "${rawType}" skipped.`);
			continue;
		}

		const freqVal = parseNum(rawFreq) * (rawUnit?.toLowerCase() === 'khz' ? 1000 : 1);
		const gainVal = parseNum(rawGain);
		const qVal =
			rawQ !== undefined
				? parseNum(rawQ)
				: type === 'peaking'
					? DEFAULT_PEAKING_Q
					: DEFAULT_SHELF_Q;

		if (!Number.isFinite(freqVal) || !Number.isFinite(gainVal) || !Number.isFinite(qVal)) {
			warnings.push(`Line ${i + 1} had invalid numbers and was skipped.`);
			continue;
		}

		if (filters.length >= AUTOEQ_BAND_COUNT) {
			truncatedCount++;
			continue;
		}

		const frequency = clampWarn(
			freqVal,
			MIN_FREQ_HZ,
			MAX_FREQ_HZ,
			`Filter ${filters.length + 1} frequency`,
			warnings
		);
		const gain = clampWarn(
			gainVal,
			MIN_GAIN_DB,
			MAX_GAIN_DB,
			`Filter ${filters.length + 1} gain`,
			warnings
		);
		const q = clampWarn(qVal, MIN_Q, MAX_Q, `Filter ${filters.length + 1} Q`, warnings);

		filters.push({
			type,
			frequency: Math.round(frequency * 100) / 100,
			gain: Math.round(gain * 100) / 100,
			q: Math.round(q * 100) / 100
		});
	}

	if (truncatedCount > 0) {
		warnings.push(
			`Kept the first ${AUTOEQ_BAND_COUNT} active filters (${truncatedCount} extra ${truncatedCount === 1 ? 'band' : 'bands'} omitted).`
		);
	}

	if (filters.length === 0) {
		return {
			ok: false,
			error:
				'No active EqualizerAPO filters found. Expected lines like "Filter 1: ON PK Fc 105 Hz Gain 5.8 dB Q 0.70".'
		};
	}

	return {
		ok: true,
		preampDb: Math.round(preampDb * 100) / 100,
		filters,
		warnings
	};
}
