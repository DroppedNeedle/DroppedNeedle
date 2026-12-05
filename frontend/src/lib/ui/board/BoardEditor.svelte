<!--
	Arranging a Board, loaded only when a board is first arranged. The board
	becomes a cutting mat and each widget a slip with a tape carrying its name
	and size: the tape is the handle (drag it, or Space to pick it up), the
	X disc hides, the pencil edits a custom widget and the folded corner
	resizes. Under 768px each widget folds into a 56px slip with Move up,
	Move down and Options. The widget's own content is inert while arranging.
	A move shows live while it is carried and reaches `onchange` once, on the
	drop; a resize once, on release. One quiet status line says what
	happened. Measured once per gesture and once per reflow, never while the
	pointer moves; everything still under reduced motion.
-->
<script lang="ts" generics="T extends BoardItemMeta">
	import { tick, type Snippet } from 'svelte';
	import { prefersReducedMotion } from 'svelte/motion';
	import { ChevronDown, ChevronUp, Ellipsis, EyeOff, GripVertical, Pencil, X } from 'lucide-svelte';
	import Button from '../Button.svelte';
	import IconButton from '../IconButton.svelte';
	import SegmentedChoice from '../SegmentedChoice.svelte';
	import Tape from '../Tape.svelte';
	import {
		DRAG_THRESHOLD_PX,
		EASE_IN,
		EASE_OVERSHOOT,
		EASE_SPRING,
		MOTION_MS,
		SLIP_HOLD_MS,
		autoScrollStep,
		blendVelocity,
		canResize,
		closeGate,
		computeResizeSnap,
		findInsertIndex,
		mayRetarget,
		moveInList,
		openGate,
		reduceKeyboard,
		reduceSlips,
		resizeOptions,
		resizeReadout,
		sizeWords,
		slipSize,
		stepSize,
		stepTilt,
		tapeSize,
		widthChoices,
		type Carried,
		type KeyboardAction,
		type ResizeOption,
		type ResizeSnap,
		type RetargetGate,
		type SlipAction,
		type SlotBox
	} from './boardEngine';
	import {
		packBoard,
		perRowFor,
		tracksFor,
		type BoardBreakpoint,
		type BoardItemMeta,
		type BoardWidgetContext,
		type BoardWidth,
		type PackedItem
	} from './layout';
	import './board-editor.css';

	interface Props {
		items: readonly T[];
		widget: Snippet<[BoardWidgetContext<T>]>;
		breakpoint: BoardBreakpoint;
		/** Covers across the whole board, from Board's one ResizeObserver. */
		across: number;
		label: string;
		tapeLook: 'acid' | 'inverse';
		onchange?: (items: T[]) => void;
		onhide?: (item: T, index: number) => void;
		onedit?: (item: T) => void;
	}

	let { items, widget, breakpoint, across, label, tapeLook, onchange, onhide, onedit }: Props =
		$props();

	const helpId = $props.id();
	const FLIP = 'dn-board-flip';

	// The list as a gesture shows it, before it reaches onchange.
	let draft = $state.raw<readonly T[] | null>(null);
	// The DOM order held still while a gesture runs; CSS `order` shows the draft.
	let stableIds = $state.raw<string[] | null>(null);
	let carried = $state.raw<Carried<T> | null>(null);
	let landingId = $state<string | null>(null);
	let liftedId = $state<string | null>(null);
	let resizingId = $state<string | null>(null);
	let resizeGhost = $state<{
		left: number;
		top: number;
		width: number;
		height: number;
		readout: string;
		limit: boolean;
		give: boolean;
	} | null>(null);
	let openOptions = $state<string | null>(null);
	let announcement = $state('');
	let entering = $state(!prefersReducedMotion.current);

	let root = $state<HTMLElement | null>(null);
	let boardEl = $state<HTMLElement | null>(null);

	const shown = $derived(draft ?? items);
	const phone = $derived(breakpoint === 'phone');
	const tracks = $derived(tracksFor(breakpoint));
	const packed = $derived(packBoard(shown, breakpoint, true));
	const byId = $derived(new Map(packed.map((entry) => [entry.item.id, entry])));
	const domIds = $derived.by(() => {
		const ids = shown.map((item) => item.id);
		if (!stableIds) return ids;
		const kept = stableIds.filter((id) => byId.has(id));
		return [...kept, ...ids.filter((id) => !kept.includes(id))];
	});

	// A registry of the slots' nodes, read by measuring code, never by the template.
	const slotEls = new Map<string, HTMLElement>(); // eslint-disable-line svelte/prefer-svelte-reactivity
	let destroyed = false;

	function track(id: string) {
		return (node: HTMLElement) => {
			slotEls.set(id, node);
			return () => {
				if (slotEls.get(id) === node) slotEls.delete(id);
			};
		};
	}

	let announceFrame = 0;
	function announce(message: string) {
		if (!message) return;
		announcement = '';
		cancelAnimationFrame(announceFrame);
		announceFrame = requestAnimationFrame(() => (announcement = message));
	}

	function place(id: string): string {
		return `${shown.findIndex((item) => item.id === id) + 1} of ${shown.length}`;
	}

	function titleOf(id: string): string {
		return shown.find((item) => item.id === id)?.title ?? '';
	}

	function handleLabel(entry: PackedItem<T>): string {
		return `${entry.item.title}, ${sizeWords(entry.item, entry.fillsRow)}, ${entry.index + 1} of ${packed.length}`;
	}

	function focusHandle(id: string) {
		slotEls.get(id)?.querySelector<HTMLElement>('[data-board-handle]')?.focus();
	}

	function capture(target: HTMLElement, pointerId: number): boolean {
		try {
			target.setPointerCapture(pointerId);
			return true;
		} catch {
			// the pointer already went up or away: there is nothing to carry
			return false;
		}
	}

	// ---- reflow: neighbours glide from where they were (FLIP, translate only) ----

	let flipBefore: Map<string, DOMRect> | null = null;
	let flipBreakpoint: BoardBreakpoint | null = null;
	let keepFocus: HTMLElement | null = null;
	let knownIds: Set<string> | null = null;
	let resizedId: string | null = null;

	function measure(): Map<string, DOMRect> {
		const rects = new Map<string, DOMRect>(); // eslint-disable-line svelte/prefer-svelte-reactivity
		for (const [id, el] of slotEls) rects.set(id, el.getBoundingClientRect());
		return rects;
	}

	function cancelFlip(el: HTMLElement) {
		for (const animation of el.getAnimations()) if (animation.id === FLIP) animation.cancel();
	}

	function flipFrom(before: Map<string, DOMRect>) {
		const slots = [...slotEls].filter(([id]) => id !== liftedId);
		for (const [, el] of slots) cancelFlip(el);
		const moves: [HTMLElement, number, number][] = [];
		for (const [id, el] of slots) {
			const was = before.get(id);
			if (!was) continue;
			const now = el.getBoundingClientRect();
			const dx = was.left - now.left;
			const dy = was.top - now.top;
			if (Math.abs(dx) >= 1 || Math.abs(dy) >= 1) moves.push([el, dx, dy]);
		}
		for (const [el, dx, dy] of moves) {
			const animation = el.animate(
				[{ transform: `translate3d(${dx}px, ${dy}px, 0)` }, { transform: 'translate3d(0, 0, 0)' }],
				{ duration: MOTION_MS.slow, easing: EASE_SPRING }
			);
			animation.id = FLIP;
		}
	}

	function slap(id: string) {
		const el = slotEls.get(id);
		if (!el) return;
		const reduced = prefersReducedMotion.current;
		el.scrollIntoView({ block: 'nearest', behavior: reduced ? 'auto' : 'smooth' });
		if (reduced) return;
		el.animate(
			[
				{ transform: 'scale(1.06) rotate(-1.5deg)', opacity: 0 },
				{ transform: 'none', opacity: 1 }
			],
			{ duration: MOTION_MS.slow, easing: EASE_OVERSHOOT }
		);
	}

	$effect.pre(() => {
		void domIds;
		void packed;
		if (slotEls.size === 0) return;
		flipBefore = measure();
		flipBreakpoint = breakpoint;
		const active = document.activeElement;
		keepFocus = active instanceof HTMLElement && root?.contains(active) ? active : null;
	});

	$effect(() => {
		void domIds;
		const ids = packed.map((entry) => entry.item.id);
		const before = flipBefore;
		const sameScreen = flipBreakpoint === breakpoint;
		flipBefore = null;
		const focus = keepFocus;
		keepFocus = null;
		if (focus && focus.isConnected && document.activeElement !== focus) {
			focus.focus({ preventScroll: true });
		}
		// Layout reads first, then the animations that would make them stale.
		if (carry?.started) {
			cacheSlots(carry);
			if (carry.slip) placeLifted(carry);
		}
		if (before && sameScreen && !prefersReducedMotion.current) flipFrom(before);
		const added = knownIds ? ids.filter((id) => !knownIds?.has(id)) : [];
		knownIds = new Set(ids);
		for (const id of added) slap(id);
		if (resizedId) {
			const body = slotEls.get(resizedId)?.querySelector('.dn-widget-body');
			if (body && !prefersReducedMotion.current) {
				body.animate([{ opacity: 0.25 }, { opacity: 1 }], {
					duration: MOTION_MS.fast,
					easing: 'ease-out'
				});
			}
			resizedId = null;
		}
	});

	$effect(() => {
		if (!entering) return;
		const timer = setTimeout(() => (entering = false), 600);
		return () => clearTimeout(timer);
	});

	// ---- the keyboard ----

	function applyKey(action: KeyboardAction) {
		const result = reduceKeyboard({ items: shown, carried }, action);
		if (result.carried) {
			if (!carried) stableIds = shown.map((item) => item.id);
			draft = result.items;
		} else {
			if (result.committed) onchange?.(result.items.slice());
			draft = null;
			stableIds = null;
		}
		carried = result.carried;
		announce(result.announcement);
	}

	const KEY_STEP: Record<string, number> = {
		ArrowLeft: -1,
		ArrowUp: -1,
		ArrowRight: 1,
		ArrowDown: 1
	};

	function handleKey(event: KeyboardEvent, id: string) {
		const key = event.key;
		if (!carried) {
			if (key === ' ' || key === 'Enter') {
				event.preventDefault();
				if (carry || resize) return;
				applyKey({ type: 'grab', id });
			}
			return;
		}
		if (carried.id !== id) return;
		if (key === ' ' || key === 'Enter') {
			event.preventDefault();
			applyKey({ type: 'drop' });
		} else if (key === 'Escape') {
			event.preventDefault();
			event.stopPropagation();
			applyKey({ type: 'cancel' });
		} else if (key === 'Tab') {
			applyKey({ type: 'drop' });
		} else if (key in KEY_STEP) {
			event.preventDefault();
			const delta = KEY_STEP[key];
			if (!event.shiftKey) applyKey({ type: 'move', delta });
			else if (key === 'ArrowLeft' || key === 'ArrowRight')
				applyKey({ type: 'resizeWidth', delta });
			else applyKey({ type: 'resizeRows', delta });
		} else if (key === 'Home' || key === 'End') {
			event.preventDefault();
			applyKey({ type: 'moveEdge', edge: key === 'Home' ? 'start' : 'end' });
		}
	}

	function handleBlur(id: string) {
		if (carried?.id === id) applyKey({ type: 'drop' });
	}

	function cornerKey(event: KeyboardEvent, id: string) {
		const delta = KEY_STEP[event.key];
		if (delta === undefined) return;
		event.preventDefault();
		const axis = event.key === 'ArrowLeft' || event.key === 'ArrowRight' ? 'width' : 'rows';
		const step = stepSize(shown, id, axis, delta);
		announce(step.announcement);
		if (!step.changed) return;
		resizedId = id;
		onchange?.(step.items.slice());
	}

	// ---- carrying with the pointer ----

	interface PointerCarry {
		id: string;
		pointerId: number;
		slip: boolean;
		holding: boolean;
		holdTimer: number;
		started: boolean;
		startX: number;
		startY: number;
		x: number;
		y: number;
		t: number;
		vx: number;
		tilt: number;
		lift: number;
		grabX: number;
		grabY: number;
		boardLeft: number;
		boardTop: number;
		boardWidth: number;
		boardHeight: number;
		viewHeight: number;
		scrollAtCache: number;
		scroll: number;
		slipTop: number;
		boxes: SlotBox[];
		ids: string[];
		gate: RetargetGate;
		origin: readonly T[];
		ghost: HTMLElement | null;
		frame: number;
	}

	let carry: PointerCarry | null = null;

	function startCarry(event: PointerEvent, id: string, how: 'handle' | 'hold') {
		if (event.pointerType === 'mouse' && event.button !== 0) return;
		if (carry || resize) return;
		if (carried) applyKey({ type: 'drop' });
		const target = event.currentTarget as HTMLElement;
		if (how === 'handle' && !capture(target, event.pointerId)) return;
		carry = {
			id,
			pointerId: event.pointerId,
			slip: phone,
			holding: how === 'hold',
			holdTimer: 0,
			started: false,
			startX: event.clientX,
			startY: event.clientY,
			x: event.clientX,
			y: event.clientY,
			t: performance.now(),
			vx: 0,
			tilt: 0,
			lift: 0,
			grabX: 0,
			grabY: 0,
			boardLeft: 0,
			boardTop: 0,
			boardWidth: 0,
			boardHeight: 0,
			viewHeight: 0,
			scrollAtCache: 0,
			scroll: 0,
			slipTop: 0,
			boxes: [],
			ids: [],
			gate: openGate(),
			origin: shown,
			ghost: null,
			frame: 0
		};
		if (how === 'hold') {
			const current = carry;
			current.holdTimer = window.setTimeout(() => {
				if (carry !== current || current.started) return;
				current.holding = false;
				if (!capture(target, current.pointerId)) {
					cancelCarry();
					return;
				}
				beginCarry(current);
			}, SLIP_HOLD_MS);
		} else if (event.pointerType === 'touch') {
			beginCarry(carry);
		}
	}

	function beginCarry(c: PointerCarry) {
		const el = slotEls.get(c.id);
		if (!el) {
			carry = null;
			return;
		}
		c.started = true;
		const rect = el.getBoundingClientRect();
		c.grabX = c.x - rect.left;
		c.grabY = c.y - rect.top;
		c.origin = shown;
		c.t = performance.now();
		stableIds = shown.map((item) => item.id);
		draft = shown;
		cacheSlots(c);
		if (c.slip) {
			liftedId = c.id;
		} else {
			c.ghost = makeGhost(el, rect);
			landingId = c.id;
		}
		document.documentElement.classList.add('dn-board-dragging');
		announce(`${titleOf(c.id)} picked up. ${place(c.id)}.`);
		c.frame = requestAnimationFrame(carryFrame);
	}

	function cacheSlots(c: PointerCarry) {
		if (!boardEl) return;
		const board = boardEl.getBoundingClientRect();
		c.boardLeft = board.left;
		c.boardTop = board.top;
		c.boardWidth = board.width;
		c.boardHeight = board.height;
		c.viewHeight = window.innerHeight;
		c.scrollAtCache = window.scrollY;
		c.scroll = c.scrollAtCache;
		c.ids = packed.map((entry) => entry.item.id);
		c.boxes = packed.map((entry) => {
			const el = slotEls.get(entry.item.id);
			return {
				left: el?.offsetLeft ?? 0,
				top: el?.offsetTop ?? 0,
				width: el?.offsetWidth ?? 0,
				height: el?.offsetHeight ?? 0,
				fullRow: c.slip || entry.effectiveSpan >= tracks
			};
		});
		c.slipTop = slotEls.get(c.id)?.offsetTop ?? 0;
	}

	// A copy of a slot for the floating ghost, built element by element: a
	// cloned style attribute is an inline style the page's policy refuses, so
	// inline styles cross through the CSSOM, which it allows. Ids are left
	// behind so nothing in the page is named twice.
	function quietCopy(node: Node): Node {
		if (node instanceof Text) return document.createTextNode(node.data);
		if (!(node instanceof Element)) return document.createTextNode('');
		const copy = document.createElementNS(node.namespaceURI, node.localName);
		for (const attribute of node.attributes) {
			if (attribute.name === 'style' || attribute.name === 'id') continue;
			if (attribute.namespaceURI) {
				copy.setAttributeNS(attribute.namespaceURI, attribute.name, attribute.value);
			} else {
				copy.setAttribute(attribute.name, attribute.value);
			}
		}
		if (
			(node instanceof HTMLElement || node instanceof SVGElement) &&
			(copy instanceof HTMLElement || copy instanceof SVGElement)
		) {
			const from = node.style;
			for (let i = 0; i < from.length; i += 1) {
				const name = from.item(i);
				copy.style.setProperty(name, from.getPropertyValue(name), from.getPropertyPriority(name));
			}
		}
		for (const child of node.childNodes) copy.appendChild(quietCopy(child));
		return copy;
	}

	function makeGhost(slot: HTMLElement, rect: DOMRect): HTMLElement {
		const layer = document.createElement('div');
		layer.className = 'dn-board-ghost';
		layer.setAttribute('aria-hidden', 'true');
		const theme = slot.closest('[data-theme]')?.getAttribute('data-theme');
		if (theme) layer.dataset.theme = theme;
		const copy = quietCopy(slot) as HTMLElement;
		copy.inert = true;
		copy.style.removeProperty('order');
		copy.classList.remove('is-carried', 'is-landing');
		copy.classList.add('is-lifted');
		layer.style.width = `${rect.width}px`;
		layer.style.height = `${rect.height}px`;
		layer.style.transform = `translate3d(${rect.left}px, ${rect.top}px, 0)`;
		layer.append(copy);
		document.body.append(layer);
		return layer;
	}

	function moveCarry(event: PointerEvent) {
		const c = carry;
		if (!c || event.pointerId !== c.pointerId) return;
		if (!c.started) {
			const travel = Math.hypot(event.clientX - c.startX, event.clientY - c.startY);
			if (c.holding) {
				if (travel > 8) cancelCarry();
				return;
			}
			if (travel < DRAG_THRESHOLD_PX) return;
			c.x = event.clientX;
			c.y = event.clientY;
			beginCarry(c);
			return;
		}
		event.preventDefault();
		const now = performance.now();
		c.vx = blendVelocity(c.vx, event.clientX - c.x, now - c.t);
		c.t = now;
		c.x = event.clientX;
		c.y = event.clientY;
	}

	function boardTopNow(c: PointerCarry): number {
		return c.boardTop - (c.scroll - c.scrollAtCache);
	}

	function pose(c: PointerCarry): { tilt: string; scale: number } {
		const reduced = prefersReducedMotion.current;
		return { tilt: (c.tilt * c.lift).toFixed(2), scale: reduced ? 1 : 1 + 0.015 * c.lift };
	}

	function placeLifted(c: PointerCarry) {
		const el = slotEls.get(c.id);
		if (!el) return;
		const { tilt, scale } = pose(c);
		const dy = c.y - c.grabY - (boardTopNow(c) + c.slipTop);
		el.style.transform = `translate3d(0, ${dy.toFixed(1)}px, 0) rotate(${tilt}deg) scale(${scale})`;
	}

	function placeGhost(c: PointerCarry) {
		if (!c.ghost) return;
		const { tilt, scale } = pose(c);
		const x = c.x - c.grabX;
		const y = c.y - c.grabY - 4 * c.lift;
		c.ghost.style.transform = `translate3d(${x.toFixed(1)}px, ${y.toFixed(1)}px, 0) rotate(${tilt}deg) scale(${scale})`;
	}

	function carryFrame() {
		const c = carry;
		if (!c?.started) return;
		const reduced = prefersReducedMotion.current;
		c.vx *= 0.9;
		c.tilt = stepTilt(c.tilt, c.vx, reduced);
		c.lift = reduced ? 1 : Math.min(1, c.lift + 0.14);
		if (c.slip) placeLifted(c);
		else placeGhost(c);
		const step = autoScrollStep(c.y, 0, c.viewHeight);
		if (step) window.scrollBy(0, step);
		retarget(c);
		c.frame = requestAnimationFrame(carryFrame);
	}

	function retarget(c: PointerCarry) {
		// In the board's own coordinates, so a scroll under a still pointer
		// counts as travel and opens the gate.
		const width = c.boxes[0]?.width ?? 0;
		const x = c.slip ? Math.min(Math.max(c.x - c.boardLeft, 1), width - 1) : c.x - c.boardLeft;
		const y = c.y - boardTopNow(c);
		const now = performance.now();
		if (!mayRetarget(c.gate, x, y, now)) return;
		const from = c.ids.indexOf(c.id);
		const to = findInsertIndex(c.boxes, x, y, from);
		if (to === null) return;
		c.gate = closeGate(x, y, now);
		draft = moveInList(shown, from, to);
	}

	function offBoard(c: PointerCarry): boolean {
		const top = boardTopNow(c);
		return (
			c.x < c.boardLeft - 48 ||
			c.x > c.boardLeft + c.boardWidth + 48 ||
			c.y < top - 80 ||
			c.y > top + c.boardHeight + 80
		);
	}

	function cancelCarry() {
		const c = carry;
		if (!c) return;
		carry = null;
		clearTimeout(c.holdTimer);
	}

	async function endCarry(event: PointerEvent | null, commit: boolean) {
		const c = carry;
		if (!c || (event && event.pointerId !== c.pointerId)) return;
		carry = null;
		clearTimeout(c.holdTimer);
		cancelAnimationFrame(c.frame);
		if (!c.started) return;
		document.documentElement.classList.remove('dn-board-dragging');
		const keep = commit && (c.slip || !offBoard(c));
		const next = shown;
		const moved = next.some((item, i) => item.id !== c.origin[i]?.id);
		const title = titleOf(c.id);
		const at = next.findIndex((item) => item.id === c.id) + 1;
		const back = c.origin.findIndex((item) => item.id === c.id) + 1;

		const lifted = c.slip ? slotEls.get(c.id) : null;
		const liftedAt = lifted ? lifted.getBoundingClientRect() : null;
		if (lifted) lifted.style.transform = '';
		const fromX = liftedAt ? liftedAt.left : c.x - c.grabX;
		const fromY = liftedAt ? liftedAt.top : c.y - c.grabY - 4 * c.lift;
		const tilt = c.tilt * c.lift;

		if (keep && moved) onchange?.(next.slice());
		draft = null;
		stableIds = null;
		landingId = null;
		liftedId = null;
		announce(
			keep
				? `${title} dropped at ${at} of ${next.length}.`
				: `Move cancelled. ${title} is back at ${back} of ${c.origin.length}.`
		);

		await tick();
		const el = slotEls.get(c.id);
		if (el && !prefersReducedMotion.current) {
			cancelFlip(el);
			const now = el.getBoundingClientRect();
			const settle = el.animate(
				[
					{
						transform: `translate3d(${fromX - now.left}px, ${fromY - now.top}px, 0) rotate(${tilt}deg) scale(${keep ? 1.02 : 1.015})`
					},
					{ transform: 'none' }
				],
				keep
					? { duration: MOTION_MS.standard, easing: EASE_OVERSHOOT }
					: { duration: MOTION_MS.slow, easing: EASE_SPRING }
			);
			settle.id = FLIP;
		}
		c.ghost?.remove();
	}

	function onScroll() {
		if (carry?.started) carry.scroll = window.scrollY;
	}

	function onWindowKey(event: KeyboardEvent) {
		if (event.key !== 'Escape') return;
		if (carry?.started) {
			event.preventDefault();
			void endCarry(null, false);
		} else if (resize) {
			event.preventDefault();
			endResize(null, false);
		}
	}

	function slipDown(event: PointerEvent, id: string) {
		if (event.pointerType !== 'touch') return;
		if ((event.target as Element).closest('button, a, input, label')) return;
		startCarry(event, id, 'hold');
	}

	$effect(() => {
		const list = phone ? boardEl : null;
		if (!list) return;
		const holdStill = (event: TouchEvent) => {
			if (carry?.started) event.preventDefault();
		};
		list.addEventListener('touchmove', holdStill, { passive: false });
		return () => list.removeEventListener('touchmove', holdStill);
	});

	// ---- the resize corner ----

	interface ResizeDrag {
		item: T;
		pointerId: number;
		startX: number;
		startY: number;
		dx: number;
		dy: number;
		moved: boolean;
		startSpan: number;
		options: ResizeOption[];
		startWidth: number;
		startHeight: number;
		rowStep: number;
		left: number;
		top: number;
		originLeft: number;
		originTop: number;
		boardWidth: number;
		frame: number;
	}

	let resize: ResizeDrag | null = null;

	function startResize(event: PointerEvent, entry: PackedItem<T>) {
		if (event.pointerType === 'mouse' && event.button !== 0) return;
		if (carry || resize) return;
		const item = entry.item;
		const el = slotEls.get(item.id);
		if (!el || !boardEl) return;
		if (!capture(event.currentTarget as HTMLElement, event.pointerId)) return;
		if (carried) applyKey({ type: 'drop' });
		const gap = parseFloat(getComputedStyle(boardEl).columnGap) || 0;
		resize = {
			item,
			pointerId: event.pointerId,
			startX: event.clientX,
			startY: event.clientY,
			dx: 0,
			dy: 0,
			moved: false,
			startSpan: entry.effectiveSpan,
			options: resizeOptions(item, breakpoint, boardEl.clientWidth, gap),
			startWidth: el.offsetWidth,
			startHeight: el.offsetHeight,
			rowStep: el.offsetHeight / Math.max(1, item.rows),
			left: el.offsetLeft,
			top: el.offsetTop,
			originLeft: boardEl.offsetLeft,
			originTop: boardEl.offsetTop,
			boardWidth: boardEl.clientWidth,
			frame: 0
		};
		resizingId = item.id;
		document.documentElement.classList.add('dn-board-resizing');
		paintResize();
	}

	// A snap that lands on the span the widget already shows keeps its stored
	// width: pulling the corner of a half that fills its row does not make it
	// a full one.
	function snapFor(r: ResizeDrag): ResizeSnap {
		const snap = computeResizeSnap({
			width: r.item.width,
			options: r.options,
			startWidthPx: r.startWidth,
			startHeightPx: r.startHeight,
			dx: r.dx,
			dy: r.dy,
			rows: r.item.rows,
			minRows: r.item.minRows,
			maxRows: r.item.maxRows,
			rowStepPx: r.rowStep,
			reduced: prefersReducedMotion.current
		});
		const span = r.options.find((option) => option.width === snap.width)?.span;
		return span === r.startSpan ? { ...snap, width: r.item.width } : snap;
	}

	function paintResize() {
		const r = resize;
		if (!r) return;
		r.frame = 0;
		const snap = snapFor(r);
		const snapped = snap.ghostWidthPx - Math.max(0, snap.overflowPx);
		const left = Math.max(0, Math.min(r.left, r.boardWidth - snapped));
		resizeGhost = {
			left: r.originLeft + left - 10,
			top: r.originTop + r.top - 10,
			width: snap.ghostWidthPx + 20,
			height: snap.ghostHeightPx + 20,
			readout: resizeReadout(r.item, snap),
			limit: snap.hitMax || snap.hitMin,
			give: snap.overflowPx !== 0 || snap.hitMax || snap.hitMin
		};
	}

	function moveResize(event: PointerEvent) {
		const r = resize;
		if (!r || event.pointerId !== r.pointerId) return;
		event.preventDefault();
		r.dx = event.clientX - r.startX;
		r.dy = event.clientY - r.startY;
		if (!r.moved && Math.hypot(r.dx, r.dy) < DRAG_THRESHOLD_PX) return;
		r.moved = true;
		if (!r.frame) r.frame = requestAnimationFrame(paintResize);
	}

	function endResize(event: PointerEvent | null, commit: boolean) {
		const r = resize;
		if (!r || (event && event.pointerId !== r.pointerId)) return;
		resize = null;
		cancelAnimationFrame(r.frame);
		if (event) {
			r.dx = event.clientX - r.startX;
			r.dy = event.clientY - r.startY;
		}
		resizeGhost = null;
		resizingId = null;
		document.documentElement.classList.remove('dn-board-resizing');
		// A press with no pull is a click: it changes nothing.
		if (!commit || !r.moved) return;
		const snap = snapFor(r);
		if (snap.width === r.item.width && snap.rows === r.item.rows) return;
		const next = shown.map((item) =>
			item.id === r.item.id ? { ...item, width: snap.width, rows: snap.rows } : item
		);
		resizedId = r.item.id;
		onchange?.(next);
		const resized = next.find((item) => item.id === r.item.id);
		if (resized) announce(`${resized.title}: ${sizeWords(resized)}.`);
	}

	// ---- hide, edit and the phone slip buttons ----

	let hiding: Animation | null = null;

	function hide(item: T) {
		if (hiding || !onhide) return;
		const index = shown.findIndex((each) => each.id === item.id);
		if (index < 0) return;
		const next = shown[index + 1] ?? shown[index - 1] ?? null;
		const el = slotEls.get(item.id);
		const finish = async () => {
			onhide?.(item, index);
			announce(`${item.title} hidden. Undo is in the message.`);
			await tick();
			if (destroyed) return;
			if (next) focusHandle(next.id);
			if (el?.isConnected) for (const animation of el.getAnimations()) animation.cancel();
		};
		if (!el || phone || prefersReducedMotion.current) {
			void finish();
			return;
		}
		const peel = el.animate(
			[
				{ transform: 'none', opacity: 1 },
				{ transform: 'translate3d(0, -4px, 0) scale(0.96) rotate(1.5deg)', opacity: 0 }
			],
			{ duration: MOTION_MS.standard, easing: EASE_IN, fill: 'forwards' }
		);
		hiding = peel;
		// A peel cancelled by leaving, or by a change of screen, hides nothing.
		peel.finished.then(
			() => {
				if (hiding !== peel || destroyed) return;
				hiding = null;
				void finish();
			},
			() => {
				if (hiding === peel) hiding = null;
			}
		);
	}

	async function slipAction(action: SlipAction) {
		const result = reduceSlips(shown, action);
		announce(result.announcement);
		if (!result.changed) return;
		if (result.hidden) {
			onhide?.(result.hidden.item, result.hidden.index);
			if (openOptions === result.hidden.item.id) openOptions = null;
			await tick();
			if (result.focusId) focusHandle(result.focusId);
			return;
		}
		onchange?.(result.items.slice());
		await tick();
		const active = document.activeElement;
		if (
			!(active instanceof HTMLElement) ||
			!root?.contains(active) ||
			active.matches(':disabled')
		) {
			focusHandle(action.id);
		}
	}

	function rowChoices(item: T): { value: string; label: string }[] {
		const choices = [];
		for (let rows = item.minRows; rows <= item.maxRows; rows += 1) {
			choices.push({ value: String(rows), label: String(rows) });
		}
		return choices;
	}

	// A gesture never outlives the editor or a change of screen size.
	$effect(() => {
		void breakpoint;
		return () => {
			const c = carry;
			if (c) {
				carry = null;
				clearTimeout(c.holdTimer);
				cancelAnimationFrame(c.frame);
				c.ghost?.remove();
				if (c.slip) slotEls.get(c.id)?.style.removeProperty('transform');
			}
			const r = resize;
			if (r) {
				resize = null;
				cancelAnimationFrame(r.frame);
			}
			const peel = hiding;
			hiding = null;
			peel?.cancel();
			cancelAnimationFrame(announceFrame);
			document.documentElement.classList.remove('dn-board-dragging', 'dn-board-resizing');
			draft = null;
			stableIds = null;
			carried = null;
			landingId = null;
			liftedId = null;
			resizingId = null;
			resizeGhost = null;
		};
	});

	$effect(() => () => {
		destroyed = true;
	});
