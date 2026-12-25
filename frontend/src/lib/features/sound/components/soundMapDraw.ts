import type { SoundMapResponse } from '../queries/soundQueries.svelte';

export const MAP_MIN_ZOOM = 0.85;
export const MAP_MAX_ZOOM = 14;
export const MAP_LABEL_ZOOM_THRESHOLD = 2.5;
export const MAP_PADDING_PX = 34;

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
	mode: 'pan' | 'lasso' | 'pin';
	selectedAlbumId: string | null;
	requiredTagMask: number;
	spotlightArtistGroup: number | null;
	lassoAlbumIds: ReadonlySet<string>;
	pinAAlbumId: string | null;
	pinBAlbumId: string | null;
	journeyAlbumIds: readonly string[];
	labelByAlbumId: ReadonlyMap<string, string>;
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

/** Pure stateless 2D surveyor-plate render pass for SoundMapCanvas. */
export function renderSoundMap(input: MapDrawInput): void {
	const {
		ctx,
		viewport: vp,
		palette: pal,
		map,
		albumIndexById,
		mode,
		selectedAlbumId,
		requiredTagMask,
		spotlightArtistGroup,
		lassoAlbumIds,
		pinAAlbumId,
		pinBAlbumId,
		journeyAlbumIds,
		labelByAlbumId,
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

	// 3. Corner + crop ticks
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

	// 4. Collision-culled uppercase mono region labels
	ctx.font = `700 10px ${monoFont}`;
	ctx.textAlign = 'center';
	ctx.textBaseline = 'middle';
	const placedBoxes: { x1: number; y1: number; x2: number; y2: number }[] = [];
	for (const region of map.regions) {
		const pt = worldToScreen(region.x / 65535, region.y / 65535, vp);
		if (pt.x < 30 || pt.x > width - 30 || pt.y < 20 || pt.y > height - 20) continue;
		const label = region.label.toUpperCase();
		const tw = ctx.measureText(label).width + 10;
		const th = 14;
		const box = { x1: pt.x - tw / 2, y1: pt.y - th / 2, x2: pt.x + tw / 2, y2: pt.y + th / 2 };
		const collides = placedBoxes.some(
			(other) => !(box.x2 < other.x1 || box.x1 > other.x2 || box.y2 < other.y1 || box.y1 > other.y2)
		);
		if (collides) continue;
		placedBoxes.push(box);
		ctx.fillStyle = pal.muted;
		ctx.fillText(label, pt.x, pt.y);
	}

	// 5. Album dots (Multi-Tag Spotlight, Artist Footprint Spotlight, progressive zoom squares)
	const hasSpotlight = requiredTagMask !== 0 || spotlightArtistGroup !== null;
	const useSquares = zoom >= MAP_LABEL_ZOOM_THRESHOLD;
	const dotOutlineWidth = pal.highContrast ? 2 : 1;

	for (let i = 0; i < map.album_ids.length; i++) {
		const pt = albumScreenPos(map, i, vp);
		if (pt.x < -16 || pt.x > width + 16 || pt.y < -16 || pt.y > height + 16) continue;

		const albumId = map.album_ids[i];
		const matchesTag =
			requiredTagMask === 0 || (map.curated_masks[i] & requiredTagMask) === requiredTagMask;
		const matchesArtist =
			spotlightArtistGroup === null || map.artist_groups[i] === spotlightArtistGroup;
		const inSpotlight = !hasSpotlight || (matchesTag && matchesArtist);
		const isSelected = albumId === selectedAlbumId;
		const isLassoed = lassoAlbumIds.has(albumId);
		const tagIdx = map.primary_tags[i];
		const fill = tagIdx === 255 ? pal.muted : pal.tags[tagIdx % pal.tags.length];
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

	// 6. Progressive zoom album titles on solid opaque 1px-bordered mono backing plates
	if (useSquares && labelByAlbumId.size > 0) {
		const titleFont = `600 10px ${monoFont}`;
		ctx.font = titleFont;
		const titleBoxes: { x1: number; y1: number; x2: number; y2: number }[] = [];
		for (const [albumId, title] of labelByAlbumId) {
			const idx = albumIndexById.get(albumId);
			if (idx === undefined) continue;
			const pt = albumScreenPos(map, idx, vp);
			if (pt.x < 8 || pt.x > width - 60 || pt.y < 14 || pt.y > height - 14) continue;
			const shortTitle = title.length > 22 ? `${title.slice(0, 21)}...` : title;
			const tw = Math.ceil(ctx.measureText(shortTitle).width) + 12;
			const box = { x1: pt.x + 8, y1: pt.y - 9, x2: pt.x + 8 + tw, y2: pt.y + 9 };
			const collides = titleBoxes.some(
				(other) =>
					!(box.x2 < other.x1 || box.x1 > other.x2 || box.y2 < other.y1 || box.y1 > other.y2)
			);
			if (collides) continue;
			titleBoxes.push(box);
			drawLabelPlate(
				ctx,
				shortTitle,
				pt.x + 9,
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

	// 7. Live "Now Playing" double concentric surveyor reticle + next-up dashed vector
	if (nowPlayingIndex !== null) {
		const nowPt = albumScreenPos(map, nowPlayingIndex, vp);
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
		}
		const nowVisible =
			nowPt.x >= -24 && nowPt.x <= width + 24 && nowPt.y >= -24 && nowPt.y <= height + 24;
		if (nowVisible) {
			ctx.strokeStyle = pal.secondary;
			ctx.lineWidth = 1.5;
			ctx.beginPath();
			ctx.arc(nowPt.x, nowPt.y, 9, 0, Math.PI * 2);
			ctx.stroke();
			ctx.beginPath();
			ctx.arc(nowPt.x, nowPt.y, 14, 0, Math.PI * 2);
			ctx.stroke();
			drawLabelPlate(
				ctx,
				'NOW',
				nowPt.x,
				nowPt.y - 24,
				'center',
				vp,
				pal,
				pal.secondary,
				pal.secondary,
				`700 9px ${monoFont}`
			);
		}
	}

	// 8. Pin A preview chord while picking Pin B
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

	// 9. Plotted Sonic Journey polyline + numbered 01..0N stops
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

	// 10. Active Lasso polygon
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

	// 11. Desktop Surveyor Hover Loupe: 1px crosshair + opaque 1px-bordered title plate
	if (hoveredIndex !== null && hoveredIndex < map.album_ids.length) {
		const hPt = albumScreenPos(map, hoveredIndex, vp);
		const innerGap = 7;
		const arm = 15;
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

		const hoveredId = map.album_ids[hoveredIndex];
		const hoveredTitle = labelByAlbumId.get(hoveredId);
		const trackCount = map.track_counts[hoveredIndex] ?? 0;
		const plateText = hoveredTitle
			? hoveredTitle.length > 28
				? `${hoveredTitle.slice(0, 27)}...`
				: hoveredTitle
			: `${trackCount} ${trackCount === 1 ? 'track' : 'tracks'}`;
		const plateY = hPt.y < 34 ? hPt.y + 24 : hPt.y - 24;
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
