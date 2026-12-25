import type { SoundMapAlbumDetail, SoundMapResponse } from '../queries/soundQueries.svelte';
import {
	MAP_LABEL_ZOOM_THRESHOLD,
	MAP_MAX_ZOOM,
	MAP_MIN_ZOOM,
	MAP_PADDING_PX,
	MAP_SLEEVE_LARGE_ZOOM,
	MAP_SLEEVE_ZOOM_THRESHOLD,
	matchesMapSpotlight,
	SURVEYOR_COLS,
	SURVEYOR_ROWS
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
	tags: string[];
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

export interface MapDrawInput {
	ctx: CanvasRenderingContext2D;
	viewport: MapViewport;
	palette: MapPalette;
	map: SoundMapResponse;
	albumIndexById: ReadonlyMap<string, number>;
	tagSlotByIdx: ReadonlyMap<number, number>;
	mode: 'pan' | 'lasso' | 'pin';
	selectedAlbumId: string | null;
	requiredTagMask: number;
	spotlightArtistGroup: number | null;
	lassoAlbumIds: ReadonlySet<string>;
	pinAAlbumId: string | null;
	pinBAlbumId: string | null;
	journeyAlbumIds: readonly string[];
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
) {
	ctx.font = font;
	const padX = 5;
	const boxH = 16;
	const tw = Math.ceil(ctx.measureText(text).width);
	const boxW = tw + padX * 2;
	let rx = align === 'center' ? x - boxW / 2 : x;
	let ry = y - boxH / 2;
	rx = Math.max(6, Math.min(vp.width - boxW - 6, rx));
	ry = Math.max(6, Math.min(vp.height - boxH - 6, ry));

	ctx.fillStyle = pal.bg;
	ctx.fillRect(rx, ry, boxW, boxH);
	ctx.strokeStyle = borderColor;
	ctx.lineWidth = 1;
	ctx.strokeRect(rx + 0.5, ry + 0.5, boxW - 1, boxH - 1);

	ctx.fillStyle = textColor;
	ctx.textAlign = 'left';
	ctx.textBaseline = 'middle';
	ctx.fillText(text, rx + padX, ry + boxH / 2);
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
		selectedAlbumId,
		requiredTagMask,
		spotlightArtistGroup,
		lassoAlbumIds,
		pinAAlbumId,
		pinBAlbumId,
		journeyAlbumIds,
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

	// 4. Album dots + collect deep-zoom sleeves (>= 2.6x)
	const hasSpotlight = requiredTagMask !== 0 || spotlightArtistGroup !== null;
	const useSquares = zoom >= MAP_LABEL_ZOOM_THRESHOLD;
	const sleeveSize =
		zoom >= MAP_SLEEVE_LARGE_ZOOM ? 30 : zoom >= MAP_SLEEVE_ZOOM_THRESHOLD ? 24 : 0;
	const dotOutlineWidth = pal.highContrast ? 2 : 1;

	interface PendingSleeve {
		albumId: string;
		x: number;
		y: number;
		img: HTMLImageElement;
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
		const tagIdx = map.primary_tags[i];
		const colorSlot = tagSlotByIdx.get(tagIdx) ?? tagIdx % pal.tags.length;
		const fill = tagIdx === 255 ? pal.muted : pal.tags[colorSlot % pal.tags.length];
		const r = dotRadius(map.track_counts[i] ?? 1, zoom);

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

		if (sleeveSize > 0 && sleeveAlbumIds.has(albumId)) {
			const detail = detailByAlbumId.get(albumId);
			if (detail && !detail.art_missing) {
				const img = getSleeveImage(albumId);
				if (img) {
					pendingSleeves.push({ albumId, x: pt.x, y: pt.y, img, isSelected, isLassoed });
					drawnSleeveIds.add(albumId);
					continue;
				}
			}
		}

		ctx.fillStyle = isLassoed ? pal.primary : fill;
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

	// 5. Deep-zoom square album sleeves (selected sleeve last on top)
	if (pendingSleeves.length > 0 && sleeveSize > 0) {
		pendingSleeves.sort((a, b) => Number(a.isSelected) - Number(b.isSelected));
		const half = sleeveSize / 2;
		for (const item of pendingSleeves) {
			const rx = Math.round(item.x - half);
			const ry = Math.round(item.y - half);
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

	// 6. Post-dot cartographic knockout region labels with clamped edge safety
	ctx.save();
	ctx.font = `700 10px ${monoFont}`;
	ctx.textAlign = 'center';
	ctx.textBaseline = 'middle';
	ctx.strokeStyle = pal.bg;
	ctx.lineWidth = 3.5;
	ctx.lineJoin = 'round';
	ctx.miterLimit = 2;
	ctx.fillStyle = pal.muted;
	const placedBoxes: { x1: number; y1: number; x2: number; y2: number }[] = [];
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
		const box = { x1: lx - tw / 2, y1: ly - th / 2, x2: lx + tw / 2, y2: ly + th / 2 };
		const collides = placedBoxes.some(
			(other) => !(box.x2 < other.x1 || box.x1 > other.x2 || box.y2 < other.y1 || box.y1 > other.y2)
		);
		if (collides) continue;
		placedBoxes.push(box);
		ctx.strokeText(label, lx, ly);
		ctx.fillText(label, lx, ly);
	}
	ctx.restore();

	// 7. Chronological Artist Evolution Constellation when Artist spread is active
	if (spotlightArtistGroup !== null) {
		const dated: Array<{ x: number; y: number; year: number; albumId: string }> = [];
		for (let i = 0; i < map.album_ids.length; i++) {
			if (map.artist_groups[i] !== spotlightArtistGroup) continue;
			const albumId = map.album_ids[i];
			const year = detailByAlbumId.get(albumId)?.year;
			if (year == null) continue;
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
			ctx.font = yearFont;
			const yearBoxes: { x1: number; y1: number; x2: number; y2: number }[] = [];
			for (const entry of dated) {
				if (entry.x < -12 || entry.x > width + 12 || entry.y < -12 || entry.y > height + 12) {
					continue;
				}
				const yearTag = `'${String(entry.year).slice(-2)}`;
				const offsetY = drawnSleeveIds.has(entry.albumId) ? sleeveSize / 2 + 12 : 16;
				const py = entry.y < 32 ? entry.y + offsetY : entry.y - offsetY;
				const tw = Math.ceil(ctx.measureText(yearTag).width) + 12;
				const box = { x1: entry.x - tw / 2, y1: py - 9, x2: entry.x + tw / 2, y2: py + 9 };
				const collides = yearBoxes.some(
					(other) =>
						!(box.x2 < other.x1 || box.x1 > other.x2 || box.y2 < other.y1 || box.y1 > other.y2)
				);
				if (collides) continue;
				yearBoxes.push(box);
				drawLabelPlate(
					ctx,
					yearTag,
					entry.x,
					py,
					'center',
					vp,
					pal,
					pal.secondary,
					pal.text,
					yearFont
				);
			}
		}
	}

	// 8. Progressive zoom album titles on solid opaque 1px-bordered mono backing plates
	if (useSquares && detailByAlbumId.size > 0) {
		const titleFont = `600 10px ${monoFont}`;
		ctx.font = titleFont;
		const titleBoxes: { x1: number; y1: number; x2: number; y2: number }[] = [];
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
			const tw = Math.ceil(ctx.measureText(shortTitle).width) + 12;
			const labelOffsetX = drawnSleeveIds.has(albumId) ? sleeveSize / 2 + 5 : 9;
			const box = {
				x1: pt.x + labelOffsetX - 1,
				y1: pt.y - 9,
				x2: pt.x + labelOffsetX + tw,
				y2: pt.y + 9
			};
			const collides = titleBoxes.some(
				(other) =>
					!(box.x2 < other.x1 || box.x1 > other.x2 || box.y2 < other.y1 || box.y1 > other.y2)
			);
			if (collides) continue;
			titleBoxes.push(box);
			drawLabelPlate(
				ctx,
				shortTitle,
				pt.x + labelOffsetX,
				pt.y,
				'left',
				vp,
				pal,
				pal.edge,
				pal.text,
				titleFont
			);
		}
	}

	// 9. Live "Now Playing" double concentric surveyor reticle + dashed next-up vector & NEXT plate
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
				drawLabelPlate(
					ctx,
					'NEXT',
					nextPt.x,
					nextPlateY,
					'center',
					vp,
					pal,
					pal.edge,
					pal.muted,
					`700 9px ${monoFont}`
				);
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
			drawLabelPlate(
				ctx,
				'NOW',
				nowPt.x,
				nowPlateY,
				'center',
				vp,
				pal,
				pal.secondary,
				pal.secondary,
				`700 9px ${monoFont}`
			);
		}
	}

	// 10. Pin A preview chord while picking Pin B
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

	// 11. Plotted Sonic Journey polyline + directional chevrons + numbered 01..0N stops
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

	// 12. Active Lasso polygon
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

	// 13. Desktop Surveyor Hover Loupe: 1px crosshair + opaque 1px-bordered title plate
	if (hoveredIndex !== null && hoveredIndex < map.album_ids.length) {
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