</script>

<svelte:window onkeydown={onWindowKey} onscroll={onScroll} />

<div class="dn-board-editor" bind:this={root}>
	{#if phone}
		<ol class="dn-board-slips" bind:this={boardEl} aria-label={label}>
			{#each domIds as id (id)}
				{@const entry = byId.get(id)}
				{#if entry}
					{@const item = entry.item}
					{@const optionsId = `${helpId}-options-${id}`}
					<li
						class="dn-board-phone-slip"
						class:is-lifted={liftedId === id || carried?.id === id}
						data-unavailable={item.available ? undefined : ''}
						style:order={entry.index}
						{@attach track(id)}
						onpointerdown={(event) => slipDown(event, id)}
						onpointermove={moveCarry}
						onpointerup={(event) => endCarry(event, true)}
						onpointercancel={(event) => endCarry(event, false)}
						onlostpointercapture={(event) => endCarry(event, false)}
					>
						<button
							type="button"
							class="dn-board-grip"
							data-board-handle
							aria-roledescription="movable widget"
							aria-label={handleLabel(entry)}
							aria-describedby={helpId}
							onpointerdown={(event) => {
								event.stopPropagation();
								startCarry(event, id, 'handle');
							}}
							onkeydown={(event) => handleKey(event, id)}
							onfocusout={() => handleBlur(id)}
						>
							<GripVertical class="size-5" aria-hidden="true" />
						</button>
						<span class="dn-board-slip-text">
							<span class="dn-board-slip-name">{item.title}</span>
							<span class="dn-board-slip-size">{slipSize(item, entry.paired)}</span>
							{#if !item.available && item.unavailableReason}
								<span class="dn-board-slip-reason">
									{item.unavailableReason}{#if item.unavailableFix}&nbsp;-&nbsp;<a
											class="text-primary underline"
											href={item.unavailableFix.href}
										>
											{item.unavailableFix.label}
										</a>{/if}
								</span>
							{/if}
						</span>
						<IconButton
							label="Move {item.title} up"
							icon={ChevronUp}
							disabled={entry.index === 0}
							onclick={() => slipAction({ type: 'moveUp', id })}
						/>
						<IconButton
							label="Move {item.title} down"
							icon={ChevronDown}
							disabled={entry.index === packed.length - 1}
							onclick={() => slipAction({ type: 'moveDown', id })}
						/>
						<IconButton
							label="Options for {item.title}"
							icon={Ellipsis}
							aria-expanded={openOptions === id}
							aria-controls={openOptions === id ? optionsId : undefined}
							onclick={() => (openOptions = openOptions === id ? null : id)}
						/>
						{#if openOptions === id}
							<div class="dn-board-slip-options" id={optionsId}>
								{#if item.maxRows > item.minRows}
									<div class="dn-board-slip-option">
										<span>Rows</span>
										<SegmentedChoice
											label="Rows"
											options={rowChoices(item)}
											value={String(item.rows)}
											onchange={(rows) => slipAction({ type: 'setRows', id, rows: Number(rows) })}
										/>
									</div>
								{/if}
								{#if item.allowedWidths.length > 1}
									<div class="dn-board-slip-option">
										<span>Width on wider screens</span>
										<SegmentedChoice
											label="Width on wider screens"
											options={widthChoices(item)}
											value={item.width}
											onchange={(width: BoardWidth) => slipAction({ type: 'setWidth', id, width })}
										/>
									</div>
								{/if}
								<div class="flex flex-wrap justify-end gap-2">
									{#if item.editableCustom && onedit}
										<Button variant="ghost" size="sm" icon={Pencil} onclick={() => onedit?.(item)}>
											Edit widget
										</Button>
									{/if}
									{#if onhide}
										<Button
											variant="ghost"
											size="sm"
											icon={EyeOff}
											onclick={() => slipAction({ type: 'hide', id })}
										>
											Hide
										</Button>
									{/if}
								</div>
							</div>
						{/if}
					</li>
				{/if}
			{/each}
		</ol>
	{:else}
		<div class="dn-board-mat" data-entering={entering || undefined}>
			<div class="dn-board-guides dn-decor" aria-hidden="true">
				{#each { length: tracks } as _, column (column)}
					<i></i>
				{/each}
			</div>
			<div class="dn-board" data-arranging bind:this={boardEl} role="list" aria-label={label}>
				{#each domIds as id (id)}
					{@const entry = byId.get(id)}
					{#if entry}
						{@const item = entry.item}
						{@const editable = Boolean(item.editableCustom && onedit)}
						<div
							class="dn-widget-slot dn-board-slip"
							class:is-landing={landingId === id}
							class:is-carried={carried?.id === id}
							role="listitem"
							data-span={entry.effectiveSpan}
							data-look={entry.look}
							data-unavailable={item.available ? undefined : ''}
							data-discs={(editable ? 1 : 0) + (onhide ? 1 : 0)}
							style:order={entry.index}
							style:--dn-i={entry.index}
							{@attach track(id)}
						>
							<span class="dn-board-slot-name" aria-hidden="true">{item.title}</span>
							<button
								type="button"
								class="dn-board-tape"
								data-board-handle
								aria-roledescription="movable widget"
								aria-label={handleLabel(entry)}
								aria-describedby={helpId}
								onpointerdown={(event) => startCarry(event, id, 'handle')}
								onpointermove={moveCarry}
								onpointerup={(event) => endCarry(event, true)}
								onpointercancel={(event) => endCarry(event, false)}
								onlostpointercapture={(event) => endCarry(event, false)}
								onkeydown={(event) => handleKey(event, id)}
								onfocusout={() => handleBlur(id)}
							>
								<Tape look={tapeLook} class="min-w-0 max-w-full">
									<span class="dn-board-tape-text">
										<span class="dn-board-tape-name">{item.title}</span>
										<span class="dn-board-tape-size">{tapeSize(item, entry.fillsRow)}</span>
									</span>
								</Tape>
							</button>
							{#if editable}
								<button
									type="button"
									class="dn-board-disc"
									data-kind="edit"
									aria-label="Edit {item.title}"
									onclick={() => onedit?.(item)}
								>
									<span><Pencil class="size-4" aria-hidden="true" /></span>
								</button>
							{/if}
							{#if onhide}
								<button
									type="button"
									class="dn-board-disc"
									data-kind="hide"
									aria-label="Hide {item.title}"
									onclick={() => hide(item)}
								>
									<span><X class="size-4" aria-hidden="true" /></span>
								</button>
							{/if}
							{#if canResize(item, breakpoint)}
								<button
									type="button"
									class="dn-board-corner"
									data-active={resizingId === id || undefined}
									aria-label="Resize {item.title}. Now {sizeWords(
										item,
										entry.fillsRow
									)}. Arrow keys change the size."
									onpointerdown={(event) => startResize(event, entry)}
									onpointermove={moveResize}
									onpointerup={(event) => endResize(event, true)}
									onpointercancel={(event) => endResize(event, false)}
									onlostpointercapture={(event) => endResize(event, false)}
									onkeydown={(event) => cornerKey(event, id)}
								>
									<span class="dn-board-ear" aria-hidden="true"></span>
								</button>
							{/if}
							{#if item.available}
								<div class="dn-widget-body" inert>
									{@render widget({
										item,
										look: entry.look,
										perRow: perRowFor(across, entry.effectiveSpan, tracks),
										fillsRow: entry.fillsRow,
										arranging: true
									})}
								</div>
							{:else}
								<p class="dn-board-unavailable">
									<span class="dn-board-unavailable__name">{item.title}</span>
									{#if item.unavailableReason}
										<span class="text-muted">
											{item.unavailableReason}{#if item.unavailableFix}&nbsp;-&nbsp;<a
													class="text-primary underline"
													href={item.unavailableFix.href}
												>
													{item.unavailableFix.label}
												</a>{/if}
										</span>
									{/if}
								</p>
							{/if}
						</div>
					{/if}
				{/each}
			</div>
			{#if resizeGhost}
				<div
					class="dn-board-resize-ghost"
					aria-hidden="true"
					data-give={resizeGhost.give || undefined}
					style:left="{resizeGhost.left}px"
					style:top="{resizeGhost.top}px"
					style:width="{resizeGhost.width}px"
					style:height="{resizeGhost.height}px"
				>
					<span class="dn-board-readout">
						<Tape look={resizeGhost.limit ? 'inverse' : 'acid'}>{resizeGhost.readout}</Tape>
					</span>
				</div>
			{/if}
		</div>
	{/if}
	<p class="sr-only" id={helpId}>
		Space picks up. Arrow keys move. Shift and arrow keys resize. Space drops. Escape cancels.
	</p>
	<p class="sr-only" role="status">{announcement}</p>
</div>
