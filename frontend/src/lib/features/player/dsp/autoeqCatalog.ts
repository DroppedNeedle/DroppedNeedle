/**
 * Lazy-loaded AutoEq headphone parametric EQ catalog (2,052 models from Jaakko
 * Pasanen's AutoEq project, MIT license).
 *
 * Dynamically imported ONLY when the listener opens/focuses the headphone
 * picker in the Sound drawer. Active profiles are persisted in full in
 * `createUserChoice`, so booting or replaying AutoEQ never loads this module.
 */
import type { AutoEqBand, AutoEqFilterType } from '../playback/autoEqStage';
import {
	AUTOEQ_CATALOG_SENTINEL,
	AUTOEQ_COUNT,
	AUTOEQ_COUNTS_B64,
	AUTOEQ_FREQS_HI_B64,
	AUTOEQ_FREQS_LO_B64,
	AUTOEQ_GAINS_HI_B64,
	AUTOEQ_GAINS_LO_B64,
	AUTOEQ_NAMES,
	AUTOEQ_PREAMPS_B64,
	AUTOEQ_QS_HI_B64,
	AUTOEQ_QS_LO_B64,
	AUTOEQ_SOURCES,
	AUTOEQ_TYPES_B64
} from './autoeqCatalogData';

export { AUTOEQ_CATALOG_SENTINEL, AUTOEQ_COUNT };

export interface AutoEqCatalogEntry {
	readonly index: number;
	readonly name: string;
	readonly source: string;
	readonly preampDb: number;
	readonly filterCount: number;
}

export interface AutoEqCatalogProfile extends AutoEqCatalogEntry {
	readonly filters: readonly AutoEqBand[];
}

const SOURCE_LABELS: Record<string, string> = {
	O: 'oratory1990',
	C: 'crinacle',
	H: 'Headphone.com'
};

const FILTER_TYPES: readonly AutoEqFilterType[] = ['peaking', 'lowshelf', 'highshelf'];

function decodeB64(b64: string): Uint8Array {
	const bin = atob(b64);
	const out = new Uint8Array(bin.length);
	for (let i = 0; i < bin.length; i++) {
		out[i] = bin.charCodeAt(i);
	}
	return out;
}

interface DecodedCatalog {
	readonly names: readonly string[];
	readonly lower: readonly string[];
	readonly compact: readonly string[];
	readonly sources: string;
	readonly preamps: Uint8Array;
	readonly counts: Uint8Array;
	readonly offsets: Uint32Array;
	readonly types: Uint8Array;
	readonly freqsLo: Uint8Array;
	readonly freqsHi: Uint8Array;
	readonly gainsLo: Uint8Array;
	readonly gainsHi: Uint8Array;
	readonly qsLo: Uint8Array;
	readonly qsHi: Uint8Array;
}

let cached: DecodedCatalog | null = null;

function compactText(s: string): string {
	return s.toLowerCase().replace(/[^a-z0-9]/g, '');
}

function getCatalog(): DecodedCatalog {
	if (cached) return cached;
	const names = AUTOEQ_NAMES.split('\n');
	const lower = new Array<string>(names.length);
	const compact = new Array<string>(names.length);
	for (let i = 0; i < names.length; i++) {
		const l = names[i].toLowerCase();
		lower[i] = l;
		compact[i] = l.replace(/[^a-z0-9]/g, '');
	}
	const counts = decodeB64(AUTOEQ_COUNTS_B64);
	const offsets = new Uint32Array(counts.length);
	let acc = 0;
	for (let i = 0; i < counts.length; i++) {
		offsets[i] = acc;
		acc += counts[i];
	}
	cached = {
		names,
		lower,
		compact,
		sources: AUTOEQ_SOURCES,
		preamps: decodeB64(AUTOEQ_PREAMPS_B64),
		counts,
		offsets,
		types: decodeB64(AUTOEQ_TYPES_B64),
		freqsLo: decodeB64(AUTOEQ_FREQS_LO_B64),
		freqsHi: decodeB64(AUTOEQ_FREQS_HI_B64),
		gainsLo: decodeB64(AUTOEQ_GAINS_LO_B64),
		gainsHi: decodeB64(AUTOEQ_GAINS_HI_B64),
		qsLo: decodeB64(AUTOEQ_QS_LO_B64),
		qsHi: decodeB64(AUTOEQ_QS_HI_B64)
	};
	return cached;
}

function entryAt(cat: DecodedCatalog, index: number): AutoEqCatalogEntry {
	return {
		index,
		name: cat.names[index],
		source: SOURCE_LABELS[cat.sources[index]] ?? 'AutoEq',
		preampDb: -(cat.preamps[index] / 10),
		filterCount: cat.counts[index]
	};
}

/**
 * Searches the AutoEq catalog by token + alphanumeric compact matching
 * (e.g. `"hd650"` matches `"Sennheiser HD 650"`).
 */
export function searchAutoEqCatalog(query: string, limit = 50): AutoEqCatalogEntry[] {
	const cat = getCatalog();
	const trimmed = query.trim().toLowerCase();
	if (!trimmed) {
		const out: AutoEqCatalogEntry[] = [];
		const n = Math.min(limit, cat.names.length);
		for (let i = 0; i < n; i++) out.push(entryAt(cat, i));
		return out;
	}

	const tokens = trimmed.split(/\s+/).filter(Boolean);
	const compactTokens = tokens.map(compactText).filter(Boolean);
	const compactQuery = compactText(trimmed);

	const scored: { index: number; rank: number }[] = [];

	for (let i = 0; i < cat.names.length; i++) {
		const l = cat.lower[i];
		const c = cat.compact[i];

		let matched = true;
		let allDirect = true;
		for (let t = 0; t < tokens.length; t++) {
			const tok = tokens[t];
			if (l.includes(tok)) continue;
			const ctok = compactTokens[t];
			if (ctok && c.includes(ctok)) {
				allDirect = false;
				continue;
			}
			matched = false;
			break;
		}
		if (!matched && (!compactQuery || !c.includes(compactQuery))) continue;

		let rank = 3;
		if (l === trimmed || (compactQuery && c === compactQuery)) {
			rank = 0;
		} else if (l.startsWith(trimmed) || (compactQuery && c.startsWith(compactQuery))) {
			rank = 1;
		} else if (allDirect) {
			rank = 2;
		}
		scored.push({ index: i, rank });
	}

	scored.sort(
		(a, b) =>
			a.rank - b.rank || cat.names[a.index].length - cat.names[b.index].length || a.index - b.index
	);

	return scored.slice(0, limit).map((hit) => entryAt(cat, hit.index));
}

/** Decodes the full parametric EQ profile at `index`, or null if out of range. */
export function getAutoEqProfile(index: number): AutoEqCatalogProfile | null {
	const cat = getCatalog();
	if (index < 0 || index >= cat.names.length) return null;

	const entry = entryAt(cat, index);
	const offset = cat.offsets[index];
	const filters: AutoEqBand[] = [];

	for (let j = 0; j < entry.filterCount; j++) {
		const k = offset + j;
		const type = FILTER_TYPES[cat.types[k]] ?? 'peaking';
		const frequency = cat.freqsLo[k] | (cat.freqsHi[k] << 8);
		let gainRaw = cat.gainsLo[k] | (cat.gainsHi[k] << 8);
		if (gainRaw >= 32768) gainRaw -= 65536;
		const qRaw = cat.qsLo[k] | (cat.qsHi[k] << 8);
		filters.push({
			type,
			frequency,
			gain: gainRaw / 10,
			q: qRaw / 100
		});
	}

	return { ...entry, filters };
}
