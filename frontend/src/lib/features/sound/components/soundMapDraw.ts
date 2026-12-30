import type {
	SoundMapAlbumDetail,
	SoundMapAlbumTrackPoint,
	SoundMapResponse,
	TasteDriftEra
} from '../queries/soundQueries.svelte';
import {
	drLensBucket,
	eraDecadeBucket,
	explodedConstellationRadius,
	explodedTrackScreenPos,
	MAP_LABEL_ZOOM_THRESHOLD,
	MAP_MAX_ZOOM,
	MAP_MIN_ZOOM,
	MAP_PADDING_PX,
	MAP_SLEEVE_LARGE_ZOOM,
	MAP_SLEEVE_ZOOM_THRESHOLD,
	matchesMapSpotlight,
	placeholderCoverPair,
	SURVEYOR_COLS,
	SURVEYOR_ROWS,
	type MapLens
} from './soundMapAtlas';

export { MAP_LABEL_ZOOM_THRESHOLD, MAP_MAX_ZOOM, MAP_MIN_ZOOM, MAP_PADDING_PX };

export interface MapPalette {
	bg: string;
	grid: string;
	edge: string;
	text: string;
	muted: string;
	secondary: string;
	primary: string;
	info: string;
	warning: string;
	success: string;
	error: string;
	tags: string[];
	covers: string[];
	isLight: boolean;
	highContrast: boolean;
	monoFont: string;
}

export interface MapViewport {
	width: number;
	height: number;
	zoom: number;
	panX: number;
	panY: number;
}

export interface LabelBox {
	x1: number;
	y1: number;
	x2: number;
	y2: number;
}

export interface MapDrawInput {
	ctx: CanvasRenderingContext2D;
	viewport: MapViewport;
	palette: MapPalette;
	map: SoundMapResponse;
	albumIndexById: ReadonlyMap<string, number>;
	tagSlotByIdx: ReadonlyMap<number, number>;
	mode: 'pan' | 'lasso' | 'pin';
	lens: MapLens;
	selectedAlbumId: string | null;
	requiredTagMask: number;
	spotlightArtistGroup: number | null;
	lassoAlbumIds: ReadonlySet<string>;
	pinAAlbumId: string | null;
	pinBAlbumId: string | null;
	journeyAlbumIds: readonly string[];
	driftEras?: readonly TasteDriftEra[];
	explodedAlbumId?: string | null;
	explodedTracks?: readonly SoundMapAlbumTrackPoint[];
	hoveredExplodedTrackId?: string | null;
	auditioningTrackId?: string | null;
	detailByAlbumId: ReadonlyMap<string, SoundMapAlbumDetail>;
	sleeveAlbumIds: ReadonlySet<string>;
	getSleeveImage: (albumId: string) => HTMLImageElement | null;
	nowPlayingIndex: number | null;
	nextQueuedIndex: number | null;
	hoveredIndex: number | null;
	pinPreviewPoint: { x: number; y: number } | null;
	lassoPath: readonly { x: number; y: number }[];
}

export function worldToScreen(nx: number, ny: number, vp: MapViewport): { x: number; y: number } {
	const usableW = Math.max(1, vp.width - MAP_PADDING_PX * 2);
	const usableH = Math.max(1, vp.height - MAP_PADDING_PX * 2);
	const cx = vp.width / 2;
	const cy = vp.height / 2;
	const baseX = MAP_PADDING_PX + nx * usableW;
	const baseY = MAP_PADDING_PX + ny * usableH;
	return {
		x: cx + (baseX - cx) * vp.zoom + vp.panX,
		y: cy + (baseY - cy) * vp.zoom + vp.panY
	};
}

export function albumScreenPos(
	map: SoundMapResponse,
	index: number,
	vp: MapViewport
): { x: number; y: number } {
	return worldToScreen(map.xs[index] / 65535, map.ys[index] / 65535, vp);
}

export function dotRadius(trackCount: number, zoom: number): number {
	const base = 3.2 + Math.min(4.2, Math.sqrt(Math.max(1, trackCount)) * 0.7);
	return zoom >= MAP_LABEL_ZOOM_THRESHOLD ? Math.max(4, base) : base;
}

export function pointInPolygon(
	x: number,
	y: number,
	poly: readonly { x: number; y: number }[]
): boolean {
	let inside = false;
	for (let i = 0, j = poly.length - 1; i < poly.length; j = i++) {
		const xi = poly[i].x;
		const yi = poly[i].y;
		const xj = poly[j].x;
		const yj = poly[j].y;
		const intersects = yi > y !== yj > y && x < ((xj - xi) * (y - yi)) / (yj - yi || 1e-6) + xi;
		if (intersects) inside = !inside;
	}
	return inside;
}

/** Axis-aligned overlap check with optional gutter padding in CSS pixels. */
export function boxesOverlap(a: LabelBox, b: LabelBox, gutter = 3): boolean {
	return !(
		a.x2 + gutter < b.x1 ||
		a.x1 - gutter > b.x2 ||
		a.y2 + gutter < b.y1 ||
		a.y1 - gutter > b.y2
	);
}

/** Attempts to claim `box` in the shared collision registry; returns false if occupied. */
export function tryReserveLabelBox(placed: LabelBox[], box: LabelBox, gutter = 3): boolean {
	if (placed.some((other) => boxesOverlap(box, other, gutter))) {
		return false;
	}
	placed.push(box);
	return true;
}

