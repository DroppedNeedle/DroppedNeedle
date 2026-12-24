<!--
	Lazy-loaded HiDPI HTML5 <canvas> surveyor plate for the 2D Sound Map.
	Reads 100% of its colours from resolved CSS tokens reacting to themeStore.resolved
	(zero hardcoded hexes), honors prefers-contrast: more and prefers-reduced-motion,
	supports Pan, Lasso, Pin A-B, Tag/Artist spotlight, Now Playing beacon, progressive
	zoom labels, touch pinch-zoom, and arrow-key keyboard navigation.
-->
<script lang="ts">
	import { Crosshair, Minus, Plus, RotateCcw } from 'lucide-svelte';
	import { onMount, untrack } from 'svelte';
	import { SvelteMap } from 'svelte/reactivity';
	import { CURATED_SOUND_TAG_BITS } from '$lib/features/library/state/rules/types';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { themeStore } from '$lib/stores/theme.svelte';
	import type { CuratedSoundTag, SoundMapResponse } from '../queries/soundQueries.svelte';

	export type MapInteractionMode = 'pan' | 'lasso' | 'pin';

	interface Props {
		map: SoundMapResponse;
		mode: MapInteractionMode;
		selectedAlbumId: string | null;
		spotlightTag: CuratedSoundTag | null;
		spotlightArtistGroup: number | null;
		lassoAlbumIds: ReadonlySet<string>;
		pinAAlbumId: string | null;
		pinBAlbumId: string | null;
		journeyAlbumIds: readonly string[];
		labelByAlbumId: ReadonlyMap<string, string>;
		focusAlbumRequest: { albumId: string; seq: number } | null;
		onselectalbum: (albumId: string) => void;
		onpinclick: (albumId: string) => void;
		onlassoselect: (albumIds: string[], totalTracks: number) => void;
		onrequestlabels: (albumIds: string[]) => void;
		onfocusinspector: () => void;
	}

	let {
		map,
		mode,
		selectedAlbumId,
		spotlightTag,
		spotlightArtistGroup,
		lassoAlbumIds,
		pinAAlbumId,
		pinBAlbumId,
		journeyAlbumIds,
		labelByAlbumId,
		focusAlbumRequest,
		onselectalbum,
		onpinclick,
		onlassoselect,
		onrequestlabels,
		onfocusinspector
	}: Props = $props();

	const MIN_ZOOM = 0.85;
	const MAX_ZOOM = 14;
	const LABEL_ZOOM_THRESHOLD = 2.5;
	const PADDING_PX = 34;

	interface Palette {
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
	}

	let containerEl = $state<HTMLDivElement | null>(null);
	let canvasEl = $state<HTMLCanvasElement | null>(null);
	let width = $state(640);
	let height = $state(440);
	let dpr = $state(1);

	// View transform: normalized coordinate (0..1) -> screen pixel.
	let zoom = $state(1);
	let panX = $state(0);
	let panY = $state(0);

	// Interaction state
	let dragging = false;
	let dragMoved = false;
	let lastPointerX = 0;
	let lastPointerY = 0;
	const activePointers = new SvelteMap<number, { x: number; y: number }>();
	let pinchStartDist = 0;
	let pinchStartZoom = 1;
	let hoverPoint = $state<{ x: number; y: number } | null>(null);
	let lassoPath = $state<{ x: number; y: number }[]>([]);
	let statusText = $state('');

	const albumIndexById = $derived.by(() => {
		const idx = new SvelteMap<string, number>();
		for (let i = 0; i < map.album_ids.length; i++) {
			idx.set(map.album_ids[i], i);
		}
		return idx;
	});

	const nowPlayingIndex = $derived.by<number | null>(() => {
		const id = playerStore.currentQueueItem?.albumId;
		if (!id) return null;
		const hit = albumIndexById.get(id);
		return hit !== undefined ? hit : null;
	});

	const nextQueuedIndex = $derived.by<number | null>(() => {
		const curIdx = playerStore.currentIndex;
		if (curIdx < 0) return null;
		for (let i = curIdx + 1; i < playerStore.queue.length; i++) {
			const albumId = playerStore.queue[i]?.albumId;
			if (!albumId) continue;
			const hit = albumIndexById.get(albumId);
			if (hit !== undefined && hit !== nowPlayingIndex) return hit;
		}
		return null;
	});

	function readPalette(): Palette {
		const target = canvasEl ?? document.documentElement;
		const style = getComputedStyle(target);
		const read = (prop: string, fallback: string) =>
			style.getPropertyValue(prop).trim() || fallback;
		const isLight = themeStore.resolved === 'light';
		const highContrast =
			typeof window !== 'undefined' &&
			typeof window.matchMedia === 'function' &&
			window.matchMedia('(prefers-contrast: more)').matches;

		const secondary = read('--color-secondary', 'currentColor');
		const primary = read('--color-primary', secondary);
		const info = read('--color-info', secondary);
		const warning = read('--color-warning', primary);
		const accent = read('--color-accent', secondary);
		const muted = read('--dn-muted', 'currentColor');

		return {
			bg: isLight
				? read('--color-base-200', read('--color-base-100', 'Canvas'))
				: read('--dn-vinyl', read('--color-base-100', 'Canvas')),
			grid: read('--dn-line', muted),
			edge: read('--dn-edge', muted),
			text: read('--color-base-content', 'CanvasText'),
			muted,
			secondary,
			primary,
			tags: [secondary, primary, info, warning, accent, muted],
			isLight,
			highContrast
		};
	}

	function worldToScreen(nx: number, ny: number): { x: number; y: number } {
		const usableW = Math.max(1, width - PADDING_PX * 2);
		const usableH = Math.max(1, height - PADDING_PX * 2);
		const cx = width / 2;
		const cy = height / 2;
		const baseX = PADDING_PX + nx * usableW;
		const baseY = PADDING_PX + ny * usableH;
		return {
			x: cx + (baseX - cx) * zoom + panX,
			y: cy + (baseY - cy) * zoom + panY
		};
	}

	function albumScreenPos(i: number): { x: number; y: number } {
		return worldToScreen(map.xs[i] / 65535, map.ys[i] / 65535);
	}

	function dotRadius(trackCount: number): number {
		const base = 3.2 + Math.min(4.2, Math.sqrt(Math.max(1, trackCount)) * 0.7);
		return zoom >= LABEL_ZOOM_THRESHOLD ? Math.max(4, base) : base;
	}

	function zoomAround(factor: number, anchorX = width / 2, anchorY = height / 2) {
		const nextZoom = Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, zoom * factor));
		if (nextZoom === zoom) return;
		const ratio = nextZoom / zoom;
		panX = anchorX - width / 2 - (anchorX - width / 2 - panX) * ratio;
		panY = anchorY - height / 2 - (anchorY - height / 2 - panY) * ratio;
		zoom = nextZoom;
	}

	function resetView() {
		zoom = 1;
		panX = 0;
		panY = 0;
	}

	function centerOnIndex(index: number, targetZoom?: number) {
		const nextZoom = targetZoom !== undefined ? Math.max(zoom, targetZoom) : zoom;
		const usableW = Math.max(1, width - PADDING_PX * 2);
		const usableH = Math.max(1, height - PADDING_PX * 2);
		const baseX = PADDING_PX + (map.xs[index] / 65535) * usableW;
		const baseY = PADDING_PX + (map.ys[index] / 65535) * usableH;
		zoom = Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, nextZoom));
		panX = -(baseX - width / 2) * zoom;
		panY = -(baseY - height / 2) * zoom;
	}

	function locatePlaying() {
		if (nowPlayingIndex === null) return;
		centerOnIndex(nowPlayingIndex, 2.8);
		onselectalbum(map.album_ids[nowPlayingIndex]);
		statusText = 'Centered on currently playing album';
	}

	function findNearestIndex(px: number, py: number, maxRadius: number): number | null {
		let bestIdx: number | null = null;
		let bestDistSq = maxRadius * maxRadius;
		for (let i = 0; i < map.album_ids.length; i++) {
			const pt = albumScreenPos(i);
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

	function pointInPolygon(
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

	// Pan to requested album (from "Find album" or `?album=<id>` deep-link).
	let lastHandledFocusSeq = 0;
	$effect(() => {
		const req = focusAlbumRequest;
		if (!req || req.seq === lastHandledFocusSeq) return;
		const idx = albumIndexById.get(req.albumId);
		if (idx === undefined) return;
		lastHandledFocusSeq = req.seq;
		untrack(() => centerOnIndex(idx, 3));
	});

	// Debounced progressive zoom label inspection (up to 12 visible albums near center).
	$effect(() => {
		void zoom;
		void panX;
		void panY;
		void width;
		void height;
		if (zoom < LABEL_ZOOM_THRESHOLD || map.album_ids.length === 0) return;
		const timer = setTimeout(() => {
			const cx = width / 2;
			const cy = height / 2;
			const visible: { id: string; d2: number }[] = [];
			for (let i = 0; i < map.album_ids.length; i++) {
				const pt = albumScreenPos(i);
				if (pt.x < 12 || pt.x > width - 12 || pt.y < 12 || pt.y > height - 12) continue;
				const id = map.album_ids[i];
				if (labelByAlbumId.has(id)) continue;
				const dx = pt.x - cx;
				const dy = pt.y - cy;
				visible.push({ id, d2: dx * dx + dy * dy });
			}
			if (visible.length === 0) return;
			visible.sort((a, b) => a.d2 - b.d2);
			onrequestlabels(visible.slice(0, 12).map((item) => item.id));
		}, 240);
		return () => clearTimeout(timer);
	});

	// ResizeObserver for crisp HiDPI canvas sizing.
	onMount(() => {
		if (!containerEl) return;
		const updateSize = () => {
			if (!containerEl) return;
			const rect = containerEl.getBoundingClientRect();
			width = Math.max(240, Math.round(rect.width));
			height = Math.max(320, Math.round(rect.height));
			dpr = Math.min(2, window.devicePixelRatio || 1);
		};
		updateSize();
		const observer = new ResizeObserver(updateSize);
		observer.observe(containerEl);
		return () => observer.disconnect();
	});

	// Main HiDPI render pass.
	$effect(() => {
		const canvas = canvasEl;
		// Track every reactive input that affects drawing:
		void themeStore.resolved;
		void width;
		void height;
		void dpr;
		void zoom;
		void panX;
		void panY;
		void map;
		void mode;
		void selectedAlbumId;
		void spotlightTag;
		void spotlightArtistGroup;
		void lassoAlbumIds;
		void pinAAlbumId;
		void pinBAlbumId;
		void journeyAlbumIds;
		void labelByAlbumId;
		void nowPlayingIndex;
		void nextQueuedIndex;
		void hoverPoint;
		void lassoPath;

		if (!canvas) return;
		const ctx = canvas.getContext('2d');
		if (!ctx) return;

		canvas.width = Math.round(width * dpr);
		canvas.height = Math.round(height * dpr);
		ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

		const pal = readPalette();
		const monoFont = getComputedStyle(canvas).getPropertyValue('--font-mono').trim() || 'monospace';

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
			const pt = worldToScreen(region.x / 65535, region.y / 65535);
			if (pt.x < 30 || pt.x > width - 30 || pt.y < 20 || pt.y > height - 20) continue;
			const label = region.label.toUpperCase();
			const tw = ctx.measureText(label).width + 10;
			const th = 14;
			const box = { x1: pt.x - tw / 2, y1: pt.y - th / 2, x2: pt.x + tw / 2, y2: pt.y + th / 2 };
			const collides = placedBoxes.some(
				(other) =>
					!(box.x2 < other.x1 || box.x1 > other.x2 || box.y2 < other.y1 || box.y1 > other.y2)
			);
			if (collides) continue;
			placedBoxes.push(box);
			ctx.fillStyle = pal.muted;
			ctx.fillText(label, pt.x, pt.y);
		}

		// 5. Album dots (with Tag Spotlight, Artist Footprint Spotlight, and progressive zoom squares)
		const tagBit = spotlightTag ? CURATED_SOUND_TAG_BITS[spotlightTag] : 0;
		const hasSpotlight = tagBit !== 0 || spotlightArtistGroup !== null;
		const useSquares = zoom >= LABEL_ZOOM_THRESHOLD;
		const dotOutlineWidth = pal.highContrast ? 2 : 1;

		for (let i = 0; i < map.album_ids.length; i++) {
			const pt = albumScreenPos(i);
			if (pt.x < -16 || pt.x > width + 16 || pt.y < -16 || pt.y > height + 16) continue;

			const albumId = map.album_ids[i];
			const matchesTag = tagBit === 0 || (map.curated_masks[i] & tagBit) !== 0;
			const matchesArtist =
				spotlightArtistGroup === null || map.artist_groups[i] === spotlightArtistGroup;
			const inSpotlight = !hasSpotlight || (matchesTag && matchesArtist);
			const isSelected = albumId === selectedAlbumId;
			const isLassoed = lassoAlbumIds.has(albumId);
			const tagIdx = map.primary_tags[i];
			const fill = tagIdx === 255 ? pal.muted : pal.tags[tagIdx % pal.tags.length];
			const r = dotRadius(map.track_counts[i] ?? 1);

			if (!inSpotlight) {
				// Hollow 1px outline for dimmed dots (keeps plate crisp across all themes).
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
				if (pal.isLight || pal.highContrast || isSelected || isLassoed) {
					ctx.strokeStyle = isSelected ? pal.secondary : pal.text;
					ctx.lineWidth = isSelected ? 2 : dotOutlineWidth;
					ctx.strokeRect(pt.x - 4, pt.y - 4, 8, 8);
				}
			} else {
				ctx.beginPath();
				ctx.arc(pt.x, pt.y, isSelected ? r + 1.5 : r, 0, Math.PI * 2);
				ctx.fill();
				if (pal.isLight || pal.highContrast || isSelected || isLassoed) {
					ctx.strokeStyle = isSelected ? pal.secondary : pal.text;
					ctx.lineWidth = isSelected ? 2 : dotOutlineWidth;
					ctx.stroke();
				}
			}
		}

		// 6. Progressive zoom album titles (collision-culled mono labels)
		if (useSquares && labelByAlbumId.size > 0) {
			ctx.font = `600 10px ${monoFont}`;
			ctx.textAlign = 'left';
			ctx.textBaseline = 'middle';
			const titleBoxes: { x1: number; y1: number; x2: number; y2: number }[] = [];
			for (const [albumId, title] of labelByAlbumId) {
				const idx = albumIndexById.get(albumId);
				if (idx === undefined) continue;
				const pt = albumScreenPos(idx);
				if (pt.x < 8 || pt.x > width - 60 || pt.y < 12 || pt.y > height - 12) continue;
				const shortTitle = title.length > 22 ? `${title.slice(0, 21)}...` : title;
				const tw = ctx.measureText(shortTitle).width + 6;
				const box = { x1: pt.x + 7, y1: pt.y - 7, x2: pt.x + 7 + tw, y2: pt.y + 7 };
				const collides = titleBoxes.some(
					(other) =>
						!(box.x2 < other.x1 || box.x1 > other.x2 || box.y2 < other.y1 || box.y1 > other.y2)
				);
				if (collides) continue;
				titleBoxes.push(box);
				ctx.fillStyle = pal.text;
				ctx.fillText(shortTitle, pt.x + 8, pt.y);
			}
		}

		// 7. Live "Now Playing" double concentric surveyor reticle + next-up dashed vector
		if (nowPlayingIndex !== null) {
			const nowPt = albumScreenPos(nowPlayingIndex);
			if (nextQueuedIndex !== null) {
				const nextPt = albumScreenPos(nextQueuedIndex);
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
			ctx.strokeStyle = pal.secondary;
			ctx.lineWidth = 1.5;
			ctx.beginPath();
			ctx.arc(nowPt.x, nowPt.y, 9, 0, Math.PI * 2);
			ctx.stroke();
			ctx.beginPath();
			ctx.arc(nowPt.x, nowPt.y, 14, 0, Math.PI * 2);
			ctx.stroke();
			ctx.font = `700 9px ${monoFont}`;
			ctx.textAlign = 'center';
			ctx.textBaseline = 'bottom';
			ctx.fillStyle = pal.secondary;
			ctx.fillText('NOW', nowPt.x, nowPt.y - 16);
		}

		// 8. Pin A preview chord while picking Pin B
		if (mode === 'pin' && pinAAlbumId && !pinBAlbumId && hoverPoint) {
			const idxA = albumIndexById.get(pinAAlbumId);
			if (idxA !== undefined) {
				const ptA = albumScreenPos(idxA);
				ctx.save();
				ctx.strokeStyle = pal.secondary;
				ctx.lineWidth = 1.5;
				ctx.setLineDash([5, 4]);
				ctx.beginPath();
				ctx.moveTo(ptA.x, ptA.y);
				ctx.lineTo(hoverPoint.x, hoverPoint.y);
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
				const pt = albumScreenPos(idx);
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
			// Draw single Pin A / Pin B marker if no route yet
			for (const [pinId, tag] of [
				[pinAAlbumId, 'A'],
				[pinBAlbumId, 'B']
			] as const) {
				if (!pinId) continue;
				const idx = albumIndexById.get(pinId);
				if (idx === undefined) continue;
				const pt = albumScreenPos(idx);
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
	});

	function canvasCoords(event: PointerEvent): { x: number; y: number } {
		const rect = canvasEl?.getBoundingClientRect();
		if (!rect) return { x: 0, y: 0 };
		return { x: event.clientX - rect.left, y: event.clientY - rect.top };
	}

	function handlePointerDown(event: PointerEvent) {
		if (!canvasEl) return;
		canvasEl.setPointerCapture(event.pointerId);
		const pt = canvasCoords(event);
		activePointers.set(event.pointerId, pt);

		if (activePointers.size === 2) {
			const [a, b] = [...activePointers.values()];
			pinchStartDist = Math.hypot(b.x - a.x, b.y - a.y);
			pinchStartZoom = zoom;
			dragging = false;
			lassoPath = [];
			return;
		}

		dragging = true;
		dragMoved = false;
		lastPointerX = pt.x;
		lastPointerY = pt.y;
		if (mode === 'lasso') {
			lassoPath = [pt];
		}
	}

	function handlePointerMove(event: PointerEvent) {
		const pt = canvasCoords(event);
		hoverPoint = pt;

		if (activePointers.has(event.pointerId)) {
			activePointers.set(event.pointerId, pt);
		}

		if (activePointers.size === 2) {
			const [a, b] = [...activePointers.values()];
			const dist = Math.hypot(b.x - a.x, b.y - a.y);
			if (pinchStartDist > 10) {
				const target = Math.min(
					MAX_ZOOM,
					Math.max(MIN_ZOOM, pinchStartZoom * (dist / pinchStartDist))
				);
				zoomAround(target / zoom, (a.x + b.x) / 2, (a.y + b.y) / 2);
			}
			return;
		}

		if (!dragging) return;
		const dx = pt.x - lastPointerX;
		const dy = pt.y - lastPointerY;
		if (Math.hypot(dx, dy) > 4) dragMoved = true;

		if (mode === 'lasso') {
			const prev = lassoPath.at(-1);
			if (!prev || Math.hypot(pt.x - prev.x, pt.y - prev.y) > 5) {
				lassoPath = [...lassoPath, pt];
			}
		} else if (mode === 'pan') {
			panX += dx;
			panY += dy;
			lastPointerX = pt.x;
			lastPointerY = pt.y;
		}
	}

	function handlePointerUp(event: PointerEvent) {
		const pt = canvasCoords(event);
		activePointers.delete(event.pointerId);
		if (canvasEl?.hasPointerCapture(event.pointerId)) {
			canvasEl.releasePointerCapture(event.pointerId);
		}
		if (!dragging) return;
		dragging = false;

		if (mode === 'lasso') {
			const poly = lassoPath;
			lassoPath = [];
			if (poly.length >= 3) {
				const selectedIds: string[] = [];
				let totalTracks = 0;
				for (let i = 0; i < map.album_ids.length; i++) {
					const dot = albumScreenPos(i);
					if (pointInPolygon(dot.x, dot.y, poly)) {
						selectedIds.push(map.album_ids[i]);
						totalTracks += map.track_counts[i] ?? 0;
					}
				}
				onlassoselect(selectedIds, totalTracks);
				statusText =
					selectedIds.length > 0
						? `Lassoed ${selectedIds.length} albums (${totalTracks} tracks)`
						: 'No albums inside lasso';
			}
			return;
		}

		if (!dragMoved) {
			const hitRadius = event.pointerType === 'touch' ? 28 : 16;
			const idx = findNearestIndex(pt.x, pt.y, hitRadius);
			if (idx !== null) {
				const albumId = map.album_ids[idx];
				if (mode === 'pin') {
					onpinclick(albumId);
				} else {
					onselectalbum(albumId);
				}
			}
		}
	}

	function handlePointerCancel(event: PointerEvent) {
		activePointers.delete(event.pointerId);
		dragging = false;
		lassoPath = [];
	}

	function handleWheel(event: WheelEvent) {
		event.preventDefault();
		const rect = canvasEl?.getBoundingClientRect();
		const x = rect ? event.clientX - rect.left : width / 2;
		const y = rect ? event.clientY - rect.top : height / 2;
		const factor = event.deltaY < 0 ? 1.18 : 1 / 1.18;
		zoomAround(factor, x, y);
	}

	function handleKeydown(event: KeyboardEvent) {
		if (map.album_ids.length === 0) return;
		if (event.key === 'Enter' && selectedAlbumId) {
			event.preventDefault();
			onfocusinspector();
			return;
		}
		const dir: Record<string, [number, number]> = {
			ArrowRight: [1, 0],
			ArrowLeft: [-1, 0],
			ArrowDown: [0, 1],
			ArrowUp: [0, -1]
		};
		const vec = dir[event.key];
		if (!vec) return;
		event.preventDefault();

		const curIdx = selectedAlbumId ? (albumIndexById.get(selectedAlbumId) ?? 0) : 0;
		const curX = map.xs[curIdx];
		const curY = map.ys[curIdx];
		let bestIdx: number | null = null;
		let bestScore = Infinity;

		for (let i = 0; i < map.album_ids.length; i++) {
			if (i === curIdx) continue;
			const dx = map.xs[i] - curX;
			const dy = map.ys[i] - curY;
			const along = dx * vec[0] + dy * vec[1];
			if (along <= 0) continue;
			const perp = Math.abs(dx * vec[1] - dy * vec[0]);
			const score = along + perp * 2.2;
			if (score < bestScore) {
				bestScore = score;
				bestIdx = i;
			}
		}

		const targetIdx = bestIdx ?? curIdx;
		onselectalbum(map.album_ids[targetIdx]);
		const title = labelByAlbumId.get(map.album_ids[targetIdx]);
		statusText = title
			? `Focused ${title}`
			: `Focused album ${targetIdx + 1} of ${map.album_ids.length}`;
	}
</script>

<div class="dn-map-stage" bind:this={containerEl}>
	<div
		class="dn-map-plate"
		role="img"
		aria-label="2D Sound Map showing {map.album_ids.length} mapped albums."
	>
		<canvas
			bind:this={canvasEl}
			class="dn-map-canvas"
			class:is-lasso={mode === 'lasso'}
			class:is-pin={mode === 'pin'}
			tabindex="0"
			aria-label="Interactive 2D Sound Map. Use arrow keys to step between albums and Enter to open actions."
			onpointerdown={handlePointerDown}
			onpointermove={handlePointerMove}
			onpointerup={handlePointerUp}
			onpointercancel={handlePointerCancel}
			onpointerleave={() => (hoverPoint = null)}
			onwheel={handleWheel}
			onkeydown={handleKeydown}
		></canvas>
	</div>

	<!-- Opaque corner surveyor controls (44px min touch target on coarse pointers) -->
	<div class="dn-map-controls" role="group" aria-label="Map zoom and view controls">
		<button type="button" class="dn-map-ctrl" aria-label="Zoom in" onclick={() => zoomAround(1.35)}>
			<Plus class="size-4" aria-hidden="true" />
		</button>
		<button
			type="button"
			class="dn-map-ctrl"
			aria-label="Zoom out"
			onclick={() => zoomAround(1 / 1.35)}
		>
			<Minus class="size-4" aria-hidden="true" />
		</button>
		<button type="button" class="dn-map-ctrl" aria-label="Reset map view" onclick={resetView}>
			<RotateCcw class="size-4" aria-hidden="true" />
		</button>
		{#if nowPlayingIndex !== null}
			<button
				type="button"
				class="dn-map-ctrl is-beacon"
				aria-label="Locate currently playing album"
				onclick={locatePlaying}
			>
				<Crosshair class="size-4" aria-hidden="true" />
			</button>
		{/if}
	</div>

	<span class="sr-only" role="status" aria-live="polite">{statusText}</span>
</div>

<style>
	.dn-map-stage {
		position: relative;
		width: 100%;
		height: 26rem;
		overflow: hidden;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-box);
		background-color: var(--color-base-200);
	}
	@media (min-width: 1024px) {
		.dn-map-stage {
			height: 34rem;
		}
	}
	.dn-map-plate {
		width: 100%;
		height: 100%;
	}
	.dn-map-canvas {
		display: block;
		width: 100%;
		height: 100%;
		touch-action: none;
		cursor: grab;
	}
	.dn-map-canvas:active {
		cursor: grabbing;
	}
	.dn-map-canvas.is-lasso,
	.dn-map-canvas.is-pin {
		cursor: crosshair;
	}
	.dn-map-canvas:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: -2px;
	}

	.dn-map-controls {
		position: absolute;
		right: 0.75rem;
		bottom: 0.75rem;
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
	}
	.dn-map-ctrl {
		display: grid;
		place-items: center;
		width: 2.25rem;
		height: 2.25rem;
		border: 1px solid var(--dn-line);
		border-radius: 0.375rem;
		background-color: var(--color-base-200);
		color: var(--color-base-content);
		cursor: pointer;
	}
	.dn-map-ctrl:hover {
		border-color: var(--color-secondary);
		color: var(--color-secondary);
	}
	.dn-map-ctrl:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: 2px;
	}
	.dn-map-ctrl.is-beacon {
		border-color: var(--color-secondary);
		color: var(--color-secondary);
	}
	@media (pointer: coarse) {
		.dn-map-ctrl {
			width: 2.75rem;
			height: 2.75rem;
		}
	}
</style>
