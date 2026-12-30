import { getApiUrl } from '$lib/api/api-utils';
import { preferredAlbumCoverPath } from '$lib/api/covers';
import type { SoundMapAlbumTrackPoint, SoundMapResponse } from '../queries/soundQueries.svelte';
import type { MapPalette, MapViewport } from './soundMapDraw';

export type MapLens = 'terrain' | 'footprint' | 'dr' | 'era';

export interface MapSpotlightFilter {
	requiredTagMask: number;
	spotlightArtistGroup: number | null;
}

export const MAP_MIN_ZOOM = 0.85;
export const MAP_MAX_ZOOM = 14;
export const MAP_LABEL_ZOOM_THRESHOLD = 2.5;
export const MAP_SLEEVE_ZOOM_THRESHOLD = 2.6;
export const MAP_SLEEVE_LARGE_ZOOM = 5;
export const MAP_PADDING_PX = 34;

export const SURVEYOR_COLS = ['A', 'B', 'C', 'D', 'E', 'F'] as const;
export const SURVEYOR_ROWS = ['1', '2', '3', '4'] as const;

export interface MapCamera {
	zoom: number;
	panX: number;
	panY: number;
}

export interface TagColorSlots {
	/** Per-map palette slot (`0..5`) for each `primary_tags` index. */
	slotByTag: ReadonlyMap<number, number>;
	/** Frequency-ordered tag indices with guaranteed-distinct slots for the top 6. */
	rankedTags: ReadonlyArray<{ tagIdx: number; count: number; slot: number }>;
}

/** Normalized surveyor plate coordinate (`A1`..`F4`) from `0..=65535` map coords. */
export function surveyorCoord(xRaw: number, yRaw: number): string {
	const nx = Math.max(0, Math.min(1, xRaw / 65535));
	const ny = Math.max(0, Math.min(1, yRaw / 65535));
	const col = Math.min(SURVEYOR_COLS.length - 1, Math.floor(nx * SURVEYOR_COLS.length));
	const row = Math.min(SURVEYOR_ROWS.length - 1, Math.floor(ny * SURVEYOR_ROWS.length));
	return `${SURVEYOR_COLS[col]}${SURVEYOR_ROWS[row]}`;
}

/**
 * Assigns guaranteed-distinct palette slots (`0..5`) to the top 6 most common
 * `primary_tags` on the current map so legend swatches never collide.
 */
export function buildTagColorSlots(primaryTags: readonly number[]): TagColorSlots {
	const counts = new Map<number, number>();
	for (const tagIdx of primaryTags) {
		if (tagIdx === 255) continue;
		counts.set(tagIdx, (counts.get(tagIdx) ?? 0) + 1);
	}
	const sorted = [...counts.entries()].sort((a, b) => b[1] - a[1] || a[0] - b[0]);
	const slotByTag = new Map<number, number>();
	const rankedTags: Array<{ tagIdx: number; count: number; slot: number }> = [];
	for (let rank = 0; rank < sorted.length; rank++) {
		const [tagIdx, count] = sorted[rank];
		const slot = rank % 6;
		slotByTag.set(tagIdx, slot);
		rankedTags.push({ tagIdx, count, slot });
	}
	return { slotByTag, rankedTags };
}

/** Centroid (`0..1`, `0..1`) for a legend tag, preferring its server region anchor. */
export function regionCentroidForTag(
	map: SoundMapResponse,
	tagIdx: number
): { nx: number; ny: number } | null {
	const label = map.tag_labels[tagIdx]?.trim().toLowerCase();
	if (label) {
		const region = map.regions.find((r) => r.label.trim().toLowerCase() === label);
		if (region) {
			return { nx: region.x / 65535, ny: region.y / 65535 };
		}
	}
	let sumX = 0;
	let sumY = 0;
	let count = 0;
	for (let i = 0; i < map.primary_tags.length; i++) {
		if (map.primary_tags[i] !== tagIdx) continue;
		sumX += map.xs[i] / 65535;
		sumY += map.ys[i] / 65535;
		count += 1;
	}
	if (count === 0) return null;
	return { nx: sumX / count, ny: sumY / count };
}

