import type {
	JourneyBias,
	JourneyResponse,
	JourneyStepItem,
	LockedJourneyHop,
	SoundMapResponse,
	SoundViewScope
} from '../queries/soundQueries.svelte';

export interface SuggestedTripSeed {
	key: string;
	kind: 'now_playing' | 'crossing';
	fromAlbumId: string;
	toAlbumId: string;
	fromRegion: string;
	toRegion: string;
}

export interface HopSparkBar {
	stepIndex: number;
	hopNumber: number;
	pct: number;
	isWeakest: boolean;
	x: number;
	y: number;
	width: number;
	height: number;
}

export interface AcousticSparklineModel {
	bars: HopSparkBar[];
	polylinePoints: string;
	width: number;
	height: number;
	description: string;
}

const DIAG = Math.SQRT1_2;
const AXES: readonly (readonly [number, number])[] = [
	[1, 0],
	[DIAG, DIAG],
	[0, 1],
	[-DIAG, DIAG]
];

function regionLabelFor(map: SoundMapResponse, index: number): string {
	const tagIdx = map.primary_tags[index];
	if (tagIdx !== 255 && map.tag_labels[tagIdx]) {
		return map.tag_labels[tagIdx];
	}
	if (map.regions.length > 0) {
		const ax = map.xs[index];
		const ay = map.ys[index];
		let bestLabel = map.regions[0].label;
		let bestD2 = Infinity;
		for (const r of map.regions) {
			const dx = r.x - ax;
			const dy = r.y - ay;
			const d2 = dx * dx + dy * dy;
			if (d2 < bestD2) {
				bestD2 = d2;
				bestLabel = r.label;
			}
		}
		return bestLabel;
	}
	return 'Atlas';
}

function pairDistance(map: SoundMapResponse, a: number, b: number): number {
	return Math.hypot(map.xs[b] - map.xs[a], map.ys[b] - map.ys[a]);
}

function unitVector(map: SoundMapResponse, a: number, b: number): [number, number] {
	const dx = map.xs[b] - map.xs[a];
	const dy = map.ys[b] - map.ys[a];
	const len = Math.hypot(dx, dy) || 1;
	return [dx / len, dy / len];
}

/**
 * Plain-English transition label calibrated so low percentages never say
 * "Smooth shift" alongside a "Widest jump" warning.
 */
export function smoothnessWord(pct: number, isWeakest = false): string {
	if (pct >= 87) return 'Very close';
	if (pct >= 73 && !isWeakest) return 'Smooth shift';
	if (pct >= 55) return 'Noticeable shift';
	return 'Wide jump';
}

/**
 * Computes up to 3 real 1-click suggested journeys straight from the cached 2D
 * Sound Map in O(N) (< 0.2 ms) via 8-direction extremal projections + Now Playing.
 * Incrementing `shuffleSeed` rotates candidate anchors for fresh crossings.
 */
