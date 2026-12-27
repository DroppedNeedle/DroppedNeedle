import { prefersReducedMotion } from 'svelte/motion';
import {
	DRAG_THRESHOLD_PX,
	computeResizeSnap,
	resizeOptions,
	resizeReadout,
	resizeTo,
	sizeWords,
	type ResizeOption,
	type ResizeSnap
} from './boardEngine';
import type { BoardItemMeta, PackedItem } from './layout';
import { capturePointer } from './boardFlip';

export interface ResizeGhost {
	left: number;
	top: number;
	width: number;
	height: number;
	readout: string;
	limit: boolean;
	give: boolean;
}

interface ResizeDrag<T extends BoardItemMeta> {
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

interface BoardResizeDeps<T extends BoardItemMeta> {
	shown: () => readonly T[];
	boardEl: () => HTMLElement | null;
	slotEls: ReadonlyMap<string, HTMLElement>;
	isCarryBusy: () => boolean;
	dropKeyboardCarry: () => void;
	markResized: (id: string) => void;
	announce: (message: string) => void;
	onchange: () => ((items: T[]) => void) | undefined;
}

export interface BoardResizeController<T extends BoardItemMeta> {
	readonly busy: boolean;
	readonly resizingId: string | null;
	readonly resizeGhost: ResizeGhost | null;
	start: (event: PointerEvent, entry: PackedItem<T>) => void;
	move: (event: PointerEvent) => void;
	end: (event: PointerEvent | null, commit: boolean) => void;
	teardown: () => void;
}

/** Pointer corner-resize controller for the desktop cutting mat. */
export function createBoardResize<T extends BoardItemMeta>(
	deps: BoardResizeDeps<T>
): BoardResizeController<T> {
	let resizingId = $state<string | null>(null);
	let resizeGhost = $state<ResizeGhost | null>(null);

	let resize: ResizeDrag<T> | null = null;

	function snapFor(r: ResizeDrag<T>): ResizeSnap {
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

	function paintResize(): void {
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

	function startResize(event: PointerEvent, entry: PackedItem<T>): void {
		if (event.pointerType === 'mouse' && event.button !== 0) return;
		if (deps.isCarryBusy() || resize) return;
		const item = entry.item;
		const el = deps.slotEls.get(item.id);
		const board = deps.boardEl();
		if (!el || !board) return;
		if (!capturePointer(event.currentTarget as HTMLElement, event.pointerId)) return;
		deps.dropKeyboardCarry();
		const gap = parseFloat(getComputedStyle(board).columnGap) || 0;
		resize = {
			item,
			pointerId: event.pointerId,
			startX: event.clientX,
			startY: event.clientY,
			dx: 0,
			dy: 0,
			moved: false,
			options: resizeOptions(item, 'desktop', board.clientWidth, gap),
			startWidth: el.offsetWidth,
			startHeight: el.offsetHeight,
			rowStep: el.offsetHeight / Math.max(1, item.rows),
			left: el.offsetLeft,
			top: el.offsetTop,
			originLeft: board.offsetLeft,
			originTop: board.offsetTop,
			boardWidth: board.clientWidth,
			frame: 0
		};
		resizingId = item.id;
		document.documentElement.classList.add('dn-board-resizing');
		paintResize();
	}

	function moveResize(event: PointerEvent): void {
		const r = resize;
		if (!r || event.pointerId !== r.pointerId) return;
		event.preventDefault();
		r.dx = event.clientX - r.startX;
		r.dy = event.clientY - r.startY;
		if (!r.moved && Math.hypot(r.dx, r.dy) < DRAG_THRESHOLD_PX) return;
		r.moved = true;
		if (!r.frame) r.frame = requestAnimationFrame(paintResize);
	}

	function endResize(event: PointerEvent | null, commit: boolean): void {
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
		const next = resizeTo(deps.shown(), r.item.id, snap.width, snap.rows);
		deps.markResized(r.item.id);
		deps.onchange()?.(next);
		const resized = next.find((item) => item.id === r.item.id);
		if (resized) deps.announce(`${resized.title}: ${sizeWords(resized)}.`);
	}

	function teardown(): void {
		const r = resize;
		if (r) {
			resize = null;
			cancelAnimationFrame(r.frame);
		}
		resizingId = null;
		resizeGhost = null;
	}

	return {
		get busy() {
			return resize !== null;
		},
		get resizingId() {
			return resizingId;
		},
		get resizeGhost() {
			return resizeGhost;
		},
		start: startResize,
		move: moveResize,
		end: endResize,
		teardown
	};
}