export function easeOutCubic(t: number): number {
	const clamped = Math.max(0, Math.min(1, t));
	return 1 - Math.pow(1 - clamped, 3);
}

export function prefersReducedMotion(): boolean {
	return (
		typeof window !== 'undefined' &&
		typeof window.matchMedia === 'function' &&
		window.matchMedia('(prefers-reduced-motion: reduce)').matches
	);
}

export function clampViewportPan(
	nextPanX: number,
	nextPanY: number,
	nextZoom: number,
	width: number,
	height: number
): { x: number; y: number } {
	const usableW = Math.max(1, width - MAP_PADDING_PX * 2);
	const usableH = Math.max(1, height - MAP_PADDING_PX * 2);
	const slack = 32;
	const maxPanX = Math.max(0, (usableW / 2) * Math.max(0, nextZoom - 1) + slack);
	const maxPanY = Math.max(0, (usableH / 2) * Math.max(0, nextZoom - 1) + slack);
	return {
		x: Math.max(-maxPanX, Math.min(maxPanX, nextPanX)),
		y: Math.max(-maxPanY, Math.min(maxPanY, nextPanY))
	};
}

export function computeCenterWorld(
	nx: number,
	ny: number,
	width: number,
	height: number,
	targetZoom: number
): MapCamera {
	const usableW = Math.max(1, width - MAP_PADDING_PX * 2);
	const usableH = Math.max(1, height - MAP_PADDING_PX * 2);
	const baseX = MAP_PADDING_PX + nx * usableW;
	const baseY = MAP_PADDING_PX + ny * usableH;
	const zoom = Math.min(MAP_MAX_ZOOM, Math.max(MAP_MIN_ZOOM, targetZoom));
	const clamped = clampViewportPan(
		-(baseX - width / 2) * zoom,
		-(baseY - height / 2) * zoom,
		zoom,
		width,
		height
	);
	return { zoom, panX: clamped.x, panY: clamped.y };
}

export function computeCenterIndex(
	map: SoundMapResponse,
	index: number,
	width: number,
	height: number,
	targetZoom: number
): MapCamera {
	return computeCenterWorld(
		map.xs[index] / 65535,
		map.ys[index] / 65535,
		width,
		height,
		targetZoom
	);
}

/** Computes a smooth framing camera enclosing all `indices` inside ~72% of the plate. */
export function computeFitIndices(
	map: SoundMapResponse,
	indices: readonly number[],
	width: number,
	height: number,
	maxZoom = 4.2
): MapCamera {
	if (indices.length === 0) return { zoom: 1, panX: 0, panY: 0 };
	if (indices.length === 1) return computeCenterIndex(map, indices[0], width, height, 2.2);

	let minNx = 1;
	let maxNx = 0;
	let minNy = 1;
	let maxNy = 0;
	for (const idx of indices) {
		const nx = map.xs[idx] / 65535;
		const ny = map.ys[idx] / 65535;
		if (nx < minNx) minNx = nx;
		if (nx > maxNx) maxNx = nx;
		if (ny < minNy) minNy = ny;
		if (ny > maxNy) maxNy = ny;
	}

	const usableW = Math.max(1, width - MAP_PADDING_PX * 2);
	const usableH = Math.max(1, height - MAP_PADDING_PX * 2);
	const spanW = Math.max(0.06, maxNx - minNx) * usableW;
	const spanH = Math.max(0.06, maxNy - minNy) * usableH;
	const fitZoom = Math.min((width * 0.72) / spanW, (height * 0.72) / spanH);
	const targetZoom = Math.min(maxZoom, Math.max(1, fitZoom));
	return computeCenterWorld((minNx + maxNx) / 2, (minNy + maxNy) / 2, width, height, targetZoom);
}