export function pickSuggestedTripSeeds(
	map: SoundMapResponse | null | undefined,
	nowPlayingAlbumId: string | null,
	shuffleSeed = 0
): SuggestedTripSeed[] {
	if (!map || map.album_ids.length < 2) return [];
	const n = map.album_ids.length;

	const minIdx = [-1, -1, -1, -1];
	const maxIdx = [-1, -1, -1, -1];
	const minVal = [Infinity, Infinity, Infinity, Infinity];
	const maxVal = [-Infinity, -Infinity, -Infinity, -Infinity];
	let nowIdx: number | null = null;

	// Rotate projection axes slightly when shuffling so fresh border albums surface.
	const rot = (shuffleSeed % 8) * (Math.PI / 16);
	const cosR = Math.cos(rot);
	const sinR = Math.sin(rot);
	const axes =
		shuffleSeed === 0
			? AXES
			: AXES.map(([ax, ay]) => [ax * cosR - ay * sinR, ax * sinR + ay * cosR] as const);

	for (let i = 0; i < n; i++) {
		if (nowPlayingAlbumId && map.album_ids[i] === nowPlayingAlbumId) {
			nowIdx = i;
		}
		const x = map.xs[i];
		const y = map.ys[i];
		for (let a = 0; a < axes.length; a++) {
			const proj = x * axes[a][0] + y * axes[a][1];
			if (proj < minVal[a]) {
				minVal[a] = proj;
				minIdx[a] = i;
			}
			if (proj > maxVal[a]) {
				maxVal[a] = proj;
				maxIdx[a] = i;
			}
		}
	}

	const extremalSet = new Set<number>();
	for (let a = 0; a < axes.length; a++) {
		if (minIdx[a] >= 0) extremalSet.add(minIdx[a]);
		if (maxIdx[a] >= 0) extremalSet.add(maxIdx[a]);
	}
	// When shuffling on larger libraries, add deterministic stride samples across the atlas.
	if (shuffleSeed > 0 && n > 6) {
		const stride = Math.max(1, Math.floor(n / 8));
		for (let k = 0; k < 8; k++) {
			extremalSet.add((shuffleSeed * 5 + k * stride) % n);
		}
	}
	const extremals = [...extremalSet];
	if (shuffleSeed > 0 && extremals.length > 2) {
		const shift = shuffleSeed % extremals.length;
		extremals.push(...extremals.splice(0, shift));
	}
	const trips: SuggestedTripSeed[] = [];
	const usedAlbums = new Set<number>();
	const usedPairs = new Set<string>();

	const pairKey = (a: number, b: number) => (a < b ? `${a}:${b}` : `${b}:${a}`);

	const pushTrip = (fromIdx: number, toIdx: number, kind: 'now_playing' | 'crossing') => {
		const pk = pairKey(fromIdx, toIdx);
		if (fromIdx === toIdx || usedPairs.has(pk)) return false;
		usedPairs.add(pk);
		usedAlbums.add(fromIdx);
		usedAlbums.add(toIdx);
		trips.push({
			key: `${kind}:${map.album_ids[fromIdx]}->${map.album_ids[toIdx]}`,
			kind,
			fromAlbumId: map.album_ids[fromIdx],
			toAlbumId: map.album_ids[toIdx],
			fromRegion: regionLabelFor(map, fromIdx),
			toRegion: regionLabelFor(map, toIdx)
		});
		return true;
	};

	// 1. Now Playing -> Far Side (when a local track is playing and mapped)
	if (nowIdx !== null) {
		let bestIdx = -1;
		let bestScore = -1;
		const nowTag = map.primary_tags[nowIdx];
		const nowArtist = map.artist_groups[nowIdx];
		for (let i = 0; i < n; i++) {
			if (i === nowIdx) continue;
			const dist = pairDistance(map, nowIdx, i);
			const tagBonus = map.primary_tags[i] !== nowTag ? 1.25 : 1.0;
			const artistBonus = map.artist_groups[i] !== nowArtist ? 1.1 : 1.0;
			const score = dist * tagBonus * artistBonus;
			if (score > bestScore) {
				bestScore = score;
				bestIdx = i;
			}
		}
		if (bestIdx >= 0) {
			pushTrip(nowIdx, bestIdx, 'now_playing');
		}
	}

	const pickBestExtremalPair = (
		avoidDir: [number, number] | null,
		preferUnusedEndpoints: boolean
	): [number, number] | null => {
		let best: [number, number] | null = null;
		let bestScore = -1;
		for (let i = 0; i < extremals.length; i++) {
			for (let j = i + 1; j < extremals.length; j++) {
				const a = extremals[i];
				const b = extremals[j];
				if (usedPairs.has(pairKey(a, b))) continue;
				const dist = pairDistance(map, a, b);
				if (dist <= 0) continue;
				const distinctRegion =
					map.primary_tags[a] !== map.primary_tags[b] &&
					map.primary_tags[a] !== 255 &&
					map.primary_tags[b] !== 255;
				const distinctArtist = map.artist_groups[a] !== map.artist_groups[b];
				let score = dist * (distinctRegion ? 1.35 : 1.0) * (distinctArtist ? 1.1 : 1.0);
				if (preferUnusedEndpoints && (usedAlbums.has(a) || usedAlbums.has(b))) {
					score *= 0.35;
				}
				if (avoidDir) {
					const dir = unitVector(map, a, b);
					const alignment = Math.abs(dir[0] * avoidDir[0] + dir[1] * avoidDir[1]);
					score *= 1 - 0.65 * alignment;
				}
				if (shuffleSeed > 0) {
					// Deterministic jitter so repeated Shuffle clicks surface genuinely different trips.
					const hash =
						Math.imul(
							((a + 1) * 73856093) ^ ((b + 1) * 19349663) ^ (shuffleSeed * 83492791),
							2654435761
						) >>> 0;
					score *= 0.65 + (hash % 1000) / 1400;
				}
				if (score > bestScore) {
					bestScore = score;
					best = [a, b];
				}
			}
		}
		return best;
	};

	// 2. Cross-Atlas Crossing A (widest distinct-region pair)
	let crossingADir: [number, number] | null = null;
	const pairA = pickBestExtremalPair(null, trips.length > 0 && extremals.length >= 4);
	if (pairA) {
		crossingADir = unitVector(map, pairA[0], pairA[1]);
		pushTrip(pairA[0], pairA[1], 'crossing');
	}

	// 3. Cross-Atlas Crossing B (orthogonal distinct-region pair)
	if (trips.length < 3) {
		const pairB = pickBestExtremalPair(crossingADir, extremals.length >= 4);
		if (pairB) {
			pushTrip(pairB[0], pairB[1], 'crossing');
		}
	}

	// Fill 3rd slip cleanly when nothing is playing and enough distinct albums exist
	if (trips.length < 3 && extremals.length >= 3) {
		const pairC = pickBestExtremalPair(crossingADir, true);
		if (pairC) {
			pushTrip(pairC[0], pairC[1], 'crossing');
		}
	}

	return trips.slice(0, 3);
}