interface PlateGeometry {
	rx: number;
	ry: number;
	boxW: number;
	boxH: number;
	padX: number;
	box: LabelBox;
}

function measureLabelPlate(
	ctx: CanvasRenderingContext2D,
	text: string,
	x: number,
	y: number,
	align: 'left' | 'center',
	vp: MapViewport,
	font: string
): PlateGeometry {
	ctx.font = font;
	const padX = 5;
	const boxH = 16;
	const tw = Math.ceil(ctx.measureText(text).width);
	const boxW = tw + padX * 2;
	let rx = align === 'center' ? x - boxW / 2 : x;
	let ry = y - boxH / 2;
	rx = Math.max(6, Math.min(vp.width - boxW - 6, rx));
	ry = Math.max(6, Math.min(vp.height - boxH - 6, ry));
	return {
		rx,
		ry,
		boxW,
		boxH,
		padX,
		box: { x1: rx, y1: ry, x2: rx + boxW, y2: ry + boxH }
	};
}

function paintLabelPlate(
	ctx: CanvasRenderingContext2D,
	text: string,
	geom: PlateGeometry,
	pal: MapPalette,
	borderColor: string,
	textColor: string,
	font: string
): void {
	ctx.font = font;
	ctx.fillStyle = pal.bg;
	ctx.fillRect(geom.rx, geom.ry, geom.boxW, geom.boxH);
	ctx.strokeStyle = borderColor;
	ctx.lineWidth = 1;
	ctx.strokeRect(geom.rx + 0.5, geom.ry + 0.5, geom.boxW - 1, geom.boxH - 1);

	ctx.fillStyle = textColor;
	ctx.textAlign = 'left';
	ctx.textBaseline = 'middle';
	ctx.fillText(text, geom.rx + geom.padX, geom.ry + geom.boxH / 2);
}

function drawLabelPlate(
	ctx: CanvasRenderingContext2D,
	text: string,
	x: number,
	y: number,
	align: 'left' | 'center',
	vp: MapViewport,
	pal: MapPalette,
	borderColor: string,
	textColor: string,
	font: string
): LabelBox {
	const geom = measureLabelPlate(ctx, text, x, y, align, vp, font);
	paintLabelPlate(ctx, text, geom, pal, borderColor, textColor, font);
	return geom.box;
}

function drawSegmentChevron(
	ctx: CanvasRenderingContext2D,
	x1: number,
	y1: number,
	x2: number,
	y2: number,
	color: string,
	size = 5,
	lineWidth = 1.5
) {
	const dx = x2 - x1;
	const dy = y2 - y1;
	const len = Math.hypot(dx, dy);
	if (len < 24) return;
	const mx = (x1 + x2) / 2;
	const my = (y1 + y2) / 2;
	const ux = dx / len;
	const uy = dy / len;
	const tipX = mx + ux * (size * 0.55);
	const tipY = my + uy * (size * 0.55);
	const baseX = mx - ux * (size * 0.45);
	const baseY = my - uy * (size * 0.45);

	ctx.save();
	ctx.strokeStyle = color;
	ctx.lineWidth = lineWidth;
	ctx.lineCap = 'round';
	ctx.lineJoin = 'round';
	ctx.setLineDash([]);
	ctx.beginPath();
	ctx.moveTo(baseX - uy * size * 0.65, baseY + ux * size * 0.65);
	ctx.lineTo(tipX, tipY);
	ctx.lineTo(baseX + uy * size * 0.65, baseY - ux * size * 0.65);
	ctx.stroke();
	ctx.restore();
}

function drawSurveyorGrid(ctx: CanvasRenderingContext2D, vp: MapViewport, pal: MapPalette) {
	const { width, height } = vp;
	ctx.save();
	ctx.font = `600 9px ${pal.monoFont}`;
	ctx.fillStyle = pal.muted;
	ctx.strokeStyle = pal.grid;
	ctx.lineWidth = 1;
	ctx.textAlign = 'center';
	ctx.textBaseline = 'middle';

	const colCount = SURVEYOR_COLS.length;
	for (let c = 0; c < colCount; c++) {
		const x0 = worldToScreen(c / colCount, 0, vp).x;
		const x1 = worldToScreen((c + 1) / colCount, 0, vp).x;
		if (c > 0 && x0 >= 24 && x0 <= width - 24) {
			ctx.beginPath();
			ctx.moveTo(Math.round(x0) + 0.5, 4);
			ctx.lineTo(Math.round(x0) + 0.5, 9);
			ctx.stroke();
		}
		const vis0 = Math.max(24, x0);
		const vis1 = Math.min(width - 24, x1);
		if (vis1 - vis0 >= 18) {
			ctx.fillText(SURVEYOR_COLS[c], (vis0 + vis1) / 2, 12);
		}
	}

	const rowCount = SURVEYOR_ROWS.length;
	for (let r = 0; r < rowCount; r++) {
		const y0 = worldToScreen(0, r / rowCount, vp).y;
		const y1 = worldToScreen(0, (r + 1) / rowCount, vp).y;
		if (r > 0 && y0 >= 24 && y0 <= height - 24) {
			ctx.beginPath();
			ctx.moveTo(4, Math.round(y0) + 0.5);
			ctx.lineTo(9, Math.round(y0) + 0.5);
			ctx.stroke();
		}
		const vis0 = Math.max(24, y0);
		const vis1 = Math.min(height - 24, y1);
		if (vis1 - vis0 >= 18) {
			ctx.fillText(SURVEYOR_ROWS[r], 12, (vis0 + vis1) / 2);
		}
	}
	ctx.restore();
}

