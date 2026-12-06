<!--
	Arranging a Board, loaded only when a board is first arranged. The board
	becomes a cutting mat over the desktop's four tracks (a tablet arranges
	the same grid) and each widget a slip with a tape carrying its name and
	size: the tape is the handle (drag it, or Space to pick it up), the X disc
	hides, the pencil edits a custom widget and the folded corner resizes. A
	widget goes where it is dropped: into free tracks on a row, nothing else
	moving, or onto a new row between two others; a widget it lands on moves
	down out of its way. Every row keeps its place while arranging, an empty
	one included, with an open row below the last. Under 768px each widget
	folds into a 56px slip with Move up, Move down and Options. The widget's
	own content is inert while arranging. A pointer carries a small slip and
	shows where it would land, and the board changes once, on the drop; a
	resize once, on release. One quiet status line says what happened. The
	board is measured once per gesture, never while the pointer moves;
	everything is still under reduced motion.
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
		applyDrop,
		autoScrollStep,
		blendVelocity,
		canResize,
		computeResizeSnap,
		findDropTarget,
		moveToIndex,
		placeWords,
		reduceKeyboard,
		reduceSlips,
		resizeOptions,
		resizeReadout,
		resizeTo,
		sameLayout,
		sizeWords,
		slipSize,
		stepSize,
		stepTilt,
		tapeSize,
		widthChoices,
		type Carried,
		type DropGeometry,
		type DropTarget,
		type KeyboardAction,
		type ResizeOption,
		type ResizeSnap,
		type RowBand,
		type SlipAction
	} from './boardEngine';
	import {
		DESKTOP_TRACKS,
		desktopSpan,
		packBoard,
		perRowFor,
		placeGrid,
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
	// Where the pointer holds the carried slip: on its tape.
	const GRAB_X = 20;
	const GRAB_Y = 22;
	// The bar above the first row sits clear of its tapes, in the mat's top margin.
	const ROW_ZERO_BAR_PX = 22;

	// The board as a keyboard move shows it, before it reaches onchange.
	let draft = $state.raw<readonly T[] | null>(null);
	// The DOM order held still while a keyboard move runs, so focus stays.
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
	// Where a carried widget would land, in the mat's own coordinates.
	let dropMark = $state<{
		kind: DropTarget['kind'];
		top: number;
		height: number;
		left: number;
		width: number;
		barLeft: number;
		barWidth: number;
	} | null>(null);
	// The line between phone slips where a carried one would go.
	let slipMark = $state<number | null>(null);
	let openOptions = $state<string | null>(null);
	let announcement = $state('');
	let entering = $state(!prefersReducedMotion.current);

	let root = $state<HTMLElement | null>(null);
	let boardEl = $state<HTMLElement | null>(null);

	const shown = $derived(placeGrid(draft ?? items));
	const phone = $derived(breakpoint === 'phone');
	const tracks = $derived(phone ? 2 : DESKTOP_TRACKS);
	const packed = $derived(packBoard(shown, phone ? 'phone' : 'desktop', true));
	const byId = $derived(new Map(packed.map((entry) => [entry.item.id, entry])));
	const lastRow = $derived(shown.reduce((deepest, item) => Math.max(deepest, item.row ?? 0), -1));
	const emptyRows = $derived.by(() => {
		const rows: number[] = [];
		for (let row = 0; row < lastRow; row += 1) {
			if (!shown.some((item) => item.row === row)) rows.push(row);
		}
		return rows;
	});
	const domIds = $derived.by(() => {
		const ids = packed.map((entry) => entry.item.id);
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

	function titleOf(id: string): string {
		return shown.find((item) => item.id === id)?.title ?? '';
	}

	function listPlace(list: readonly T[], id: string): string {
		return `${list.findIndex((item) => item.id === id) + 1} of ${list.length}`;
	}

	function placeIn(list: readonly T[], id: string): string {
		const item = list.find((each) => each.id === id);
		if (!item) return '';
		return phone ? listPlace(list, id) : placeWords(item);
	}

	function handleLabel(entry: PackedItem<T>): string {
		const where = phone ? `${entry.index + 1} of ${packed.length}` : placeWords(entry.item);
		return `${entry.item.title}, ${sizeWords(entry.item)}, ${where}`;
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

	// ---- after a change: widgets glide from where they were (FLIP, translate only) ----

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
			if (!carried) stableIds = domIds.slice();
			draft = result.items;
		} else {
			if (result.committed) onchange?.(result.items.slice());
			draft = null;
			stableIds = null;
		}
		carried = result.carried;
		announce(result.announcement);
	}

	const KEY_MOVE: Record<string, [number, number]> = {
		ArrowLeft: [-1, 0],
		ArrowRight: [1, 0],
		ArrowUp: [0, -1],
		ArrowDown: [0, 1]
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
		} else if (key in KEY_MOVE) {
			event.preventDefault();
			const [dx, dy] = KEY_MOVE[key];
			if (!event.shiftKey) applyKey({ type: 'move', dx, dy });
			else if (dx) applyKey({ type: 'resizeWidth', delta: dx });
			else applyKey({ type: 'resizeRows', delta: dy });
		} else if (key === 'Home' || key === 'End') {
			event.preventDefault();
			applyKey({ type: 'moveEdge', edge: key === 'Home' ? 'start' : 'end' });
		}
	}

	function handleBlur(id: string) {
		if (carried?.id === id) applyKey({ type: 'drop' });
	}

	function cornerKey(event: KeyboardEvent, id: string) {
		const move = KEY_MOVE[event.key];
		if (!move) return;
		event.preventDefault();
		const [dx, dy] = move;
		const step = stepSize(shown, id, dx ? 'width' : 'rows', dx || dy);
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
		grabY: number;
		boardLeft: number;
		boardTop: number;
		boardWidth: number;
		boardHeight: number;
		viewHeight: number;
		scrollAtCache: number;
		// the board's place in the mat, and its rows and tracks
		originLeft: number;
		originTop: number;
		rowGap: number;
		geometry: DropGeometry;
		target: DropTarget | null;
		// a phone slip's place, and the other slips' boxes
		slipTop: number;
		slips: { top: number; bottom: number }[];
		to: number;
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
			grabY: 0,
			boardLeft: 0,
			boardTop: 0,
			boardWidth: 0,
			boardHeight: 0,
			viewHeight: 0,
			scrollAtCache: 0,
			originLeft: 0,
			originTop: 0,
			rowGap: 0,
			geometry: { rows: [], trackPx: 0, gapPx: 0 },
			target: null,
			slipTop: 0,
			slips: [],
			to: -1,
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
		if (!el || !boardEl) {
			carry = null;
			return;
		}
		c.started = true;
		c.origin = shown;
		c.to = shown.findIndex((item) => item.id === c.id);
		c.t = performance.now();
		measureBoard(c, boardEl);
		if (c.slip) {
			c.grabY = c.y - el.getBoundingClientRect().top;
			liftedId = c.id;
		} else {
			c.ghost = makeCarrySlip(
				el,
				shown.find((item) => item.id === c.id)
			);
			landingId = c.id;
		}
		document.documentElement.classList.add('dn-board-dragging');
		announce(`${titleOf(c.id)} picked up. ${placeIn(shown, c.id)}.`);
		c.frame = requestAnimationFrame(carryFrame);
	}

	// Rows and tracks measured once, in the board's own coordinates, so a
	// scroll while carrying never needs a new measure.
	function measureBoard(c: PointerCarry, board: HTMLElement) {
		const rect = board.getBoundingClientRect();
		c.boardLeft = rect.left;
		c.boardTop = rect.top;
		c.boardWidth = rect.width;
		c.boardHeight = rect.height;
		c.viewHeight = window.innerHeight;
		c.scrollAtCache = window.scrollY;
		if (c.slip) {
			c.slipTop = slotEls.get(c.id)?.offsetTop ?? 0;
			c.slips = packed
				.filter((entry) => entry.item.id !== c.id)
				.map((entry) => {
					const el = slotEls.get(entry.item.id);
					const top = el?.offsetTop ?? 0;
					return { top, bottom: top + (el?.offsetHeight ?? 0) };
				});
			return;
		}
		const style = getComputedStyle(board);
		const gap = parseFloat(style.columnGap) || 0;
		const bands = new Map<number, RowBand>(); // eslint-disable-line svelte/prefer-svelte-reactivity
		for (const el of board.querySelectorAll<HTMLElement>('[data-row]')) {
			const row = Number(el.dataset.row);
			const top = el.offsetTop;
			const bottom = top + el.offsetHeight;
			const band = bands.get(row);
			bands.set(
				row,
				band
					? { row, top: Math.min(band.top, top), bottom: Math.max(band.bottom, bottom) }
					: { row, top, bottom }
			);
		}
		c.originLeft = board.offsetLeft;
		c.originTop = board.offsetTop;
		c.rowGap = parseFloat(style.rowGap) || 0;
		c.geometry = {
			rows: [...bands.values()].sort((a, b) => a.row - b.row),
			trackPx: (board.clientWidth - gap * (DESKTOP_TRACKS - 1)) / DESKTOP_TRACKS,
			gapPx: gap
		};
	}

	// A copy of a node for the carried slip, built element by element: a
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

	// The small slip a pointer carries, outside the board: the widget's tape
	// and its width on four cells, so every row stays in sight under it.
	function makeCarrySlip(slot: HTMLElement, item: T | undefined): HTMLElement {
		const layer = document.createElement('div');
		layer.className = 'dn-board-ghost';
		layer.setAttribute('aria-hidden', 'true');
		const theme = slot.closest('[data-theme]')?.getAttribute('data-theme');
		if (theme) layer.dataset.theme = theme;
		const slip = document.createElement('div');
		slip.className = 'dn-board-carry';
		const tape = slot.querySelector('.dn-board-tape')?.firstElementChild;
		if (tape) slip.append(quietCopy(tape));
		const cells = document.createElement('span');
		cells.className = 'dn-board-carry-cells';
		const span = item ? desktopSpan(item.width) : DESKTOP_TRACKS;
		for (let cell = 0; cell < DESKTOP_TRACKS; cell += 1) {
			const mark = document.createElement('i');
			if (cell < span) mark.dataset.on = '';
			cells.append(mark);
		}
		slip.append(cells);
		layer.append(slip);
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
		// read now, so a frame that scrolled is never a frame behind
		return c.boardTop - (window.scrollY - c.scrollAtCache);
	}

	function pose(c: PointerCarry): { tilt: string; scale: number } {
		const reduced = prefersReducedMotion.current;
		return { tilt: (c.tilt * c.lift).toFixed(2), scale: reduced ? 1 : 1 + 0.03 * c.lift };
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
		const x = c.x - GRAB_X;
		const y = c.y - GRAB_Y - 4 * c.lift;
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

	function sameTarget(a: DropTarget | null, b: DropTarget | null): boolean {
		if (!a || !b) return a === b;
		if (a.kind === 'cell' && b.kind === 'cell') return a.row === b.row && a.col === b.col;
		if (a.kind === 'insert-row' && b.kind === 'insert-row') {
			return a.beforeRow === b.beforeRow && a.col === b.col;
		}
		return false;
	}

	function markFor(c: PointerCarry, target: DropTarget | null): typeof dropMark {
		const item = shown.find((each) => each.id === c.id);
		const { rows, trackPx, gapPx } = c.geometry;
		if (!target || !item || rows.length === 0) return null;
		const span = desktopSpan(item.width);
		const left = c.originLeft + target.col * (trackPx + gapPx);
		const width = span * trackPx + (span - 1) * gapPx;
		const mark = { left, width, barLeft: c.originLeft, barWidth: c.boardWidth };
		if (target.kind === 'cell') {
			const band = rows.find((each) => each.row === target.row);
			if (!band) return null;
			return {
				kind: 'cell',
				top: c.originTop + band.top,
				height: band.bottom - band.top,
				...mark
			};
		}
		const at = rows.findIndex((each) => each.row === target.beforeRow);
		const y =
			at === 0
				? rows[0].top - ROW_ZERO_BAR_PX
				: at < 0
					? rows[rows.length - 1].bottom + c.rowGap / 2
					: (rows[at - 1].bottom + rows[at].top) / 2;
		return { kind: 'insert-row', top: c.originTop + y, height: 0, ...mark };
	}

	function retarget(c: PointerCarry) {
		const x = c.x - c.boardLeft;
		const y = c.y - boardTopNow(c);
		if (c.slip) {
			const from = c.origin.findIndex((item) => item.id === c.id);
			const to = c.slips.filter((box) => (box.top + box.bottom) / 2 < y).length;
			if (to === c.to) return;
			c.to = to;
			const listTop = boardEl?.offsetTop ?? 0;
			slipMark =
				to === from
					? null
					: listTop + (to === 0 ? (c.slips[0]?.top ?? 0) - 4 : c.slips[to - 1].bottom + 4);
			return;
		}
		const target = offBoard(c) ? null : findDropTarget(c.geometry, c.origin, c.id, x, y);
		if (sameTarget(target, c.target)) return;
		c.target = target;
		dropMark = markFor(c, target);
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
		const title = titleOf(c.id);
		let next: T[] = c.origin.slice();
		if (keep && c.slip) next = moveToIndex(c.origin, c.id, c.to);
		else if (keep && c.target) next = applyDrop(c.origin, c.id, c.target);

		const lifted = c.slip ? slotEls.get(c.id) : null;
		const liftedAt = lifted ? lifted.getBoundingClientRect() : null;
		if (lifted) lifted.style.transform = '';
		const tilt = c.tilt * c.lift;

		if (keep && !sameLayout(next, c.origin)) onchange?.(next.slice());
		landingId = null;
		liftedId = null;
		dropMark = null;
		slipMark = null;
		c.ghost?.remove();
		announce(
			keep
				? `${title} dropped at ${placeIn(next, c.id)}.`
				: `Move cancelled. ${title} is back at ${placeIn(c.origin, c.id)}.`
		);

		await tick();
		const el = slotEls.get(c.id);
		if (!liftedAt || !el || prefersReducedMotion.current) return;
		cancelFlip(el);
		const now = el.getBoundingClientRect();
		const settle = el.animate(
			[
				{
					transform: `translate3d(${liftedAt.left - now.left}px, ${liftedAt.top - now.top}px, 0) rotate(${tilt}deg)`
				},
				{ transform: 'none' }
			],
			keep
				? { duration: MOTION_MS.standard, easing: EASE_OVERSHOOT }
				: { duration: MOTION_MS.slow, easing: EASE_SPRING }
		);
		settle.id = FLIP;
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
			options: resizeOptions(item, 'desktop', boardEl.clientWidth, gap),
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

	function snapFor(r: ResizeDrag): ResizeSnap {
		return computeResizeSnap({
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
	}

	function paintResize() {
		const r = resize;
		if (!r) return;
		r.frame = 0;
		const snap = snapFor(r);
		const snapped = snap.ghostWidthPx - Math.max(0, snap.overflowPx);
		// a widget too wide for its column steps left, as the drop will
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
		const next = resizeTo(shown, r.item.id, snap.width, snap.rows);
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
			dropMark = null;
			slipMark = null;
		};
	});

	$effect(() => () => {
		destroyed = true;
	});
</script>

<svelte:window onkeydown={onWindowKey} />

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
							{#if item.tapeNote}
								<span class="dn-board-slip-reason">{item.tapeNote}</span>
							{/if}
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
		{#if slipMark !== null}
			<div class="dn-board-slip-drop" aria-hidden="true" style:top="{slipMark}px"></div>
		{/if}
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
							data-row={item.row ?? 0}
							data-look={entry.look}
							data-unavailable={item.available ? undefined : ''}
							data-discs={(editable ? 1 : 0) + (onhide ? 1 : 0)}
							style:grid-column="{entry.col + 1} / span {entry.span}"
							style:grid-row={entry.displayRow + 1}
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
										<span class="dn-board-tape-size">{tapeSize(item)}</span>
									</span>
								</Tape>
							</button>
							{#if item.tapeNote}
								<span class="dn-board-note">
									<Tape look="warn" size="sm">{item.tapeNote}</Tape>
								</span>
							{/if}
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
							{#if canResize(item, 'desktop')}
								<button
									type="button"
									class="dn-board-corner"
									data-active={resizingId === id || undefined}
									aria-label="Resize {item.title}. Now {sizeWords(
										item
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
										perRow: perRowFor(across, entry.span, tracks),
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
				{#each emptyRows as row (row)}
					<div
						class="dn-board-empty-row"
						data-row={row}
						aria-hidden="true"
						style:grid-row={row + 1}
					></div>
				{/each}
				<div class="dn-board-open-row" aria-hidden="true" style:grid-row={lastRow + 2}>New row</div>
			</div>
			{#if dropMark?.kind === 'insert-row'}
				<div
					class="dn-board-insert"
					aria-hidden="true"
					style:left="{dropMark.barLeft}px"
					style:top="{dropMark.top}px"
					style:width="{dropMark.barWidth}px"
				>
					<span
						class="dn-board-insert-foot"
						style:left="{dropMark.left - dropMark.barLeft}px"
						style:width="{dropMark.width}px"
					></span>
					<span class="dn-board-insert-pill"><Tape look="acid" size="sm">Insert row</Tape></span>
				</div>
			{:else if dropMark}
				<div
					class="dn-board-footprint"
					aria-hidden="true"
					style:left="{dropMark.left}px"
					style:top="{dropMark.top}px"
					style:width="{dropMark.width}px"
					style:height="{dropMark.height}px"
				></div>
			{/if}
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
		Space picks up. Arrow keys move a column or a row. Shift and arrow keys resize. Space drops.
		Escape cancels.
	</p>
	<p class="sr-only" role="status">{announcement}</p>
</div>
