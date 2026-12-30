/**
 * Pure math helpers for the 5-trial Blind ABX Mastering Comparator:
 * - Exact one-sided binomial p-value for `k` correct out of `n` trials (p = 0.5)
 * - Unbiased trial sequence generator
 * - Plain-English verdict summary
 */

export type AbxSide = 'A' | 'B';

export interface AbxTrial {
	readonly index: number;
	readonly hidden: AbxSide;
	readonly guess: AbxSide | null;
}

function binomialCoeff(n: number, k: number): number {
	if (k < 0 || k > n) return 0;
	if (k === 0 || k === n) return 1;
	const r = Math.min(k, n - k);
	let result = 1;
	for (let i = 1; i <= r; i++) {
		result = (result * (n - r + i)) / i;
	}
	return result;
}

/**
 * Exact one-sided binomial probability P(X >= correct) under random guessing
 * (p = 0.5) over `total` independent trials.
 */
export function abxPValue(correct: number, total: number): number {
	if (total <= 0) return 1;
	const k = Math.max(0, Math.min(total, Math.floor(correct)));
	let ways = 0;
	for (let i = k; i <= total; i++) {
		ways += binomialCoeff(total, i);
	}
	return ways / 2 ** total;
}

/** Generates `count` independent randomized hidden assignments (`A` or `B`). */
export function generateAbxTrials(count = 5, rng: () => number = () => Math.random()): AbxTrial[] {
	return Array.from({ length: count }, (_, index) => ({
		index,
		hidden: rng() < 0.5 ? 'A' : 'B',
		guess: null
	}));
}

/** Plain-English interpretation for an ABX test result (hyphens only). */
export function formatAbxVerdict(
	correct: number,
	total: number
): { headline: string; detail: string; pLabel: string; distinguishable: boolean } {
	const p = abxPValue(correct, total);
	const pPct = (p * 100).toFixed(1);
	const pLabel = `p = ${p.toFixed(4)} (${pPct}% chance by guessing)`;
	if (total >= 5 && p <= 0.05) {
		return {
			headline: `${correct}/${total} correct - Audible difference detected`,
			detail: 'You reliably identified the two masters under loudness-matched blind listening.',
			pLabel,
			distinguishable: true
		};
	}
	if (correct >= Math.ceil(total * 0.75)) {
		return {
			headline: `${correct}/${total} correct - Suggestive, not conclusive`,
			detail:
				'Better than chance, though one lucky guess could still explain it. Run another set to be certain.',
			pLabel,
			distinguishable: false
		};
	}
	return {
		headline: `${correct}/${total} correct - No reliable difference heard`,
		detail:
			'Results are consistent with guessing. At matched loudness, these two masters sound transparent on this rig.',
		pLabel,
		distinguishable: false
	};
}

/**
 * Computes linear gain multipliers so the louder track is attenuated down to
 * match the quieter track (never boosts above unity, preventing clipping).
 */
export function computeLevelMatchGains(
	lufsA: number | null | undefined,
	lufsB: number | null | undefined
): { gainA: number; gainB: number; deltaADb: number; deltaBDb: number; matched: boolean } {
	if (lufsA == null || lufsB == null || !Number.isFinite(lufsA) || !Number.isFinite(lufsB)) {
		return { gainA: 1, gainB: 1, deltaADb: 0, deltaBDb: 0, matched: false };
	}
	const target = Math.min(lufsA, lufsB);
	const deltaADb = Math.max(-24, Math.min(0, target - lufsA));
	const deltaBDb = Math.max(-24, Math.min(0, target - lufsB));
	return {
		gainA: 10 ** (deltaADb / 20),
		gainB: 10 ** (deltaBDb / 20),
		deltaADb,
		deltaBDb,
		matched: true
	};
}