/** Two-tone archival vinyl sleeve placeholder for `art_missing` albums at deep zoom. */
function drawSleevePlaceholder(
	ctx: CanvasRenderingContext2D,
	albumId: string,
	rx: number,
	ry: number,
	size: number,
	pal: MapPalette
): void {
	const [idxA, idxB] = placeholderCoverPair(albumId, pal.covers.length);
	const toneA = pal.covers[idxA] ?? pal.edge;
	const toneB = pal.covers[idxB] ?? pal.secondary;

	ctx.save();
	ctx.fillStyle = toneA;
	ctx.fillRect(rx, ry, size, size);

	// Diagonal print split
	ctx.fillStyle = toneB;
	ctx.beginPath();
	ctx.moveTo(rx, ry + size);
	ctx.lineTo(rx + size, ry);
	ctx.lineTo(rx + size, ry + size);
	ctx.closePath();
	ctx.fill();

	// Center vinyl spindle mark
	const cx = rx + size / 2;
	const cy = ry + size / 2;
	ctx.fillStyle = pal.bg;
	ctx.beginPath();
	ctx.arc(cx, cy, Math.max(2.5, size * 0.16), 0, Math.PI * 2);
	ctx.fill();
	ctx.strokeStyle = pal.edge;
	ctx.lineWidth = 1;
	ctx.stroke();
	ctx.restore();
}

interface AlbumVisualStyle {
	fill: string;
	hollow: boolean;
	radiusBoost: number;
}

function resolveAlbumStyle(
	map: SoundMapResponse,
	index: number,
	lens: MapLens,
	tagSlotByIdx: ReadonlyMap<number, number>,
	pal: MapPalette
): AlbumVisualStyle {
	if (lens === 'footprint') {
		const plays = map.user_play_counts?.[index] ?? 0;
		if (plays <= 0) {
			return { fill: pal.muted, hollow: true, radiusBoost: 0 };
		}
		const heavy = plays >= 8;
		return {
			fill: heavy ? pal.primary : pal.secondary,
			hollow: false,
			radiusBoost: heavy ? 1.2 : 0.4
		};
	}

	if (lens === 'dr') {
		const bucket = drLensBucket(map.album_dr_scores?.[index]);
		if (bucket === 'dynamic') return { fill: pal.success, hollow: false, radiusBoost: 0.4 };
		if (bucket === 'balanced') return { fill: pal.info, hollow: false, radiusBoost: 0 };
		if (bucket === 'loud') return { fill: pal.warning, hollow: false, radiusBoost: 0.4 };
		return { fill: pal.muted, hollow: true, radiusBoost: 0 };
	}

	if (lens === 'era') {
		const bucket = eraDecadeBucket(map.release_years?.[index]);
		if (bucket === null) {
			return { fill: pal.muted, hollow: true, radiusBoost: 0 };
		}
		return {
			fill: pal.tags[bucket % pal.tags.length],
			hollow: false,
			radiusBoost: 0
		};
	}

	// Default 'terrain' lens
	const tagIdx = map.primary_tags[index];
	const colorSlot = tagSlotByIdx.get(tagIdx) ?? tagIdx % pal.tags.length;
	return {
		fill: tagIdx === 255 ? pal.muted : pal.tags[colorSlot % pal.tags.length],
		hollow: false,
		radiusBoost: 0
	};
}