/** Builds flat 1px inline SVG sparkline geometry for a Sonic Journey's hops. */
export function buildAcousticSparkline(
	steps: readonly JourneyStepItem[],
	weakestHopIndex: number | null | undefined,
	hasWeakestHop: boolean,
	avgSmoothnessPct: number | null | undefined
): AcousticSparklineModel | null {
	const rawHops: Array<{ stepIndex: number; hopNumber: number; pct: number; isWeakest: boolean }> =
		[];
	for (let i = 1; i < steps.length; i++) {
		const pct = steps[i].smoothness_pct;
		if (pct == null) continue;
		rawHops.push({
			stepIndex: i,
			hopNumber: i,
			pct: Math.max(0, Math.min(100, Math.round(pct))),
			isWeakest: hasWeakestHop && weakestHopIndex === i
		});
	}
	if (rawHops.length === 0) return null;

	const height = 28;
	const topPad = 4;
	const bottomPad = 3;
	const usableH = height - topPad - bottomPad;
	const gap = 3;
	const barW = Math.max(
		6,
		Math.min(12, Math.floor((148 - gap * (rawHops.length - 1)) / rawHops.length))
	);
	const padX = 4;
	const width = padX * 2 + rawHops.length * barW + Math.max(0, rawHops.length - 1) * gap;

	const bars: HopSparkBar[] = rawHops.map((hop, idx) => {
		const x = padX + idx * (barW + gap);
		const barH = Math.max(3, Math.round((hop.pct / 100) * usableH));
		const y = height - bottomPad - barH;
		return { ...hop, x, y, width: barW, height: barH };
	});

	const polylinePoints = bars
		.map((b) => `${(b.x + b.width / 2).toFixed(1)},${b.y.toFixed(1)}`)
		.join(' ');

	let lowest = bars[0];
	for (const b of bars) {
		if (b.pct < lowest.pct) lowest = b;
	}
	const hopWord = bars.length === 1 ? 'transition' : 'transitions';
	const avgText = avgSmoothnessPct != null ? `, averaging ${avgSmoothnessPct}% match` : '';
	const description = `Acoustic arc across ${bars.length} ${hopWord}${avgText}; lowest joint is hop ${lowest.hopNumber} at ${lowest.pct}%`;

	return { bars, polylinePoints, width, height, description };
}

