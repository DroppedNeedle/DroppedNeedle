<!--
	Lazy-loaded HiDPI HTML5 <canvas> archival vinyl-atlas plate for the 2D Sound Map.
	Caches resolved CSS tokens on themeStore.resolved and prefers-contrast,
	coalesces draws via rAF, avoids redundant GPU backing reallocations, and
	handles Pan, Lasso, Pin A-B, Multi-Tag/Artist evolution constellation, deep-zoom
	real album sleeves (>= 2.6x), smooth 260ms camera tweens, Now Playing beacon +
	Next vector, surveyor coordinate grid, hover loupe, pinch-zoom, and arrow keys.
-->
<script lang="ts">
	import { Crosshair, Headphones, Minus, Plus, RotateCcw, Square } from 'lucide-svelte';
	import { onMount, untrack } from 'svelte';
	import { readonlyMap, readonlySet } from '$lib/utils/collections';
	import { hasShortcutModifier } from '$lib/utils/keyboard';
	import {
		CURATED_SOUND_TAG_BITS,
		isCuratedSoundTag
	} from '$lib/features/library/state/rules/types';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { themeStore } from '$lib/stores/theme.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import type {
		CuratedSoundTag,
		SoundMapAlbumDetail,
		SoundMapAlbumTrackPoint,
		SoundMapResponse,
		TasteDriftEra
	} from '../queries/soundQueries.svelte';
	import {
		buildTagColorSlots,
		clampViewportPan,
		computeCenterIndex,
		computeCenterWorld,
		computeFitIndices,
		createSleeveCache,
		easeOutCubic,
		findDirectionalAlbumIndex,
		findNearestAlbumIndex,
		findNearestExplodedTrack,
		findNearestJourneyStopId,
		MAP_SLEEVE_ZOOM_THRESHOLD,
		matchesMapSpotlight,
		prefersReducedMotion,
		regionCentroidForTag,
		resolveMapPalette,
		type MapCamera,
		type MapLens,
		type MapSpotlightFilter
	} from './soundMapAtlas';
	import {
		albumScreenPos,
		MAP_LABEL_ZOOM_THRESHOLD,
		MAP_MAX_ZOOM,
		MAP_MIN_ZOOM,
		pointInPolygon,
		renderSoundMap,
		type MapPalette,
		type MapViewport
	} from './soundMapDraw';
	import SoundMapLegend, { type MapLegendSwatch } from './SoundMapLegend.svelte';

	export type MapInteractionMode = 'pan' | 'lasso' | 'pin';

	interface Props {
		map: SoundMapResponse;
		albumIndexById?: ReadonlyMap<string, number>;
		mode: MapInteractionMode;
		lens?: MapLens;
		selectedAlbumId: string | null;
		spotlightTags: readonly CuratedSoundTag[];
		spotlightArtistGroup: number | null;
		lassoAlbumIds: ReadonlySet<string>;
		pinAAlbumId: string | null;
		pinBAlbumId: string | null;
		journeyAlbumIds: readonly string[];
		driftEras?: readonly TasteDriftEra[];
		explodedAlbumId?: string | null;
		explodedTracks?: readonly SoundMapAlbumTrackPoint[];
		auditioningTrackId?: string | null;
		auditioningTitle?: string | null;
		auditionProgress?: number;
		detailByAlbumId: ReadonlyMap<string, SoundMapAlbumDetail>;
		focusAlbumRequest: { albumId: string; seq: number } | null;
		onselectalbum: (albumId: string) => void;
		onselectexplodedtrack?: (track: SoundMapAlbumTrackPoint) => void;
		onneedledropstart?: (target: { albumId: string; track?: SoundMapAlbumTrackPoint }) => void;
		onneedledropstop?: () => void;
		onpinclick: (albumId: string) => void;
		onlassoselect: (albumIds: string[], totalTracks: number) => void;
		onrequestlabels: (albumIds: string[]) => void;
		ontagschange: (tags: CuratedSoundTag[]) => void;
		onfocusinspector: () => void;
	}

	let {
		map,
		albumIndexById: passedAlbumIndexById,
		mode,
		lens = 'terrain',
		selectedAlbumId,
		spotlightTags,
		spotlightArtistGroup,
		lassoAlbumIds,
		pinAAlbumId,
		pinBAlbumId,
		journeyAlbumIds,
		driftEras = [],
		explodedAlbumId = null,
		explodedTracks = [],
		auditioningTrackId = null,
		auditioningTitle = null,
		auditionProgress = 0,
		detailByAlbumId,
		focusAlbumRequest,
		onselectalbum,
		onselectexplodedtrack,
		onneedledropstart,
		onneedledropstop,
		onpinclick,
		onlassoselect,
		onrequestlabels,
		ontagschange,
		onfocusinspector
	}: Props = $props();

	const HOVER_INSPECT_DEBOUNCE_MS = 120;
	const CAMERA_TWEEN_MS = 260;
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
	let tweenRafId = 0;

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
	let multiTouchGesture = false;
	let hoveredIndex = $state<number | null>(null);
	let hoveredExplodedTrackId = $state<string | null>(null);
	let spaceAuditionHeld = false;
	let pinPreviewPoint = $state<{ x: number; y: number } | null>(null);
	// Plain array: scheduleDraw() drives canvas repaints with zero proxy or copy churn.
	let lassoPath: { x: number; y: number }[] = [];
	let statusText = $state('');

	const sleeveCache = createSleeveCache(() => scheduleDraw(), 48);

	const viewport = $derived<MapViewport>({ width, height, zoom, panX, panY });

	const albumIndexById = $derived.by(() => {
		if (passedAlbumIndexById) return passedAlbumIndexById;
		const idx = readonlyMap<string, number>();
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

	const spotlightFilter = $derived<MapSpotlightFilter>({
		requiredTagMask,
		spotlightArtistGroup
	});

	const nowPlayingIndex = $derived.by<number | null>(() => {
		const item = playerStore.currentQueueItem;
		const id = item?.localAlbumId || item?.albumId;
		if (!id) return null;
		const hit = albumIndexById.get(id);
		return hit !== undefined ? hit : null;
	});

	const nextQueuedIndex = $derived.by<number | null>(() => {
		const queue = playerStore.queue;
		const curIdx = playerStore.currentIndex;
		if (curIdx < 0 || curIdx >= queue.length) return null;
		if (playerStore.shuffleEnabled && playerStore.shuffleOrder.length === queue.length) {
			const order = playerStore.shuffleOrder;
			const curPos = order.indexOf(curIdx);
			if (curPos < 0) return null;
			for (let pos = curPos + 1; pos < order.length; pos++) {
				const entry = queue[order[pos]];
				const albumId = entry?.localAlbumId || entry?.albumId;
				if (!albumId) continue;
				const hit = albumIndexById.get(albumId);
				if (hit !== undefined && hit !== nowPlayingIndex) return hit;
			}
			return null;
		}
		for (let i = curIdx + 1; i < queue.length; i++) {
			const entry = queue[i];
			const albumId = entry?.localAlbumId || entry?.albumId;
			if (!albumId) continue;
			const hit = albumIndexById.get(albumId);
			if (hit !== undefined && hit !== nowPlayingIndex) return hit;
		}
		return null;
	});

	const tagColorSlots = $derived(buildTagColorSlots(map.primary_tags));

	const legendSwatches = $derived.by(() =>
		tagColorSlots.rankedTags.slice(0, 6).map(({ tagIdx, slot }) => {
			const label = map.tag_labels[tagIdx] ?? `Region ${tagIdx + 1}`;
			const slug = label.trim().toLowerCase().replace(/\s+/g, '_');
			const curatedTag: CuratedSoundTag | null = isCuratedSoundTag(slug) ? slug : null;
			return {
				tagIdx,
				label,
				curatedTag,
				swatchClass: SWATCH_CLASSES[slot % SWATCH_CLASSES.length]
			};
		})
	);

	// Up to 12 visible albums near viewport center eligible for deep-zoom sleeves (>= 2.6x).
	const visibleSleeveIds = $derived.by<ReadonlySet<string>>(() => {
		const out = readonlySet<string>();
		const vp = viewport;
		if (vp.zoom < MAP_SLEEVE_ZOOM_THRESHOLD || map.album_ids.length === 0) return out;
		const cx = vp.width / 2;
		const cy = vp.height / 2;
		const hasSpotlight = requiredTagMask !== 0 || spotlightArtistGroup !== null;
		const candidates: { id: string; d2: number }[] = [];

		for (let i = 0; i < map.album_ids.length; i++) {
			const pt = albumScreenPos(map, i, vp);
			if (pt.x < 12 || pt.x > vp.width - 12 || pt.y < 12 || pt.y > vp.height - 12) continue;
			if (hasSpotlight && !matchesMapSpotlight(map, i, requiredTagMask, spotlightArtistGroup)) {
				continue;
			}
			const id = map.album_ids[i];
			const dx = pt.x - cx;
			const dy = pt.y - cy;
			const d2 = id === selectedAlbumId ? -1 : dx * dx + dy * dy;
			candidates.push({ id, d2 });
		}
		candidates.sort((a, b) => a.d2 - b.d2);
		for (const item of candidates.slice(0, 12)) out.add(item.id);
		return out;
	});

	// Cache resolved CSS tokens whenever theme or high-contrast preference changes.
	const palette = $derived.by<MapPalette>(() => {
		const target = canvasEl ?? (typeof document !== 'undefined' ? document.documentElement : null);
		return resolveMapPalette(target, themeStore.resolved, highContrast);
	});

	function cancelCameraTween() {
		if (tweenRafId) {
			cancelAnimationFrame(tweenRafId);
			tweenRafId = 0;
		}
	}

	function animateViewportTo(target: MapCamera, durationMs = CAMERA_TWEEN_MS) {
		cancelCameraTween();
		const targetZoom = Math.min(MAP_MAX_ZOOM, Math.max(MAP_MIN_ZOOM, target.zoom));
		const clamped = clampViewportPan(target.panX, target.panY, targetZoom, width, height);
		const startZoom = zoom;
		const startPanX = panX;
		const startPanY = panY;

		const negligible =
			Math.abs(targetZoom - startZoom) < 0.002 &&
			Math.abs(clamped.x - startPanX) < 0.5 &&
			Math.abs(clamped.y - startPanY) < 0.5;
		if (
			negligible ||
			durationMs <= 0 ||
			prefersReducedMotion() ||
			typeof requestAnimationFrame !== 'function'
		) {
			zoom = targetZoom;
			panX = clamped.x;
			panY = clamped.y;
			return;
		}

		const startTime = performance.now();
		const step = (now: number) => {
			const elapsed = now - startTime;
			const progress = Math.min(1, elapsed / durationMs);
			const eased = easeOutCubic(progress);
			zoom = startZoom + (targetZoom - startZoom) * eased;
			panX = startPanX + (clamped.x - startPanX) * eased;
			panY = startPanY + (clamped.y - startPanY) * eased;
			if (progress < 1) {
				tweenRafId = requestAnimationFrame(step);
			} else {
				tweenRafId = 0;
				zoom = targetZoom;
				panX = clamped.x;
				panY = clamped.y;
			}
		};
		tweenRafId = requestAnimationFrame(step);
	}

	function fitIndices(indices: readonly number[], maxZoom = 4.2) {
		if (indices.length === 0) return;
		animateViewportTo(computeFitIndices(map, indices, width, height, maxZoom));
	}

	function zoomAround(factor: number, anchorX = width / 2, anchorY = height / 2, animate = false) {
		const nextZoom = Math.min(MAP_MAX_ZOOM, Math.max(MAP_MIN_ZOOM, zoom * factor));
		if (nextZoom === zoom) return;
		const ratio = nextZoom / zoom;
		const next = clampViewportPan(
			anchorX - width / 2 - (anchorX - width / 2 - panX) * ratio,
			anchorY - height / 2 - (anchorY - height / 2 - panY) * ratio,
			nextZoom,
			width,
			height
		);
		if (animate) {
			animateViewportTo({ zoom: nextZoom, panX: next.x, panY: next.y }, 160);
		} else {
			cancelCameraTween();
			panX = next.x;
			panY = next.y;
			zoom = nextZoom;
		}
	}

	function resetView() {
		animateViewportTo({ zoom: 1, panX: 0, panY: 0 });
	}

	function centerOnIndex(index: number, targetZoom?: number) {
		const nextZoom = targetZoom !== undefined ? Math.max(zoom, targetZoom) : zoom;
		animateViewportTo(computeCenterIndex(map, index, width, height, nextZoom));
	}

	function locatePlaying() {
		if (nowPlayingIndex === null) return;
		centerOnIndex(nowPlayingIndex, 2.2);
		onselectalbum(map.album_ids[nowPlayingIndex]);
		statusText = 'Centered on currently playing album';
	}

	function handleLegendFocus(item: MapLegendSwatch) {
		const alreadyActive =
			item.curatedTag !== null &&
			spotlightTags.length === 1 &&
			spotlightTags[0] === item.curatedTag;
		if (alreadyActive) {
			ontagschange([]);
			resetView();
			statusText = `Cleared ${item.label} spotlight`;
			return;
		}
		if (item.curatedTag !== null) {
			ontagschange([item.curatedTag]);
		} else if (spotlightTags.length > 0) {
			ontagschange([]);
		}
		const centroid = regionCentroidForTag(map, item.tagIdx);
		if (centroid) {
			animateViewportTo(
				computeCenterWorld(centroid.nx, centroid.ny, width, height, Math.max(zoom, 1.9))
			);
		}
		statusText = `Focused ${item.label} region`;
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
			tagSlotByIdx: tagColorSlots.slotByTag,
			mode,
			lens,
			selectedAlbumId,
			requiredTagMask,
			spotlightArtistGroup,
			lassoAlbumIds,
			pinAAlbumId,
			pinBAlbumId,
			journeyAlbumIds,
			driftEras,
			explodedAlbumId,
			explodedTracks,
			hoveredExplodedTrackId,
			auditioningTrackId,
			detailByAlbumId,
			sleeveAlbumIds: visibleSleeveIds,
			getSleeveImage: (id) => sleeveCache.getLoaded(id),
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

	// Find album / deep-linked ?album= camera focus.
	let lastHandledFocusSeq = 0;
	$effect(() => {
		const req = focusAlbumRequest;
		if (!sized || !req || req.seq === lastHandledFocusSeq) return;
		const idx = albumIndexById.get(req.albumId);
		if (idx === undefined) return;
		lastHandledFocusSeq = req.seq;
		untrack(() => centerOnIndex(idx, 2.2));
	});

	// Auto-frame when a Sonic Journey is plotted onto the plate.
	let lastFramedJourneyKey = '';
	$effect(() => {
		const key = journeyAlbumIds.join(',');
		if (!sized || !key) {
			if (!key) lastFramedJourneyKey = '';
			return;
		}
		if (key === lastFramedJourneyKey) return;
		const indices: number[] = [];
		for (const id of journeyAlbumIds) {
			const idx = albumIndexById.get(id);
			if (idx !== undefined) indices.push(idx);
		}
		if (indices.length === 0) return;
		lastFramedJourneyKey = key;
		untrack(() => fitIndices(indices, 3.6));
	});

	// Auto-frame when Artist spread toggles on.
	let lastFramedArtistGroup: number | null = null;
	$effect(() => {
		const group = spotlightArtistGroup;
		if (!sized || group === null) {
			if (group === null) lastFramedArtistGroup = null;
			return;
		}
		if (group === lastFramedArtistGroup) return;
		const indices: number[] = [];
		for (let i = 0; i < map.artist_groups.length; i++) {
			if (map.artist_groups[i] === group) indices.push(i);
		}
		if (indices.length === 0) return;
		lastFramedArtistGroup = group;
		untrack(() => fitIndices(indices, 3.6));
	});

	// 120ms debounced desktop hover inspection for the surveyor loupe plate.
	$effect(() => {
		const idx = hoveredIndex;
		if (idx === null || idx >= map.album_ids.length) return;
		const albumId = map.album_ids[idx];
		if (!albumId || detailByAlbumId.has(albumId)) return;
		const timer = setTimeout(() => {
			onrequestlabels([albumId]);
		}, HOVER_INSPECT_DEBOUNCE_MS);
		return () => clearTimeout(timer);
	});

	// Debounced progressive zoom inspection (up to 12 visible albums near center).
	$effect(() => {
		const vp = viewport;
		const tagMask = requiredTagMask;
		const artistGroup = spotlightArtistGroup;
		if (vp.zoom < MAP_LABEL_ZOOM_THRESHOLD || map.album_ids.length === 0) return;
		const timer = setTimeout(() => {
			const cx = vp.width / 2;
			const cy = vp.height / 2;
			const hasSpotlight = tagMask !== 0 || artistGroup !== null;
			const visible: { id: string; d2: number }[] = [];
			for (let i = 0; i < map.album_ids.length; i++) {
				if (hasSpotlight && !matchesMapSpotlight(map, i, tagMask, artistGroup)) continue;
				const pt = albumScreenPos(map, i, vp);
				if (pt.x < 12 || pt.x > vp.width - 12 || pt.y < 12 || pt.y > vp.height - 12) continue;
				const id = map.album_ids[i];
				if (detailByAlbumId.has(id)) continue;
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

	// Prefetch bounded LRU sleeves (>= 2.6x) strictly for inspected albums with art_missing === false.
	$effect(() => {
		if (visibleSleeveIds.size === 0) return;
		for (const albumId of visibleSleeveIds) {
			const detail = detailByAlbumId.get(albumId);
			if (!detail || detail.art_missing) continue;
			sleeveCache.request(albumId, false);
		}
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

		// Watch dynamic window.devicePixelRatio changes (e.g. moving across monitors).
		let dprMq: MediaQueryList | null = null;
		let removeDprListener = () => {};
		const watchDpr = () => {
			removeDprListener();
			if (typeof window.matchMedia !== 'function') return;
			const cur = window.devicePixelRatio || 1;
			dpr = Math.min(2, cur);
			const nextMq = window.matchMedia(`(resolution: ${cur}dppx)`);
			const onDprChange = () => watchDpr();
			nextMq.addEventListener('change', onDprChange, { once: true });
			dprMq = nextMq;
			removeDprListener = () => {
				dprMq?.removeEventListener('change', onDprChange);
				dprMq = null;
			};
		};
		watchDpr();

		let observer: ResizeObserver | null = null;
		if (plateEl) {
			const updateSize = () => {
				if (!plateEl) return;
				const rect = plateEl.getBoundingClientRect();
				width = Math.max(240, Math.round(rect.width));
				height = Math.max(280, Math.round(rect.height));
				dpr = Math.min(2, window.devicePixelRatio || 1);
				sized = true;
				const clamped = clampViewportPan(panX, panY, zoom, width, height);
				panX = clamped.x;
				panY = clamped.y;
			};
			updateSize();
			observer = new ResizeObserver(updateSize);
			observer.observe(plateEl);
		}

		return () => {
			mq?.removeEventListener('change', onContrastChange);
			removeDprListener();
			observer?.disconnect();
			cancelCameraTween();
			sleeveCache.destroy();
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
		void tagColorSlots;
		void mode;
		void lens;
		void selectedAlbumId;
		void requiredTagMask;
		void spotlightArtistGroup;
		void lassoAlbumIds;
		void pinAAlbumId;
		void pinBAlbumId;
		void journeyAlbumIds;
		void driftEras;
		void explodedAlbumId;
		void explodedTracks;
		void hoveredExplodedTrackId;
		void auditioningTrackId;
		void detailByAlbumId.size;
		void visibleSleeveIds;
		void nowPlayingIndex;
		void nextQueuedIndex;
		void hoveredIndex;
		void pinPreviewPoint;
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

	function hitExplodedTrack(px: number, py: number, maxRadius: number): SoundMapAlbumTrackPoint | null {
		if (!explodedAlbumId || explodedTracks.length === 0) return null;
		const expIdx = albumIndexById.get(explodedAlbumId);
		if (expIdx === undefined) return null;
		const center = albumScreenPos(map, expIdx, viewport);
		return findNearestExplodedTrack(center, explodedTracks, viewport.zoom, px, py, maxRadius);
	}

	function handlePointerDown(event: PointerEvent) {
		if (!canvasEl) return;
		// Guard right-click / non-primary mouse buttons so context menu never starts pan/lasso/pin.
		if (event.pointerType === 'mouse' && event.button !== 0) return;

		cancelCameraTween();
		canvasEl.setPointerCapture(event.pointerId);
		const pt = canvasCoords(event);
		upsertPointer(event.pointerId, pt.x, pt.y);

		// 3+ finger touch gestures cancel active pinch/drag cleanly without clobbering or submitting a lasso.
		if (activePointers.length > 2) {
			multiTouchGesture = true;
			dragging = false;
			pinchStartDist = 0;
			return;
		}

		if (activePointers.length === 2) {
			multiTouchGesture = true;
			const [a, b] = activePointers;
			pinchStartDist = Math.hypot(b.x - a.x, b.y - a.y);
			pinchStartZoom = zoom;
			dragging = false;
			if (lassoPath.length > 0) {
				lassoPath = [];
				scheduleDraw();
			}
			return;
		}

		multiTouchGesture = false;
		dragging = true;
		dragMoved = false;
		downX = pt.x;
		downY = pt.y;
		lastPointerX = pt.x;
		lastPointerY = pt.y;
		if (mode === 'lasso') {
			lassoPath = [pt];
			scheduleDraw();
		}
	}

	function handlePointerMove(event: PointerEvent) {
		const pt = canvasCoords(event);

		if (activePointers.some((p) => p.id === event.pointerId)) {
			upsertPointer(event.pointerId, pt.x, pt.y);
		}

		if (activePointers.length > 2) {
			return;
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
					lassoPath.push(pt);
					scheduleDraw();
				}
			} else if (mode === 'pan') {
				const clamped = clampViewportPan(
					panX + (pt.x - lastPointerX),
					panY + (pt.y - lastPointerY),
					zoom,
					width,
					height
				);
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
			const explodedHit = hitExplodedTrack(pt.x, pt.y, 12);
			const nextExplodedId = explodedHit?.track_id ?? null;
			if (nextExplodedId !== hoveredExplodedTrackId) {
				hoveredExplodedTrackId = nextExplodedId;
			}
			if (explodedHit) {
				if (hoveredIndex !== null) hoveredIndex = null;
				return;
			}
			const hit = findNearestAlbumIndex(map, viewport, pt.x, pt.y, 16, spotlightFilter);
			if (hit !== hoveredIndex) hoveredIndex = hit;
		}
	}

	function handlePointerUp(event: PointerEvent) {
		const pt = canvasCoords(event);
		removePointer(event.pointerId);
		if (canvasEl?.hasPointerCapture(event.pointerId)) {
			canvasEl.releasePointerCapture(event.pointerId);
		}
		if (multiTouchGesture) {
			if (activePointers.length === 0) multiTouchGesture = false;
			dragging = false;
			return;
		}
		if (!dragging) return;
		dragging = false;

		if (mode === 'lasso') {
			const poly = lassoPath;
			lassoPath = [];
			scheduleDraw();
			if (poly.length >= 3) {
				const hasSpotlight = requiredTagMask !== 0 || spotlightArtistGroup !== null;
				const selectedIds: string[] = [];
				let totalTracks = 0;
				for (let i = 0; i < map.album_ids.length; i++) {
					if (
						hasSpotlight &&
						!matchesMapSpotlight(map, i, requiredTagMask, spotlightArtistGroup)
					) {
						continue;
					}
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
			if (mode === 'pan') {
				const explodedHit = hitExplodedTrack(pt.x, pt.y, event.pointerType === 'touch' ? 22 : 12);
				if (explodedHit) {
					onselectexplodedtrack?.(explodedHit);
					return;
				}
			}
			if (journeyAlbumIds.length > 0) {
				const stopId = findNearestJourneyStopId(
					map,
					viewport,
					journeyAlbumIds,
					albumIndexById,
					pt.x,
					pt.y,
					event.pointerType === 'touch' ? 22 : 13
				);
				if (stopId) {
					if (mode === 'pin') {
						onpinclick(stopId);
					} else {
						onselectalbum(stopId);
					}
					return;
				}
			}
			const idx = findNearestAlbumIndex(map, viewport, pt.x, pt.y, hitRadius, spotlightFilter);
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
		if (activePointers.length === 0) multiTouchGesture = false;
		dragging = false;
		if (lassoPath.length > 0) {
			lassoPath = [];
			scheduleDraw();
		}
	}

	function handlePointerLeave() {
		if (hoveredIndex !== null) hoveredIndex = null;
		if (hoveredExplodedTrackId !== null) hoveredExplodedTrackId = null;
		if (pinPreviewPoint !== null) pinPreviewPoint = null;
	}

	function handleWheel(event: WheelEvent) {
		event.preventDefault();
		cancelCameraTween();
		const rect = canvasEl?.getBoundingClientRect();
		const x = rect ? event.clientX - rect.left : width / 2;
		const y = rect ? event.clientY - rect.top : height / 2;
		const factor = event.deltaY < 0 ? 1.18 : 1 / 1.18;
		zoomAround(factor, x, y);
	}

	function handleKeydown(event: KeyboardEvent) {
		if (event.defaultPrevented || hasShortcutModifier(event) || map.album_ids.length === 0) return;

		// Hold Spacebar for 10-second non-destructive Needle-Drop audition.
		if (event.key === ' ') {
			event.preventDefault();
			event.stopPropagation();
			if (event.repeat || spaceAuditionHeld) return;
			const explodedTrack = hoveredExplodedTrackId
				? explodedTracks.find((t) => t.track_id === hoveredExplodedTrackId)
				: undefined;
			const targetAlbumId =
				explodedTrack?.album_id ??
				(hoveredIndex !== null ? map.album_ids[hoveredIndex] : null) ??
				selectedAlbumId;
			if (targetAlbumId) {
				spaceAuditionHeld = true;
				onneedledropstart?.({ albumId: targetAlbumId, track: explodedTrack });
			}
			return;
		}

		if (event.key === 'Enter' && selectedAlbumId) {
			event.preventDefault();
			event.stopPropagation();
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
		event.stopPropagation();

		const curIdx = selectedAlbumId ? (albumIndexById.get(selectedAlbumId) ?? 0) : 0;
		const targetIdx = findDirectionalAlbumIndex(map, curIdx, vec[0], vec[1], spotlightFilter);
		onselectalbum(map.album_ids[targetIdx]);

		// Pan camera smoothly when keyboard navigation moves selection near/off viewport edge while zoomed.
		if (zoom > 1.01) {
			const pt = albumScreenPos(map, targetIdx, viewport);
			const edgeMargin = 48;
			if (
				pt.x < edgeMargin ||
				pt.x > width - edgeMargin ||
				pt.y < edgeMargin ||
				pt.y > height - edgeMargin
			) {
				centerOnIndex(targetIdx);
			}
		}

		const title = detailByAlbumId.get(map.album_ids[targetIdx])?.title;
		statusText = title
			? `Focused ${title}`
			: `Focused album ${targetIdx + 1} of ${map.album_ids.length}`;
	}

	function handleKeyup(event: KeyboardEvent) {
		if (event.key === ' ' && spaceAuditionHeld) {
			spaceAuditionHeld = false;
			onneedledropstop?.();
		}
	}

	function handleCanvasBlur() {
		if (spaceAuditionHeld) {
			spaceAuditionHeld = false;
			onneedledropstop?.();
		}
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
			data-keyboard-scope
			role="application"
			aria-roledescription="interactive sound map"
			tabindex="0"
			aria-label="2D Sound Map showing {map.album_ids.length} mapped {map.album_ids.length === 1
				? 'album'
				: 'albums'}. Use arrow keys to step between albums, hold Space to audition, and Enter to open actions."
			onpointerdown={handlePointerDown}
			onpointermove={handlePointerMove}
			onpointerup={handlePointerUp}
			onpointercancel={handlePointerCancel}
			onpointerleave={handlePointerLeave}
			onwheel={handleWheel}
			onkeydown={handleKeydown}
			onkeyup={handleKeyup}
			onblur={handleCanvasBlur}
		></canvas>

		{#if auditioningTitle}
			<div class="dn-map-audition" role="status" aria-live="polite">
				<Headphones class="size-3.5 shrink-0 text-secondary" aria-hidden="true" />
				<span class="min-w-0 truncate">{auditioningTitle}</span>
				<span class="dn-map-audition__bar" aria-hidden="true">
					<span
						class="dn-map-audition__fill"
						style:transform={`scaleX(${Math.max(0, Math.min(1, auditionProgress))})`}
					></span>
				</span>
				<button
					type="button"
					class="dn-map-audition__stop"
					aria-label="Stop needle-drop preview"
					onclick={() => onneedledropstop?.()}
				>
					<Square class="size-3 fill-current" aria-hidden="true" />
				</button>
			</div>
		{/if}

		<!-- Kit surveyor zoom & view controls (44px min touch target on coarse pointers) -->
		<div class="dn-map-controls" role="group" aria-label="Map zoom and view controls">
			<IconButton
				variant="neutral"
				shape="square"
				size="sm"
				icon={Plus}
				label="Zoom in"
				class="dn-map-ctrl"
				onclick={() => zoomAround(1.35, width / 2, height / 2, true)}
			/>
			<IconButton
				variant="neutral"
				shape="square"
				size="sm"
				icon={Minus}
				label="Zoom out"
				class="dn-map-ctrl"
				onclick={() => zoomAround(1 / 1.35, width / 2, height / 2, true)}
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

	<SoundMapLegend {lens} {legendSwatches} {spotlightTags} onfocusregion={handleLegendFocus} />

	<span class="sr-only" role="status" aria-live="polite">{statusText}</span>
</div>

<style>
	.dn-map-stage {
		display: flex;
		flex-direction: column;
		width: 100%;
		height: clamp(
			19rem,
			calc(100dvh - var(--ms-player-clearance, 5.5rem) - var(--ms-bottom-nav-offset, 0px) - 16rem),
			26rem
		);
		overflow: hidden;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-box);
		background-color: var(--color-base-200);
	}
	@media (min-width: 1024px) {
		.dn-map-stage {
			height: clamp(24rem, calc(100dvh - var(--ms-player-clearance, 5.5rem) - 15rem), 34rem);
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
	.dn-map-audition {
		position: absolute;
		left: 0.75rem;
		bottom: 0.75rem;
		max-width: calc(100% - 4.75rem);
		display: inline-flex;
		align-items: center;
		gap: 0.5rem;
		padding: 0.375rem 0.625rem;
		border: 1px solid var(--color-secondary);
		border-radius: var(--radius-field);
		background-color: var(--color-base-100);
		color: var(--color-base-content);
		font-family: var(--font-mono);
		font-size: 0.75rem;
	}
	.dn-map-audition__bar {
		width: 3rem;
		height: 3px;
		flex: none;
		overflow: hidden;
		background-color: var(--dn-line);
	}
	.dn-map-audition__fill {
		display: block;
		width: 100%;
		height: 100%;
		transform-origin: left center;
		background-color: var(--color-secondary);
	}
	.dn-map-audition__stop {
		display: inline-flex;
		align-items: center;
		justify-content: center;
		width: 1.375rem;
		height: 1.375rem;
		flex: none;
		border: 1px solid var(--dn-edge);
		border-radius: var(--radius-field);
		color: var(--color-base-content);
		cursor: pointer;
	}
	.dn-map-audition__stop:hover {
		border-color: var(--color-secondary);
	}
	@media (pointer: coarse) {
		.dn-map-controls :global(.dn-map-ctrl) {
			min-width: 2.75rem;
			min-height: 2.75rem;
		}
	}
</style>