/** Pure stateless 2D archival vinyl-atlas render pass for SoundMapCanvas. */
export function renderSoundMap(input: MapDrawInput): void {
	const {
		ctx,
		viewport: vp,
		palette: pal,
		map,
		albumIndexById,
		tagSlotByIdx,
		mode,
		lens,
		selectedAlbumId,
		requiredTagMask,
		spotlightArtistGroup,
		lassoAlbumIds,
		pinAAlbumId,
		pinBAlbumId,
		journeyAlbumIds,
		driftEras = [],
		explodedAlbumId = null,
		explodedTracks = [],
		hoveredExplodedTrackId = null,
		auditioningTrackId = null,
		detailByAlbumId,
		sleeveAlbumIds,
		getSleeveImage,
		nowPlayingIndex,
		nextQueuedIndex,
		hoveredIndex,
		pinPreviewPoint,
		lassoPath
	} = input;
	const { width, height, zoom } = vp;
	const { monoFont } = pal;

	// Shared collision registry across NOW/NEXT, Hover, Drift eras, Artist years, Region labels & Zoom titles.
	const placedLabelBoxes: LabelBox[] = [];

	// 1. Flat theme-native surveyor plate background
	ctx.fillStyle = pal.bg;
	ctx.fillRect(0, 0, width, height);

	// 2. 1px registration dot-matrix
	ctx.fillStyle = pal.grid;
	const spacing = 28;
	for (let gx = spacing; gx < width; gx += spacing) {
		for (let gy = spacing; gy < height; gy += spacing) {
			ctx.fillRect(gx, gy, 1, 1);
		}
	}

	// 3. Corner + crop ticks & Surveyor Coordinate Grid (A..F top, 1..4 left)
	ctx.strokeStyle = pal.edge;
	ctx.lineWidth = 1;
	const tick = 8;
	const margin = 14;
	for (const [tx, ty] of [
		[margin, margin],
		[width - margin, margin],
		[margin, height - margin],
		[width - margin, height - margin]
	]) {
		ctx.beginPath();
		ctx.moveTo(tx - tick / 2, ty);
		ctx.lineTo(tx + tick / 2, ty);
		ctx.moveTo(tx, ty - tick / 2);
		ctx.lineTo(tx, ty + tick / 2);
		ctx.stroke();
	}
	drawSurveyorGrid(ctx, vp, pal);

	// 4. Album dots + collect deep-zoom sleeves (>= 2.6x, including cohesive 2-tone placeholders for art_missing)
	const hasSpotlight = requiredTagMask !== 0 || spotlightArtistGroup !== null;
	const useSquares = zoom >= MAP_LABEL_ZOOM_THRESHOLD;
	const sleeveSize =
		zoom >= MAP_SLEEVE_LARGE_ZOOM ? 30 : zoom >= MAP_SLEEVE_ZOOM_THRESHOLD ? 24 : 0;
	const dotOutlineWidth = pal.highContrast ? 2 : 1;

	interface PendingSleeve {
		albumId: string;
		x: number;
		y: number;
		img: HTMLImageElement | null;
		isSelected: boolean;
		isLassoed: boolean;
	}
	const pendingSleeves: PendingSleeve[] = [];
	const drawnSleeveIds = new Set<string>();

	for (let i = 0; i < map.album_ids.length; i++) {
		const pt = albumScreenPos(map, i, vp);
		if (pt.x < -20 || pt.x > width + 20 || pt.y < -20 || pt.y > height + 20) continue;

		const albumId = map.album_ids[i];
		const inSpotlight =
			!hasSpotlight || matchesMapSpotlight(map, i, requiredTagMask, spotlightArtistGroup);
		const isSelected = albumId === selectedAlbumId;
		const isLassoed = lassoAlbumIds.has(albumId);
		const style = resolveAlbumStyle(map, i, lens, tagSlotByIdx, pal);
		const r = dotRadius(map.track_counts[i] ?? 1, zoom) + style.radiusBoost;

		if (!inSpotlight) {
			ctx.strokeStyle = pal.grid;
			ctx.lineWidth = 1;
			if (useSquares) {
				ctx.strokeRect(pt.x - 3.5, pt.y - 3.5, 7, 7);
			} else {
				ctx.beginPath();
				ctx.arc(pt.x, pt.y, Math.max(2.5, r * 0.78), 0, Math.PI * 2);
				ctx.stroke();
			}
			continue;
		}

		// Show real album art or cohesive 2-tone sleeve placeholder at deep zoom in Terrain lens.
		if (sleeveSize > 0 && lens === 'terrain' && sleeveAlbumIds.has(albumId)) {
			const detail = detailByAlbumId.get(albumId);
			if (detail) {
				const img = detail.art_missing ? null : getSleeveImage(albumId);
				if (img || detail.art_missing) {
					pendingSleeves.push({ albumId, x: pt.x, y: pt.y, img, isSelected, isLassoed });
					drawnSleeveIds.add(albumId);
					continue;
				}
			}
		}

		const activeFill = isLassoed ? pal.primary : style.fill;
		if (style.hollow && !isLassoed) {
			ctx.strokeStyle = isSelected ? pal.text : activeFill;
			ctx.lineWidth = isSelected ? 2 : 1.25;
			if (useSquares) {
				ctx.strokeRect(pt.x - 4, pt.y - 4, 8, 8);
			} else {
				ctx.beginPath();
				ctx.arc(pt.x, pt.y, isSelected ? r + 1.5 : r, 0, Math.PI * 2);
				ctx.stroke();
			}
			continue;
		}

		ctx.fillStyle = activeFill;
		if (useSquares) {
			ctx.fillRect(pt.x - 4, pt.y - 4, 8, 8);
			if (isSelected) {
				ctx.strokeStyle = pal.bg;
				ctx.lineWidth = 4;
				ctx.strokeRect(pt.x - 5.5, pt.y - 5.5, 11, 11);
				ctx.strokeStyle = pal.text;
				ctx.lineWidth = 2;
				ctx.strokeRect(pt.x - 5.5, pt.y - 5.5, 11, 11);
			} else if (pal.isLight || pal.highContrast || isLassoed) {
				ctx.strokeStyle = pal.text;
				ctx.lineWidth = dotOutlineWidth;
				ctx.strokeRect(pt.x - 4, pt.y - 4, 8, 8);
			}
		} else {
			const radius = isSelected ? r + 1.5 : r;
			ctx.beginPath();
			ctx.arc(pt.x, pt.y, radius, 0, Math.PI * 2);
			ctx.fill();
			if (isSelected) {
				ctx.strokeStyle = pal.bg;
				ctx.lineWidth = 4;
				ctx.beginPath();
				ctx.arc(pt.x, pt.y, radius + 2, 0, Math.PI * 2);
				ctx.stroke();
				ctx.strokeStyle = pal.text;
				ctx.lineWidth = 2;
				ctx.beginPath();
				ctx.arc(pt.x, pt.y, radius + 2, 0, Math.PI * 2);
				ctx.stroke();
			} else if (pal.isLight || pal.highContrast || isLassoed) {
				ctx.strokeStyle = pal.text;
				ctx.lineWidth = dotOutlineWidth;
				ctx.stroke();
			}
		}
	}

	// 5. Deep-zoom square album sleeves & cohesive 2-tone placeholders (selected sleeve last on top)
	if (pendingSleeves.length > 0 && sleeveSize > 0) {
		pendingSleeves.sort((a, b) => Number(a.isSelected) - Number(b.isSelected));
		const half = sleeveSize / 2;
		for (const item of pendingSleeves) {
			const rx = Math.round(item.x - half);
			const ry = Math.round(item.y - half);
			if (item.img) {
				const nw = item.img.naturalWidth || item.img.width;
				const nh = item.img.naturalHeight || item.img.height;
				if (nw > 0 && nh > 0) {
					const side = Math.min(nw, nh);
					ctx.drawImage(
						item.img,
						(nw - side) / 2,
						(nh - side) / 2,
						side,
						side,
						rx,
						ry,
						sleeveSize,
						sleeveSize
					);
				} else {
					drawSleevePlaceholder(ctx, item.albumId, rx, ry, sleeveSize, pal);
				}
			} else {
				drawSleevePlaceholder(ctx, item.albumId, rx, ry, sleeveSize, pal);
			}
			if (item.isSelected) {
				ctx.strokeStyle = pal.bg;
				ctx.lineWidth = 4;
				ctx.strokeRect(rx - 1, ry - 1, sleeveSize + 2, sleeveSize + 2);
				ctx.strokeStyle = pal.text;
				ctx.lineWidth = 2;
				ctx.strokeRect(rx - 1, ry - 1, sleeveSize + 2, sleeveSize + 2);
			} else if (item.isLassoed) {
				ctx.strokeStyle = pal.primary;
				ctx.lineWidth = 2;
				ctx.strokeRect(rx, ry, sleeveSize, sleeveSize);
			} else {
				ctx.strokeStyle = pal.edge;
				ctx.lineWidth = 1;
				ctx.strokeRect(rx + 0.5, ry + 0.5, sleeveSize - 1, sleeveSize - 1);
			}
		}
	}

	// 6. High-priority Live "Now Playing" + NEXT plates (reserved FIRST in placedLabelBoxes so region labels never overlap them)
	interface DeferredPlate {
		text: string;
		geom: PlateGeometry;
		borderColor: string;
		textColor: string;
		font: string;
	}
	const priorityPlates: DeferredPlate[] = [];

	if (nowPlayingIndex !== null) {
		const nowPt = albumScreenPos(map, nowPlayingIndex, vp);
		const nowIsSleeve = drawnSleeveIds.has(map.album_ids[nowPlayingIndex]);
		if (nextQueuedIndex !== null) {
			const nextPt = albumScreenPos(map, nextQueuedIndex, vp);
			ctx.save();
			ctx.strokeStyle = pal.secondary;
			ctx.lineWidth = 1;
			ctx.setLineDash([4, 4]);
			ctx.beginPath();
			ctx.moveTo(nowPt.x, nowPt.y);
			ctx.lineTo(nextPt.x, nextPt.y);
			ctx.stroke();
			ctx.restore();

			const nextVisible = nextPt.x >= 0 && nextPt.x <= width && nextPt.y >= 0 && nextPt.y <= height;
			if (nextVisible) {
				const nextIsSleeve = drawnSleeveIds.has(map.album_ids[nextQueuedIndex]);
				const nextRing = nextIsSleeve ? sleeveSize / 2 + 4 : 7.5;
				ctx.strokeStyle = pal.edge;
				ctx.lineWidth = 1.5;
				ctx.beginPath();
				ctx.arc(nextPt.x, nextPt.y, nextRing, 0, Math.PI * 2);
				ctx.stroke();
				const nextOffset = nextIsSleeve ? sleeveSize / 2 + 14 : 18;
				const nextPlateY =
					nextPt.y < nextOffset + 12 ? nextPt.y + nextOffset : nextPt.y - nextOffset;
				const nextFont = `700 9px ${monoFont}`;
				const nextGeom = measureLabelPlate(
					ctx,
					'NEXT',
					nextPt.x,
					nextPlateY,
					'center',
					vp,
					nextFont
				);
				if (tryReserveLabelBox(placedLabelBoxes, nextGeom.box, 4)) {
					priorityPlates.push({
						text: 'NEXT',
						geom: nextGeom,
						borderColor: pal.edge,
						textColor: pal.muted,
						font: nextFont
					});
				}
			}
		}

		const nowVisible =
			nowPt.x >= -24 && nowPt.x <= width + 24 && nowPt.y >= -24 && nowPt.y <= height + 24;
		if (nowVisible) {
			const rInner = nowIsSleeve ? sleeveSize / 2 + 4 : 9;
			const rOuter = nowIsSleeve ? sleeveSize / 2 + 9 : 14;
			ctx.strokeStyle = pal.secondary;
			ctx.lineWidth = 1.5;
			ctx.beginPath();
			ctx.arc(nowPt.x, nowPt.y, rInner, 0, Math.PI * 2);
			ctx.stroke();
			ctx.beginPath();
			ctx.arc(nowPt.x, nowPt.y, rOuter, 0, Math.PI * 2);
			ctx.stroke();
			const nowOffset = rOuter + 10;
			const nowPlateY = nowPt.y < nowOffset + 12 ? nowPt.y + nowOffset : nowPt.y - nowOffset;
			const nowFont = `700 9px ${monoFont}`;
			const nowGeom = measureLabelPlate(ctx, 'NOW', nowPt.x, nowPlateY, 'center', vp, nowFont);
			// NOW always renders and claims its collision box before lower-priority labels.
			placedLabelBoxes.push(nowGeom.box);
			priorityPlates.push({
				text: 'NOW',
				geom: nowGeom,
				borderColor: pal.secondary,
				textColor: pal.secondary,
				font: nowFont
			});
		}
	}

	// 7. Optional Private Taste-Drift Era Trail overlay
	if (driftEras.length > 0) {
		const eraPts = driftEras.map((era) => ({
			era,
			pt: worldToScreen(era.x / 65535, era.y / 65535, vp)
		}));

		if (eraPts.length >= 2) {
			ctx.save();
			ctx.strokeStyle = pal.secondary;
			ctx.lineWidth = 2;
			ctx.setLineDash([6, 4]);
			ctx.beginPath();
			ctx.moveTo(eraPts[0].pt.x, eraPts[0].pt.y);
			for (let k = 1; k < eraPts.length; k++) {
				ctx.lineTo(eraPts[k].pt.x, eraPts[k].pt.y);
			}
			ctx.stroke();
			ctx.restore();

			for (let k = 1; k < eraPts.length; k++) {
				drawSegmentChevron(
					ctx,
					eraPts[k - 1].pt.x,
					eraPts[k - 1].pt.y,
					eraPts[k].pt.x,
					eraPts[k].pt.y,
					pal.secondary,
					5.5,
					1.75
				);
			}
		}

		const eraFont = `700 9px ${monoFont}`;
		for (let k = 0; k < eraPts.length; k++) {
			const { era, pt } = eraPts[k];
			if (pt.x < -16 || pt.x > width + 16 || pt.y < -16 || pt.y > height + 16) continue;
			const isLatest = k === eraPts.length - 1;
			ctx.fillStyle = isLatest ? pal.secondary : pal.bg;
			ctx.strokeStyle = pal.secondary;
			ctx.lineWidth = 2;
			ctx.beginPath();
			ctx.arc(pt.x, pt.y, isLatest ? 6 : 5, 0, Math.PI * 2);
			ctx.fill();
			ctx.stroke();

			const plateY = pt.y < 32 ? pt.y + 18 : pt.y - 18;
			const geom = measureLabelPlate(ctx, era.label, pt.x, plateY, 'center', vp, eraFont);
			if (tryReserveLabelBox(placedLabelBoxes, geom.box, 3)) {
				paintLabelPlate(ctx, era.label, geom, pal, pal.secondary, pal.text, eraFont);
			}
		}
	}

	// 8. Chronological Artist Evolution Constellation when Artist spread is active
	if (spotlightArtistGroup !== null) {
		const dated: Array<{ x: number; y: number; year: number; albumId: string }> = [];
		for (let i = 0; i < map.album_ids.length; i++) {
			if (map.artist_groups[i] !== spotlightArtistGroup) continue;
			const albumId = map.album_ids[i];
			const year = detailByAlbumId.get(albumId)?.year ?? (map.release_years?.[i] || undefined);
			if (!year) continue;
			const pt = albumScreenPos(map, i, vp);
			dated.push({ x: pt.x, y: pt.y, year, albumId });
		}
		dated.sort((a, b) => a.year - b.year || a.albumId.localeCompare(b.albumId));

		if (dated.length >= 2) {
			ctx.save();
			ctx.strokeStyle = pal.secondary;
			ctx.lineWidth = 1;
			ctx.setLineDash([4, 3]);
			ctx.beginPath();
			ctx.moveTo(dated[0].x, dated[0].y);
			for (let k = 1; k < dated.length; k++) {
				ctx.lineTo(dated[k].x, dated[k].y);
			}
			ctx.stroke();
			ctx.restore();

			for (let k = 1; k < dated.length; k++) {
				drawSegmentChevron(
					ctx,
					dated[k - 1].x,
					dated[k - 1].y,
					dated[k].x,
					dated[k].y,
					pal.secondary,
					4.5,
					1.25
				);
			}
		}

		if (dated.length > 0) {
			const yearFont = `700 9px ${monoFont}`;
			for (const entry of dated) {
				if (entry.x < -12 || entry.x > width + 12 || entry.y < -12 || entry.y > height + 12) {
					continue;
				}
				const yearTag = `'${String(entry.year).slice(-2)}`;
				const offsetY = drawnSleeveIds.has(entry.albumId) ? sleeveSize / 2 + 12 : 16;
				const py = entry.y < 32 ? entry.y + offsetY : entry.y - offsetY;
				const geom = measureLabelPlate(ctx, yearTag, entry.x, py, 'center', vp, yearFont);
				if (tryReserveLabelBox(placedLabelBoxes, geom.box, 3)) {
					paintLabelPlate(ctx, yearTag, geom, pal, pal.secondary, pal.text, yearFont);
				}
			}
		}
	}

	// 9. Post-dot cartographic knockout region labels routed through shared placedLabelBoxes
	ctx.save();
	ctx.font = `700 10px ${monoFont}`;
	ctx.textAlign = 'center';
	ctx.textBaseline = 'middle';
	ctx.strokeStyle = pal.bg;
	ctx.lineWidth = 3.5;
	ctx.lineJoin = 'round';
	ctx.miterLimit = 2;
	ctx.fillStyle = pal.muted;
	for (const region of map.regions) {
		const pt = worldToScreen(region.x / 65535, region.y / 65535, vp);
		if (pt.x < -24 || pt.x > width + 24 || pt.y < -24 || pt.y > height + 24) continue;
		const label = region.label.toUpperCase();
		const textW = ctx.measureText(label).width;
		const padX = Math.max(28, textW / 2 + 24);
		const padY = 26;
		const lx = Math.max(padX, Math.min(width - padX, pt.x));
		const ly = Math.max(padY, Math.min(height - padY, pt.y));
		const tw = textW + 10;
		const th = 14;
		const box: LabelBox = {
			x1: lx - tw / 2,
			y1: ly - th / 2,
			x2: lx + tw / 2,
			y2: ly + th / 2
		};
		if (!tryReserveLabelBox(placedLabelBoxes, box, 4)) continue;
		ctx.strokeText(label, lx, ly);
		ctx.fillText(label, lx, ly);
	}
	ctx.restore();

	// 10. Progressive zoom album titles on solid opaque 1px-bordered mono backing plates (shared collision)
	if (useSquares && detailByAlbumId.size > 0) {
		const titleFont = `600 10px ${monoFont}`;
		for (const [albumId, detail] of detailByAlbumId) {
			const idx = albumIndexById.get(albumId);
			if (idx === undefined) continue;
			if (hasSpotlight && !matchesMapSpotlight(map, idx, requiredTagMask, spotlightArtistGroup)) {
				continue;
			}
			const pt = albumScreenPos(map, idx, vp);
			if (pt.x < 8 || pt.x > width - 60 || pt.y < 14 || pt.y > height - 14) continue;
			const shortTitle =
				detail.title.length > 22 ? `${detail.title.slice(0, 21)}...` : detail.title;
			const labelOffsetX = drawnSleeveIds.has(albumId) ? sleeveSize / 2 + 5 : 9;
			const geom = measureLabelPlate(
				ctx,
				shortTitle,
				pt.x + labelOffsetX,
				pt.y,
				'left',
				vp,
				titleFont
			);
			if (!tryReserveLabelBox(placedLabelBoxes, geom.box, 3)) continue;
			paintLabelPlate(ctx, shortTitle, geom, pal, pal.edge, pal.text, titleFont);
		}
	}

	// Paint NOW/NEXT plates cleanly on top of region labels and zoom titles
	for (const plate of priorityPlates) {
		paintLabelPlate(
			ctx,
			plate.text,
			plate.geom,
			pal,
			plate.borderColor,
			plate.textColor,
			plate.font
		);
	}

	// 11. 2D Track-Level Explosion constellation around an inspected album
	if (explodedAlbumId && explodedTracks.length > 0) {
		const expIdx = albumIndexById.get(explodedAlbumId);
		if (expIdx !== undefined) {
			const center = albumScreenPos(map, expIdx, vp);
			const radius = explodedConstellationRadius(zoom);
			ctx.save();
			// Outer surveyor halo
			ctx.strokeStyle = pal.secondary;
			ctx.lineWidth = 1;
			ctx.setLineDash([4, 3]);
			ctx.beginPath();
			ctx.arc(center.x, center.y, radius + 6, 0, Math.PI * 2);
			ctx.stroke();

			// Spokes from album center to each track
			ctx.strokeStyle = pal.edge;
			ctx.setLineDash([]);
			for (const track of explodedTracks) {
				const tPt = explodedTrackScreenPos(center, track, zoom);
				ctx.beginPath();
				ctx.moveTo(center.x, center.y);
				ctx.lineTo(tPt.x, tPt.y);
				ctx.stroke();
			}
			ctx.restore();

			let hoveredTrackOverlay: { x: number; y: number; title: string } | null = null;
			for (const track of explodedTracks) {
				const tPt = explodedTrackScreenPos(center, track, zoom);
				const isHovered = track.track_id === hoveredExplodedTrackId;
				const isAuditioning = track.track_id === auditioningTrackId;
				ctx.fillStyle = isAuditioning ? pal.primary : isHovered ? pal.text : pal.secondary;
				ctx.strokeStyle = pal.bg;
				ctx.lineWidth = 1.5;
				ctx.beginPath();
				ctx.arc(tPt.x, tPt.y, isHovered || isAuditioning ? 5.5 : 4, 0, Math.PI * 2);
				ctx.fill();
				ctx.stroke();

				if (isHovered || isAuditioning) {
					hoveredTrackOverlay = { x: tPt.x, y: tPt.y, title: track.title };
				}
			}

			if (hoveredTrackOverlay) {
				const label =
					hoveredTrackOverlay.title.length > 26
						? `${hoveredTrackOverlay.title.slice(0, 25)}...`
						: hoveredTrackOverlay.title;
				const py =
					hoveredTrackOverlay.y < 32 ? hoveredTrackOverlay.y + 18 : hoveredTrackOverlay.y - 18;
				drawLabelPlate(
					ctx,
					label,
					hoveredTrackOverlay.x,
					py,
					'center',
					vp,
					pal,
					pal.secondary,
					pal.text,
					`600 10px ${monoFont}`
				);
			}
		}
	}

	// 12. Pin A preview chord while picking Pin B
	if (mode === 'pin' && pinAAlbumId && !pinBAlbumId && pinPreviewPoint) {
		const idxA = albumIndexById.get(pinAAlbumId);
		if (idxA !== undefined) {
			const ptA = albumScreenPos(map, idxA, vp);
			ctx.save();
			ctx.strokeStyle = pal.secondary;
			ctx.lineWidth = 1.5;
			ctx.setLineDash([5, 4]);
			ctx.beginPath();
			ctx.moveTo(ptA.x, ptA.y);
			ctx.lineTo(pinPreviewPoint.x, pinPreviewPoint.y);
			ctx.stroke();
			ctx.restore();
		}
	}

	// 13. Plotted Sonic Journey polyline + directional chevrons + numbered 01..0N stops
	if (journeyAlbumIds.length > 0) {
		const routePts: { x: number; y: number; step: number }[] = [];
		for (let s = 0; s < journeyAlbumIds.length; s++) {
			const idx = albumIndexById.get(journeyAlbumIds[s]);
			if (idx === undefined) continue;
			const pt = albumScreenPos(map, idx, vp);
			routePts.push({ x: pt.x, y: pt.y, step: s + 1 });
		}
		if (routePts.length >= 2) {
			ctx.strokeStyle = pal.secondary;
			ctx.lineWidth = 2;
			ctx.beginPath();
			ctx.moveTo(routePts[0].x, routePts[0].y);
			for (let k = 1; k < routePts.length; k++) {
				ctx.lineTo(routePts[k].x, routePts[k].y);
			}
			ctx.stroke();

			for (let k = 1; k < routePts.length; k++) {
				drawSegmentChevron(
					ctx,
					routePts[k - 1].x,
					routePts[k - 1].y,
					routePts[k].x,
					routePts[k].y,
					pal.secondary,
					5.5,
					1.75
				);
			}
		}
		ctx.font = `700 9px ${monoFont}`;
		ctx.textAlign = 'center';
		ctx.textBaseline = 'middle';
		for (const stop of routePts) {
			ctx.fillStyle = pal.bg;
			ctx.strokeStyle = pal.secondary;
			ctx.lineWidth = 1.5;
			ctx.beginPath();
			ctx.arc(stop.x, stop.y, 9, 0, Math.PI * 2);
			ctx.fill();
			ctx.stroke();
			ctx.fillStyle = pal.text;
			ctx.fillText(String(stop.step).padStart(2, '0'), stop.x, stop.y);
		}
	} else {
		for (const [pinId, tag] of [
			[pinAAlbumId, 'A'],
			[pinBAlbumId, 'B']
		] as const) {
			if (!pinId) continue;
			const idx = albumIndexById.get(pinId);
			if (idx === undefined) continue;
			const pt = albumScreenPos(map, idx, vp);
			ctx.fillStyle = pal.bg;
			ctx.strokeStyle = pal.secondary;
			ctx.lineWidth = 2;
			ctx.beginPath();
			ctx.arc(pt.x, pt.y, 9, 0, Math.PI * 2);
			ctx.fill();
			ctx.stroke();
			ctx.font = `700 10px ${monoFont}`;
			ctx.textAlign = 'center';
			ctx.textBaseline = 'middle';
			ctx.fillStyle = pal.text;
			ctx.fillText(tag, pt.x, pt.y);
		}
	}

	// 14. Active Lasso polygon
	if (lassoPath.length >= 2) {
		ctx.save();
		ctx.strokeStyle = pal.secondary;
		ctx.lineWidth = 1.5;
		ctx.setLineDash([5, 4]);
		ctx.beginPath();
		ctx.moveTo(lassoPath[0].x, lassoPath[0].y);
		for (let k = 1; k < lassoPath.length; k++) {
			ctx.lineTo(lassoPath[k].x, lassoPath[k].y);
		}
		ctx.closePath();
		ctx.stroke();
		ctx.restore();
	}

	// 15. Desktop Surveyor Hover Loupe: 1px crosshair + opaque 1px-bordered title plate
	if (
		hoveredExplodedTrackId === null &&
		hoveredIndex !== null &&
		hoveredIndex < map.album_ids.length
	) {
		const hPt = albumScreenPos(map, hoveredIndex, vp);
		const hoveredId = map.album_ids[hoveredIndex];
		const isSleeve = drawnSleeveIds.has(hoveredId);
		const innerGap = isSleeve ? sleeveSize / 2 + 2 : 7;
		const arm = innerGap + 8;
		ctx.strokeStyle = pal.secondary;
		ctx.lineWidth = 1;
		ctx.beginPath();
		ctx.moveTo(hPt.x - arm, hPt.y);
		ctx.lineTo(hPt.x - innerGap, hPt.y);
		ctx.moveTo(hPt.x + innerGap, hPt.y);
		ctx.lineTo(hPt.x + arm, hPt.y);
		ctx.moveTo(hPt.x, hPt.y - arm);
		ctx.lineTo(hPt.x, hPt.y - innerGap);
		ctx.moveTo(hPt.x, hPt.y + innerGap);
		ctx.lineTo(hPt.x, hPt.y + arm);
		ctx.stroke();

		const hoveredTitle = detailByAlbumId.get(hoveredId)?.title;
		const trackCount = map.track_counts[hoveredIndex] ?? 0;
		const plateText = hoveredTitle
			? hoveredTitle.length > 28
				? `${hoveredTitle.slice(0, 27)}...`
				: hoveredTitle
			: `${trackCount} ${trackCount === 1 ? 'track' : 'tracks'}`;
		const plateOffset = isSleeve ? sleeveSize / 2 + 18 : 24;
		const plateY = hPt.y < plateOffset + 12 ? hPt.y + plateOffset : hPt.y - plateOffset;
		drawLabelPlate(
			ctx,
			plateText,
			hPt.x,
			plateY,
			'center',
			vp,
			pal,
			pal.secondary,
			pal.text,
			`600 10px ${monoFont}`
		);
	}
}