/** True when the mapped album at `index` satisfies the active tag and artist spotlight filters. */
export function matchesMapSpotlight(
	map: SoundMapResponse,
	index: number,
	requiredTagMask: number,
	spotlightArtistGroup: number | null
): boolean {
	if (requiredTagMask !== 0 && (map.curated_masks[index] & requiredTagMask) !== requiredTagMask) {
		return false;
	}
	if (spotlightArtistGroup !== null && map.artist_groups[index] !== spotlightArtistGroup) {
		return false;
	}
	return true;
}

export interface SleeveCache {
	request(albumId: string, artMissing: boolean): HTMLImageElement | null;
	getLoaded(albumId: string): HTMLImageElement | null;
	clear(): void;
	destroy(): void;
}

/**
 * Bounded LRU `HTMLImageElement` cache for deep-zoom (`>= 2.6x`) vinyl sleeves.
 * Strictly honors `artMissing` (never fires a request when missing).
 */
export function createSleeveCache(onLoad: () => void, maxEntries = 48): SleeveCache {
	const cache = new Map<string, HTMLImageElement>();
	const failed = new Set<string>();
	let destroyed = false;

	function detach(img: HTMLImageElement): void {
		img.onload = null;
		img.onerror = null;
	}

	function touch(albumId: string, img: HTMLImageElement): void {
		cache.delete(albumId);
		cache.set(albumId, img);
	}

	function evictIfNeeded(): void {
		while (cache.size >= maxEntries) {
			const oldestKey = cache.keys().next().value;
			if (oldestKey === undefined) break;
			const oldestImg = cache.get(oldestKey);
			if (oldestImg) detach(oldestImg);
			cache.delete(oldestKey);
		}
	}

	function clearEntries(): void {
		for (const img of cache.values()) {
			detach(img);
		}
		cache.clear();
		failed.clear();
	}

	return {
		request(albumId: string, artMissing: boolean): HTMLImageElement | null {
			if (destroyed || !albumId || artMissing || failed.has(albumId)) return null;
			const existing = cache.get(albumId);
			if (existing) {
				touch(albumId, existing);
				return existing.complete && existing.naturalWidth > 0 ? existing : null;
			}
			if (typeof Image === 'undefined') return null;

			evictIfNeeded();
			const img = new Image();
			img.decoding = 'async';
			img.onload = () => {
				if (destroyed) return;
				if (cache.get(albumId) === img && img.naturalWidth > 0) {
					onLoad();
				}
			};
			img.onerror = () => {
				if (destroyed) return;
				if (cache.get(albumId) === img) cache.delete(albumId);
				failed.add(albumId);
				if (failed.size > maxEntries * 4) {
					const oldest = failed.values().next().value;
					if (oldest !== undefined) failed.delete(oldest);
				}
			};
			cache.set(albumId, img);
			img.src = getApiUrl(preferredAlbumCoverPath(albumId, 250));
			return img.complete && img.naturalWidth > 0 ? img : null;
		},

		getLoaded(albumId: string): HTMLImageElement | null {
			if (destroyed) return null;
			const existing = cache.get(albumId);
			if (!existing || !existing.complete || existing.naturalWidth <= 0) return null;
			return existing;
		},

		clear(): void {
			clearEntries();
		},

		destroy(): void {
			destroyed = true;
			clearEntries();
		}
	};
}