/** Deterministic key representing all parameters of a Sonic Journey build request. */
export function buildJourneyRequestKey(params: {
	from: string;
	to: string;
	via: string | null;
	stepsCount: number;
	activeBias: JourneyBias;
	locks: readonly LockedJourneyHop[];
	bans: readonly string[];
	scope: SoundViewScope;
	attempt: number;
}): string {
	const locksKey = params.locks.map((l) => `${l.index}:${l.track_id}`).join(',');
	const bansKey = params.bans.join(',');
	return `${params.from}|${params.to}|${params.via ?? ''}|${params.stepsCount}|${params.activeBias}|${locksKey}|${bansKey}|${params.scope}|${params.attempt}`;
}

/**
 * Toggles a locked interior hop while enforcing backend validation invariants:
 * interior index only, never duplicating an index or track_id, and never
 * colliding with start, destination, or Via midpoint tracks.
 */
export function toggleLockedHop(
	current: readonly LockedJourneyHop[],
	params: {
		index: number;
		trackId: string;
		stepsCount: number;
		journeyLength?: number;
		fromTrackId: string;
		toTrackId: string;
		viaTrackId: string | null;
	}
): LockedJourneyHop[] {
	const maxInteriorIndex =
		Math.min(params.stepsCount, params.journeyLength ?? params.stepsCount) - 2;
	if (
		params.index < 1 ||
		params.index > maxInteriorIndex ||
		params.trackId === params.fromTrackId ||
		params.trackId === params.toTrackId ||
		params.trackId === params.viaTrackId
	) {
		return [...current];
	}
	if (current.some((h) => h.index === params.index)) {
		return current.filter((h) => h.index !== params.index);
	}
	return [
		...current.filter((h) => h.index !== params.index && h.track_id !== params.trackId),
		{ index: params.index, track_id: params.trackId }
	].sort((a, b) => a.index - b.index);
}

/** Applies a single-hop reroll response to a journey and recalculates summary metrics. */
export function applyRerolledStep(
	journey: JourneyResponse,
	index: number,
	step: JourneyStepItem,
	nextHopDistance?: number | null,
	nextSmoothnessPct?: number | null
): JourneyResponse {
	const updatedSteps = journey.steps.map((s, i) => {
		if (i === index) return step;
		if (i === index + 1) {
			return {
				...s,
				hop_distance: nextHopDistance ?? s.hop_distance,
				smoothness_pct: nextSmoothnessPct ?? s.smoothness_pct
			};
		}
		return s;
	});
	const hopPcts = updatedSteps
		.slice(1)
		.map((s) => s.smoothness_pct)
		.filter((p): p is number => p != null);
	const avgSmooth =
		hopPcts.length > 0
			? Math.round(hopPcts.reduce((sum, p) => sum + p, 0) / hopPcts.length)
			: journey.avg_smoothness_pct;
	let maxDist: number | null = null;
	let weakestIdx: number | null = null;
	for (let i = 1; i < updatedSteps.length; i++) {
		const d = updatedSteps[i].hop_distance;
		if (d != null && (maxDist === null || d > maxDist)) {
			maxDist = d;
			weakestIdx = i;
		}
	}
	return {
		...journey,
		steps: updatedSteps,
		avg_smoothness_pct: avgSmooth,
		max_hop_distance: maxDist,
		weakest_hop_index: weakestIdx
	};
}
