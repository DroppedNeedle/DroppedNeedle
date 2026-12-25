<!--
	Lazy-loaded HiDPI HTML5 <canvas> surveyor plate for the 2D Sound Map.
	Caches resolved CSS tokens on themeStore.resolved and prefers-contrast,
	coalesces draws via rAF, avoids redundant GPU backing reallocations, and
	handles Pan, Lasso, Pin A-B, Multi-Tag/Artist spotlight, Now Playing beacon,
	surveyor hover loupe, progressive zoom labels, pinch-zoom, and arrow keys.
-->
<script lang="ts">
	import { Crosshair, Minus, Plus, RotateCcw } from 'lucide-svelte';
	import { onMount, untrack } from 'svelte';
	import { SvelteMap } from 'svelte/reactivity';
	import { CURATED_SOUND_TAG_BITS } from '$lib/features/library/state/rules/types';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { themeStore } from '$lib/stores/theme.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import type { CuratedSoundTag, SoundMapResponse } from '../queries/soundQueries.svelte';
	import {
		albumScreenPos,
		MAP_LABEL_ZOOM_THRESHOLD,
		MAP_MAX_ZOOM,
		MAP_MIN_ZOOM,
		MAP_PADDING_PX,
		pointInPolygon,
		renderSoundMap,
		type MapPalette,
		type MapViewport
	} from './soundMapDraw';

	export type MapInteractionMode = 'pan' | 'lasso' | 'pin';

	interface Props {
		map: SoundMapResponse;
		mode: MapInteractionMode;
		selectedAlbumId: string | null;
		spotlightTags: readonly CuratedSoundTag[];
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
		spotlightTags,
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

	const HOVER_INSPECT_DEBOUNCE_MS = 120;
	const SWATCH_CLASSES = [
		'bg-primary',
		'bg-secondary',
		'bg-info',
		'bg-warning',
		'bg-success',
		'bg-error'
	] as const;

	let plateEl = $state<HTMLDivElement | null>(null);
	let canvasEl = $state<HTMLCanvasElement | null>(null);
	let width = $state(640);
	let height = $state(420);
	let sized = $state(false);
	let dpr = $state(1);
	let highContrast = $state(false);

	let backingWidth = 0;
	let backingHeight = 0;
	let rafId = 0;

	let zoom = $state(1);
	let panX = $state(0);
	let panY = $state(0);

	// Plain array for active pointers (zero proxy churn on pointermove).
	let dragging = false;
	let dragMoved = false;
	let downX = 0;
	let downY = 0;
	let lastPointerX = 0;
	let lastPointerY = 0;
	const activePointers: Array<{ id: number; x: number; y: number }> = [];
	let pinchStartDist = 0;
	let pinchStartZoom = 1;
	let hoveredIndex = $state<number | null>(null);
	let pinPreviewPoint = $state<{ x: number; y: number } | null>(null);
	let lassoPath = $state<{ x: number; y: number }[]>([]);
	let statusText = $state('');

	const viewport = $derived<MapViewport>({ width, height, zoom, panX, panY });

	const albumIndexById = $derived.by(() => {
		const idx = new SvelteMap<string, number>();
		for (let i = 0; i < map.album_ids.length; i++) {
			idx.set(map.album_ids[i], i);
		}
		return idx;
	});

	const requiredTagMask = $derived.by(() => {
		let mask = 0;
		for (const tag of spotlightTags) {
			mask |= CURATED_SOUND_TAG_BITS[tag] ?? 0;
		}
		return mask;
	});

	const nowPlayingIndex = $derived.by<number | null>(() => {
		const id = playerStore.currentQueueItem?.albumId;
		if (!id) return null;
		const hit = albumIndexById.get(id);
		return hit !== undefined ? hit : null;
	});

	const nextQueuedIndex = $derived.by<number | null>(() => {
		const queue = playerStore.queue;
		const curIdx = playerStore.currentIndex;
		if (curIdx < 0 || curIdx >= queue.length) return null;
		const order =
			playerStore.shuffleEnabled && playerStore.shuffleOrder.length === queue.length
				? playerStore.shuffleOrder
				: queue.map((_, i) => i);
		const curPos = order.indexOf(curIdx);
		if (curPos < 0) return null;
		for (let pos = curPos + 1; pos < order.length; pos++) {
			const albumId = queue[order[pos]]?.albumId;
			if (!albumId) continue;
			const hit = albumIndexById.get(albumId);
			if (hit !== undefined && hit !== nowPlayingIndex) return hit;
		}
		return null;
	});

	const legendSwatches = $derived.by(() => {
		const counts = new SvelteMap<number, number>();
		for (const tagIdx of map.primary_tags) {
			if (tagIdx === 255) continue;
			counts.set(tagIdx, (counts.get(tagIdx) ?? 0) + 1);
		}
		return [...counts.entries()]
			.sort((a, b) => b[1] - a[1])
			.slice(0, 4)
			.map(([tagIdx]) => ({
				tagIdx,
				label: map.tag_labels[tagIdx] ?? `Region ${tagIdx + 1}`,
				swatchClass: SWATCH_CLASSES[tagIdx % SWATCH_CLASSES.length]
			}));
	});

	// Cache resolved CSS tokens whenever theme or high-contrast preference changes.
	const palette = $derived.by<MapPalette>(() => {
		const resolvedTheme = themeStore.resolved;
		const hc = highContrast;
		const target = canvasEl ?? (typeof document !== 'undefined' ? document.documentElement : null);
		const style =
			target && typeof getComputedStyle === 'function' ? getComputedStyle(target) : null;
		const read = (prop: string, fallback: string) =>
			style?.getPropertyValue(prop).trim() || fallback;
		const isLight = resolvedTheme === 'light';

		const primary = read('--color-primary', 'currentColor');
		const secondary = read('--color-secondary', primary);
		const info = read('--color-info', secondary);
		const warning = read('--color-warning', primary);
		const success = read('--color-success', secondary);
		const error = read('--color-error', warning);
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
			tags: [primary, secondary, info, warning, success, error],
			isLight,
			highContrast: hc,
			monoFont: read('--font-mono', 'monospace')
		};
	});

	function clampPan(
		nextPanX: number,
		nextPanY: number,
		nextZoom: number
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

	function zoomAround(factor: number, anchorX = width / 2, anchorY = height / 2) {
		const nextZoom = Math.min(MAP_MAX_ZOOM, Math.max(MAP_MIN_ZOOM, zoom * factor));
		if (nextZoom === zoom) return;
		const ratio = nextZoom / zoom;
		const next = clampPan(
			anchorX - width / 2 - (anchorX - width / 2 - panX) * ratio,
			anchorY - height / 2 - (anchorY - height / 2 - panY) * ratio,
			nextZoom
		);
		panX = next.x;
		panY = next.y;
		zoom = nextZoom;
	}

	function resetView() {
		zoom = 1;
		panX = 0;
		panY = 0;
	}

	function centerOnIndex(index: number, targetZoom?: number) {
		const nextZoom = targetZoom !== undefined ? Math.max(zoom, targetZoom) : zoom;
		const usableW = Math.max(1, width - MAP_PADDING_PX * 2);
		const usableH = Math.max(1, height - MAP_PADDING_PX * 2);
		const baseX = MAP_PADDING_PX + (map.xs[index] / 65535) * usableW;
		const baseY = MAP_PADDING_PX + (map.ys[index] / 65535) * usableH;
		const clampedZoom = Math.min(MAP_MAX_ZOOM, Math.max(MAP_MIN_ZOOM, nextZoom));
		const next = clampPan(
			-(baseX - width / 2) * clampedZoom,
			-(baseY - height / 2) * clampedZoom,
			clampedZoom
		);
		zoom = clampedZoom;
		panX = next.x;
		panY = next.y;
	}

	function locatePlaying() {
		if (nowPlayingIndex === null) return;
		centerOnIndex(nowPlayingIndex, 2.2);
		onselectalbum(map.album_ids[nowPlayingIndex]);
		statusText = 'Centered on currently playing album';
	}

	function findNearestIndex(px: number, py: number, maxRadius: number): number | null {
		let bestIdx: number | null = null;
		let bestDistSq = maxRadius * maxRadius;
		for (let i = 0; i < map.album_ids.length; i++) {
			const pt = albumScreenPos(map, i, viewport);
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

	function drawCanvas() {
		const canvas = canvasEl;
		if (!canvas) return;
		const ctx = canvas.getContext('2d');
		if (!ctx) return;

		const targetW = Math.round(width * dpr);
		const targetH = Math.round(height * dpr);
		if (targetW !== backingWidth || targetH !== backingHeight) {
			backingWidth = targetW;
			backingHeight = targetH;
			canvas.width = targetW;
			canvas.height = targetH;
		}
		ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

		renderSoundMap({
			ctx,
			viewport,
			palette,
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
		});
	}

	function scheduleDraw() {
		if (rafId || !canvasEl) return;
		rafId = requestAnimationFrame(() => {
			rafId = 0;
			drawCanvas();
		});
	}

	let lastHandledFocusSeq = 0;
	$effect(() => {
		const req = focusAlbumRequest;
		if (!sized || !req || req.seq === lastHandledFocusSeq) return;
		const idx = albumIndexById.get(req.albumId);
		if (idx === undefined) return;
		lastHandledFocusSeq = req.seq;
		untrack(() => centerOnIndex(idx, 2.2));
	});

	// 120ms debounced desktop hover inspection for the surveyor loupe plate.
	$effect(() => {
		const idx = hoveredIndex;
		if (idx === null || idx >= map.album_ids.length) return;
		const albumId = map.album_ids[idx];
		if (!albumId || labelByAlbumId.has(albumId)) return;
		const timer = setTimeout(() => {
			onrequestlabels([albumId]);
		}, HOVER_INSPECT_DEBOUNCE_MS);
		return () => clearTimeout(timer);
	});

	// Debounced progressive zoom label inspection (up to 12 visible albums near center).
	$effect(() => {
		const vp = viewport;
		if (vp.zoom < MAP_LABEL_ZOOM_THRESHOLD || map.album_ids.length === 0) return;
		const timer = setTimeout(() => {
			const cx = vp.width / 2;
			const cy = vp.height / 2;
			const visible: { id: string; d2: number }[] = [];
			for (let i = 0; i < map.album_ids.length; i++) {
				const pt = albumScreenPos(map, i, vp);
				if (pt.x < 12 || pt.x > vp.width - 12 || pt.y < 12 || pt.y > vp.height - 12) continue;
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

	onMount(() => {
		const mq =
			typeof window.matchMedia === 'function'
				? window.matchMedia('(prefers-contrast: more)')
				: null;
		highContrast = mq?.matches ?? false;
		const onContrastChange = (event: MediaQueryListEvent) => {
			highContrast = event.matches;
		};
		mq?.addEventListener('change', onContrastChange);

		let observer: ResizeObserver | null = null;
		if (plateEl) {
			const updateSize = () => {
				if (!plateEl) return;
				const rect = plateEl.getBoundingClientRect();
				width = Math.max(240, Math.round(rect.width));
				height = Math.max(280, Math.round(rect.height));
				dpr = Math.min(2, window.devicePixelRatio || 1);
				sized = true;
				const clamped = clampPan(panX, panY, zoom);
				panX = clamped.x;
				panY = clamped.y;
			};
			updateSize();
			observer = new ResizeObserver(updateSize);
			observer.observe(plateEl);
		}

		return () => {
			mq?.removeEventListener('change', onContrastChange);
			observer?.disconnect();
			if (rafId) {
				cancelAnimationFrame(rafId);
				rafId = 0;
			}
		};
	});

	$effect(() => {
		void canvasEl;
		void palette;
		void viewport;
		void dpr;
		void map;
		void mode;
		void selectedAlbumId;
		void requiredTagMask;
		void spotlightArtistGroup;
		void lassoAlbumIds;
		void pinAAlbumId;
		void pinBAlbumId;
		void journeyAlbumIds;
		void labelByAlbumId;
		void nowPlayingIndex;
		void nextQueuedIndex;
		void hoveredIndex;
		void pinPreviewPoint;
		void lassoPath;
		scheduleDraw();
	});

	function canvasCoords(event: PointerEvent): { x: number; y: number } {
		const rect = canvasEl?.getBoundingClientRect();
		if (!rect) return { x: 0, y: 0 };
		return { x: event.clientX - rect.left, y: event.clientY - rect.top };
	}

	function upsertPointer(id: number, x: number, y: number) {
		const existing = activePointers.find((p) => p.id === id);
		if (existing) {
			existing.x = x;
			existing.y = y;
		} else {
			activePointers.push({ id, x, y });
		}
	}

	function removePointer(id: number) {
		const idx = activePointers.findIndex((p) => p.id === id);
		if (idx !== -1) activePointers.splice(idx, 1);
	}

	function handlePointerDown(event: PointerEvent) {
		if (!canvasEl) return;
		canvasEl.setPointerCapture(event.pointerId);
		const pt = canvasCoords(event);
		upsertPointer(event.pointerId, pt.x, pt.y);

		if (activePointers.length === 2) {
			const [a, b] = activePointers;
			pinchStartDist = Math.hypot(b.x - a.x, b.y - a.y);
			pinchStartZoom = zoom;
			dragging = false;
			lassoPath = [];
			return;
		}

		dragging = true;
		dragMoved = false;
		downX = pt.x;
		downY = pt.y;
		lastPointerX = pt.x;
		lastPointerY = pt.y;
		if (mode === 'lasso') {
			lassoPath = [pt];
		}
	}

	function handlePointerMove(event: PointerEvent) {
		const pt = canvasCoords(event);

		if (activePointers.some((p) => p.id === event.pointerId)) {
			upsertPointer(event.pointerId, pt.x, pt.y);
		}

		if (activePointers.length === 2) {
			const [a, b] = activePointers;
			const dist = Math.hypot(b.x - a.x, b.y - a.y);
			if (pinchStartDist > 10) {
				const target = Math.min(
					MAP_MAX_ZOOM,
					Math.max(MAP_MIN_ZOOM, pinchStartZoom * (dist / pinchStartDist))
				);
				zoomAround(target / zoom, (a.x + b.x) / 2, (a.y + b.y) / 2);
			}
			return;
		}

		if (dragging) {
			if (Math.hypot(pt.x - downX, pt.y - downY) > 4) dragMoved = true;

			if (mode === 'lasso') {
				const prev = lassoPath.at(-1);
				if (!prev || Math.hypot(pt.x - prev.x, pt.y - prev.y) > 5) {
					lassoPath = [...lassoPath, pt];
				}
			} else if (mode === 'pan') {
				const clamped = clampPan(panX + (pt.x - lastPointerX), panY + (pt.y - lastPointerY), zoom);
				panX = clamped.x;
				panY = clamped.y;
				lastPointerX = pt.x;
				lastPointerY = pt.y;
			}
			return;
		}

		if (mode === 'pin' && pinAAlbumId && !pinBAlbumId) {
			pinPreviewPoint = pt;
		} else if (pinPreviewPoint !== null) {
			pinPreviewPoint = null;
		}

		if (event.pointerType !== 'touch') {
			const hit = findNearestIndex(pt.x, pt.y, 16);
			if (hit !== hoveredIndex) hoveredIndex = hit;
		}
	}

	function handlePointerUp(event: PointerEvent) {
		const pt = canvasCoords(event);
		removePointer(event.pointerId);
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
					const dot = albumScreenPos(map, i, viewport);
					if (pointInPolygon(dot.x, dot.y, poly)) {
						selectedIds.push(map.album_ids[i]);
						totalTracks += map.track_counts[i] ?? 0;
					}
				}
				onlassoselect(selectedIds, totalTracks);
				const albumWord = selectedIds.length === 1 ? 'album' : 'albums';
				const trackWord = totalTracks === 1 ? 'track' : 'tracks';
				statusText =
					selectedIds.length > 0
						? `Lassoed ${selectedIds.length} ${albumWord} (${totalTracks} ${trackWord})`
						: 'No albums inside lasso';
			}
			return;
		}

		if (mode === 'pin' || !dragMoved) {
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
		removePointer(event.pointerId);
		dragging = false;
		lassoPath = [];
	}

	function handlePointerLeave() {
		if (hoveredIndex !== null) hoveredIndex = null;
		if (pinPreviewPoint !== null) pinPreviewPoint = null;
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

<div class="dn-map-stage">
	<div class="dn-map-plate" bind:this={plateEl}>
		<!-- HTML-AAM allows role="application" on interactive <canvas> (Tab/Shift+Tab stay unintercepted). -->
		<!-- svelte-ignore a11y_no_interactive_element_to_noninteractive_role -->
		<canvas
			bind:this={canvasEl}
			class="dn-map-canvas"
			class:is-lasso={mode === 'lasso'}
			class:is-pin={mode === 'pin'}
			role="application"
			aria-roledescription="interactive sound map"
			tabindex="0"
			aria-label="2D Sound Map showing {map.album_ids.length} mapped {map.album_ids.length === 1
				? 'album'
				: 'albums'}. Use arrow keys to step between albums and Enter to open actions."
			onpointerdown={handlePointerDown}
			onpointermove={handlePointerMove}
			onpointerup={handlePointerUp}
			onpointercancel={handlePointerCancel}
			onpointerleave={handlePointerLeave}
			onwheel={handleWheel}
			onkeydown={handleKeydown}
		></canvas>

		<!-- Kit surveyor zoom & view controls (44px min touch target on coarse pointers) -->
		<div class="dn-map-controls" role="group" aria-label="Map zoom and view controls">
			<IconButton
				variant="neutral"
				shape="square"
				size="sm"
				icon={Plus}
				label="Zoom in"
				class="dn-map-ctrl"
				onclick={() => zoomAround(1.35)}
			/>
			<IconButton
				variant="neutral"
				shape="square"
				size="sm"
				icon={Minus}
				label="Zoom out"
				class="dn-map-ctrl"
				onclick={() => zoomAround(1 / 1.35)}
			/>
			<IconButton
				variant="neutral"
				shape="square"
				size="sm"
				icon={RotateCcw}
				label="Reset map view"
				class="dn-map-ctrl"
				onclick={resetView}
			/>
			{#if nowPlayingIndex !== null}
				<IconButton
					variant="neutral"
					shape="square"
					size="sm"
					icon={Crosshair}
					label="Locate currently playing album"
					active
					class="dn-map-ctrl"
					onclick={locatePlaying}
				/>
			{/if}
		</div>
	</div>

	<div class="dn-map-legend" aria-hidden="true">
		<span>Dot size = analysed tracks</span>
		{#if legendSwatches.length > 0}
			<span class="dn-map-legend__swatches">
				{#each legendSwatches as item (item.tagIdx)}
					<span class="dn-map-legend__item">
						<span class="size-2 shrink-0 rounded-full {item.swatchClass}"></span>
						<span>{item.label}</span>
					</span>
				{/each}
			</span>
		{/if}
	</div>

	<span class="sr-only" role="status" aria-live="polite">{statusText}</span>
</div>

<style>
	.dn-map-stage {
		display: flex;
		flex-direction: column;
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
		position: relative;
		min-height: 0;
		flex: 1;
		width: 100%;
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
	@media (pointer: coarse) {
		.dn-map-controls :global(.dn-map-ctrl) {
			min-width: 2.75rem;
			min-height: 2.75rem;
		}
	}

	.dn-map-legend {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.375rem 0.75rem;
		border-top: 1px solid var(--dn-line);
		background-color: var(--color-base-200);
		padding: 0.375rem 0.75rem;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		letter-spacing: 0.06em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-map-legend__swatches {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.375rem 0.75rem;
	}
	.dn-map-legend__item {
		display: inline-flex;
		align-items: center;
		gap: 0.3125rem;
	}
</style>