/** Resolves theme-native CSS tokens for the 2D Sound Map canvas plate. */
export function resolveMapPalette(
	target: Element | null,
	resolvedTheme: string,
	highContrast: boolean
): MapPalette {
	const style = target && typeof getComputedStyle === 'function' ? getComputedStyle(target) : null;
	const read = (prop: string, fallback: string) => style?.getPropertyValue(prop).trim() || fallback;
	const isLight = resolvedTheme === 'light';

	const primary = read('--color-primary', 'currentColor');
	const secondary = read('--color-secondary', primary);
	const info = read('--color-info', secondary);
	const warning = read('--color-warning', primary);
	const success = read('--color-success', secondary);
	const error = read('--color-error', warning);
	const muted = read('--dn-muted', 'currentColor');
	const edge = read('--dn-edge', muted);
	const covers = [
		read('--color-cover-1', primary),
		read('--color-cover-2', secondary),
		read('--color-cover-3', info),
		read('--color-cover-4', warning),
		read('--color-cover-5', success),
		read('--color-cover-6', error),
		read('--color-cover-7', edge)
	];

	return {
		bg: isLight
			? read('--color-base-200', read('--color-base-100', 'Canvas'))
			: read('--dn-vinyl', read('--color-base-100', 'Canvas')),
		grid: read('--dn-line', muted),
		edge,
		text: read('--color-base-content', 'CanvasText'),
		muted,
		secondary,
		primary,
		info,
		warning,
		success,
		error,
		tags: [primary, secondary, info, warning, success, error],
		covers,
		isLight,
		highContrast,
		monoFont: read('--font-mono', 'monospace')
	};
}

/** Deterministic decade bucket index (`0..5`) or `null` when unknown (`year <= 0`). */
export function eraDecadeBucket(year: number | undefined | null): number | null {
	if (!year || year <= 0) return null;
	if (year < 1980) return 0;
	if (year < 1990) return 1;
	if (year < 2000) return 2;
	if (year < 2010) return 3;
	if (year < 2020) return 4;
	return 5;
}

/** Semantic Mastering DR bucket for the DR lens. */
export function drLensBucket(
	dr: number | undefined | null
): 'dynamic' | 'balanced' | 'loud' | 'unknown' {
	if (dr == null || !Number.isFinite(dr)) return 'unknown';
	if (dr >= 10) return 'dynamic';
	if (dr >= 7) return 'balanced';
	return 'loud';
}

/** Deterministic two-tone cover palette indices for `art_missing` sleeve placeholders. */
export function placeholderCoverPair(albumId: string, count: number): [number, number] {
	let hash = 2166136261;
	for (let i = 0; i < albumId.length; i++) {
		hash ^= albumId.charCodeAt(i);
		hash = Math.imul(hash, 16777619);
	}
	const safeCount = Math.max(2, count);
	const a = (hash >>> 0) % safeCount;
	const b = (a + 1 + ((hash >>> 8) % (safeCount - 1))) % safeCount;
	return [a, b];
}

/** Radius in CSS pixels for the 2D Track-Level Explosion constellation around an album point. */
export function explodedConstellationRadius(zoom: number): number {
	return Math.min(76, Math.max(36, 30 + zoom * 6));
}

/** Projects a single track in an exploded album constellation to canvas CSS pixels. */
export function explodedTrackScreenPos(
	albumPt: { x: number; y: number },
	track: Pick<SoundMapAlbumTrackPoint, 'dx' | 'dy'>,
	zoom: number
): { x: number; y: number } {
	const r = explodedConstellationRadius(zoom);
	return {
		x: albumPt.x + track.dx * r,
		y: albumPt.y + track.dy * r
	};
}

/** Finds the nearest exploded track point to `(px, py)` within `maxRadius`, or null. */
export function findNearestExplodedTrack(
	albumPt: { x: number; y: number },
	tracks: readonly SoundMapAlbumTrackPoint[],
	zoom: number,
	px: number,
	py: number,
	maxRadius: number
): SoundMapAlbumTrackPoint | null {
	let best: SoundMapAlbumTrackPoint | null = null;
	let bestDistSq = maxRadius * maxRadius;
	for (const track of tracks) {
		const pt = explodedTrackScreenPos(albumPt, track, zoom);
		const dx = pt.x - px;
		const dy = pt.y - py;
		const d2 = dx * dx + dy * dy;
		if (d2 <= bestDistSq) {
			bestDistSq = d2;
			best = track;
		}
	}
	return best;
}

/** Projects normalized map coordinates to canvas CSS pixels. */
export function projectAlbumPoint(
	map: SoundMapResponse,
	index: number,
	vp: MapViewport
): { x: number; y: number } {
	const usableW = Math.max(1, vp.width - MAP_PADDING_PX * 2);
	const usableH = Math.max(1, vp.height - MAP_PADDING_PX * 2);
	const cx = vp.width / 2;
	const cy = vp.height / 2;
	const baseX = MAP_PADDING_PX + (map.xs[index] / 65535) * usableW;
	const baseY = MAP_PADDING_PX + (map.ys[index] / 65535) * usableH;
	return {
		x: cx + (baseX - cx) * vp.zoom + vp.panX,
		y: cy + (baseY - cy) * vp.zoom + vp.panY
	};
}

/** Finds the nearest album index to `(px, py)` within `maxRadius`, respecting active spotlight. */
export function findNearestAlbumIndex(
	map: SoundMapResponse,
	vp: MapViewport,
	px: number,
	py: number,
	maxRadius: number,
	spotlight?: MapSpotlightFilter
): number | null {
	const hasSpotlight =
		spotlight !== undefined &&
		(spotlight.requiredTagMask !== 0 || spotlight.spotlightArtistGroup !== null);
	let bestIdx: number | null = null;
	let bestDistSq = maxRadius * maxRadius;
	for (let i = 0; i < map.album_ids.length; i++) {
		if (
			hasSpotlight &&
			!matchesMapSpotlight(map, i, spotlight.requiredTagMask, spotlight.spotlightArtistGroup)
		) {
			continue;
		}
		const pt = projectAlbumPoint(map, i, vp);
		const dx = pt.x - px;
		const dy = pt.y - py;
		const d2 = dx * dx + dy * dy;
		if (d2 <= bestDistSq) {
			bestDistSq = d2;
			bestIdx = i;
		}
	}
	return bestIdx;
}

/** Finds the nearest plotted journey stop circle to `(px, py)` within `maxRadius`, or null. */
export function findNearestJourneyStopId(
	map: SoundMapResponse,
	vp: MapViewport,
	journeyAlbumIds: readonly string[],
	albumIndexById: ReadonlyMap<string, number>,
	px: number,
	py: number,
	maxRadius: number
): string | null {
	let bestId: string | null = null;
	let bestDistSq = maxRadius * maxRadius;
	for (const albumId of journeyAlbumIds) {
		const idx = albumIndexById.get(albumId);
		if (idx === undefined) continue;
		const pt = projectAlbumPoint(map, idx, vp);
		const dx = pt.x - px;
		const dy = pt.y - py;
		const d2 = dx * dx + dy * dy;
		if (d2 <= bestDistSq) {
			bestDistSq = d2;
			bestId = albumId;
		}
	}
	return bestId;
}

/** Finds the closest directional neighbor for arrow-key navigation, respecting active spotlight. */
export function findDirectionalAlbumIndex(
	map: SoundMapResponse,
	curIdx: number,
	dirX: number,
	dirY: number,
	spotlight?: MapSpotlightFilter
): number {
	const hasSpotlight =
		spotlight !== undefined &&
		(spotlight.requiredTagMask !== 0 || spotlight.spotlightArtistGroup !== null);
	const curX = map.xs[curIdx];
	const curY = map.ys[curIdx];
	let bestIdx: number | null = null;
	let bestScore = Infinity;

	for (let i = 0; i < map.album_ids.length; i++) {
		if (i === curIdx) continue;
		if (
			hasSpotlight &&
			!matchesMapSpotlight(map, i, spotlight.requiredTagMask, spotlight.spotlightArtistGroup)
		) {
			continue;
		}
		const dx = map.xs[i] - curX;
		const dy = map.ys[i] - curY;
		const along = dx * dirX + dy * dirY;
		if (along <= 0) continue;
		const perp = Math.abs(dx * dirY - dy * dirX);
		const score = along + perp * 2.2;
		if (score < bestScore) {
			bestScore = score;
			bestIdx = i;
		}
	}
	return bestIdx ?? curIdx;
}
