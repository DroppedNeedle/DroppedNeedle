import { tick } from 'svelte';
import { prefersReducedMotion } from 'svelte/motion';
import {
	DRAG_THRESHOLD_PX,
	SLIP_HOLD_MS,
	applyDrop,
	autoScrollStep,
	blendVelocity,
	findDropTarget,
	moveToIndex,
	sameLayout,
	stepTilt,
	type DropGeometry,
	type DropTarget
} from './boardEngine';
import type { BoardItemMeta, PackedItem } from './layout';
import {
	capturePointer,
	computeDropMark,
	makeCarrySlip,
	measureDesktopGrid,
	sameDropTarget,
	settleLiftedSlot,
	type DropMark
} from './boardFlip';

// Where the pointer holds the carried slip: on its tape.
const GRAB_X = 20;
const GRAB_Y = 22;

interface PointerCarry<T extends BoardItemMeta> {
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

interface BoardPointerCarryDeps<T extends BoardItemMeta> {
	phone: () => boolean;
	shown: () => readonly T[];
	packed: () => readonly PackedItem<T>[];
	boardEl: () => HTMLElement | null;
	slotEls: ReadonlyMap<string, HTMLElement>;
	isResizeBusy: () => boolean;
	dropKeyboardCarry: () => void;
	titleOf: (id: string) => string;
	placeIn: (list: readonly T[], id: string) => string;
	announce: (message: string) => void;
	onchange: () => ((items: T[]) => void) | undefined;
}

export interface BoardPointerCarryController {
	readonly busy: boolean;
	readonly started: boolean;
	readonly landingId: string | null;
	readonly liftedId: string | null;
	readonly dropMark: DropMark | null;
	readonly slipMark: number | null;
	start: (event: PointerEvent, id: string, how: 'handle' | 'hold') => void;
	slipDown: (event: PointerEvent, id: string) => void;
	move: (event: PointerEvent) => void;
	end: (event: PointerEvent | null, commit: boolean) => Promise<void>;
	teardown: () => void;
}

/**
 * Pointer drag-and-carry controller for desktop mat and phone slip lists.
 * Must be called synchronously at top level of component `<script>`.
 */
export function createBoardPointerCarry<T extends BoardItemMeta>(
	deps: BoardPointerCarryDeps<T>
): BoardPointerCarryController {
	let landingId = $state<string | null>(null);
	let liftedId = $state<string | null>(null);
	// Where a carried widget would land, in the mat's own coordinates.
	let dropMark = $state<DropMark | null>(null);
	// The line between phone slips where a carried one would go.
	let slipMark = $state<number | null>(null);

	let carry: PointerCarry<T> | null = null;

	$effect(() => {
		const list = deps.phone() ? deps.boardEl() : null;
		if (!list) return;
		const holdStill = (event: TouchEvent) => {
			if (carry?.started) event.preventDefault();
		};
		list.addEventListener('touchmove', holdStill, { passive: false });
		return () => list.removeEventListener('touchmove', holdStill);
	});

	function boardTopNow(c: PointerCarry<T>): number {
		// read now, so a frame that scrolled is never a frame behind
		return c.boardTop - (window.scrollY - c.scrollAtCache);
	}

	function pose(c: PointerCarry<T>): { tilt: string; scale: number } {
		const reduced = prefersReducedMotion.current;
		return { tilt: (c.tilt * c.lift).toFixed(2), scale: reduced ? 1 : 1 + 0.03 * c.lift };
	}

	function placeLifted(c: PointerCarry<T>): void {
		const el = deps.slotEls.get(c.id);
		if (!el) return;
		const { tilt, scale } = pose(c);
		const dy = c.y - c.grabY - (boardTopNow(c) + c.slipTop);
		el.style.transform = `translate3d(0, ${dy.toFixed(1)}px, 0) rotate(${tilt}deg) scale(${scale})`;
	}

	function placeGhost(c: PointerCarry<T>): void {
		if (!c.ghost) return;
		const { tilt, scale } = pose(c);
		const x = c.x - GRAB_X;
		const y = c.y - GRAB_Y - 4 * c.lift;
		c.ghost.style.transform = `translate3d(${x.toFixed(1)}px, ${y.toFixed(1)}px, 0) rotate(${tilt}deg) scale(${scale})`;
	}

	function offBoard(c: PointerCarry<T>): boolean {
		const top = boardTopNow(c);
		return (
			c.x < c.boardLeft - 48 ||
			c.x > c.boardLeft + c.boardWidth + 48 ||
			c.y < top - 80 ||
			c.y > top + c.boardHeight + 80
		);
	}

	function retarget(c: PointerCarry<T>): void {
		const x = c.x - c.boardLeft;
		const y = c.y - boardTopNow(c);
		if (c.slip) {
			const from = c.origin.findIndex((item) => item.id === c.id);
			const to = c.slips.filter((box) => (box.top + box.bottom) / 2 < y).length;
			if (to === c.to) return;
			c.to = to;
			const listTop = deps.boardEl()?.offsetTop ?? 0;
			slipMark =
				to === from
					? null
					: listTop + (to === 0 ? (c.slips[0]?.top ?? 0) - 4 : c.slips[to - 1].bottom + 4);
			return;
		}
		const target = offBoard(c) ? null : findDropTarget(c.geometry, c.origin, c.id, x, y);
		if (sameDropTarget(target, c.target)) return;
		c.target = target;
		const item = deps.shown().find((each) => each.id === c.id);
		dropMark = computeDropMark(
			item,
			c.geometry,
			c.originLeft,
			c.originTop,
			c.boardWidth,
			c.rowGap,
			target
		);
	}

	function carryFrame(): void {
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

	// Rows and tracks measured once, in the board's own coordinates, so a
	// scroll while carrying never needs a new measure.
	function measureBoard(c: PointerCarry<T>, board: HTMLElement): void {
		const rect = board.getBoundingClientRect();
		c.boardLeft = rect.left;
		c.boardTop = rect.top;
		c.boardWidth = rect.width;
		c.boardHeight = rect.height;
		c.viewHeight = window.innerHeight;
		c.scrollAtCache = window.scrollY;
		if (c.slip) {
			c.slipTop = deps.slotEls.get(c.id)?.offsetTop ?? 0;
			c.slips = deps
				.packed()
				.filter((entry) => entry.item.id !== c.id)
				.map((entry) => {
					const el = deps.slotEls.get(entry.item.id);
					const top = el?.offsetTop ?? 0;
					return { top, bottom: top + (el?.offsetHeight ?? 0) };
				});
			return;
		}
		const grid = measureDesktopGrid(board);
		c.originLeft = grid.originLeft;
		c.originTop = grid.originTop;
		c.rowGap = grid.rowGap;
		c.geometry = grid.geometry;
	}

	function beginCarry(c: PointerCarry<T>): void {
		const el = deps.slotEls.get(c.id);
		const board = deps.boardEl();
		if (!el || !board) {
			carry = null;
			return;
		}
		const shown = deps.shown();
		c.started = true;
		c.origin = shown;
		c.to = shown.findIndex((item) => item.id === c.id);
		c.t = performance.now();
		measureBoard(c, board);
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
		deps.announce(`${deps.titleOf(c.id)} picked up. ${deps.placeIn(shown, c.id)}.`);
		c.frame = requestAnimationFrame(carryFrame);
	}

	function cancelCarry(): void {
		const c = carry;
		if (!c) return;
		carry = null;
		clearTimeout(c.holdTimer);
	}

	function initCarry(event: PointerEvent, id: string, how: 'handle' | 'hold'): PointerCarry<T> {
		return {
			id,
			pointerId: event.pointerId,
			slip: deps.phone(),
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
			origin: deps.shown(),
			ghost: null,
			frame: 0
		};
	}

	function startCarry(event: PointerEvent, id: string, how: 'handle' | 'hold'): void {
		if (event.pointerType === 'mouse' && event.button !== 0) return;
		if (carry || deps.isResizeBusy()) return;
		deps.dropKeyboardCarry();
		const target = event.currentTarget as HTMLElement;
		if (how === 'handle' && !capturePointer(target, event.pointerId)) return;
		carry = initCarry(event, id, how);
		if (how === 'hold') {
			const current = carry;
			current.holdTimer = window.setTimeout(() => {
				if (carry !== current || current.started) return;
				current.holding = false;
				if (!capturePointer(target, current.pointerId)) {
					cancelCarry();
					return;
				}
				beginCarry(current);
			}, SLIP_HOLD_MS);
		} else if (event.pointerType === 'touch') {
			beginCarry(carry);
		}
	}

	function slipDown(event: PointerEvent, id: string): void {
		if (event.pointerType !== 'touch') return;
		if ((event.target as Element).closest('button, a, input, label')) return;
		startCarry(event, id, 'hold');
	}

	function moveCarry(event: PointerEvent): void {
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

	async function endCarry(event: PointerEvent | null, commit: boolean): Promise<void> {
		const c = carry;
		if (!c || (event && event.pointerId !== c.pointerId)) return;
		carry = null;
		clearTimeout(c.holdTimer);
		cancelAnimationFrame(c.frame);
		if (!c.started) return;
		document.documentElement.classList.remove('dn-board-dragging');
		const keep = commit && (c.slip || !offBoard(c));
		const title = deps.titleOf(c.id);
		let next: T[] = c.origin.slice();
		if (keep && c.slip) next = moveToIndex(c.origin, c.id, c.to);
		else if (keep && c.target) next = applyDrop(c.origin, c.id, c.target);

		const lifted = c.slip ? deps.slotEls.get(c.id) : null;
		const liftedAt = lifted ? lifted.getBoundingClientRect() : null;
		if (lifted) lifted.style.transform = '';
		const tilt = c.tilt * c.lift;

		if (keep && !sameLayout(next, c.origin)) deps.onchange()?.(next.slice());
		landingId = null;
		liftedId = null;
		dropMark = null;
		slipMark = null;
		c.ghost?.remove();
		deps.announce(
			keep
				? `${title} dropped at ${deps.placeIn(next, c.id)}.`
				: `Move cancelled. ${title} is back at ${deps.placeIn(c.origin, c.id)}.`
		);

		await tick();
		const el = deps.slotEls.get(c.id);
		if (!liftedAt || !el || prefersReducedMotion.current) return;
		settleLiftedSlot(el, liftedAt, tilt, keep);
	}

	function teardown(): void {
		const c = carry;
		if (c) {
			carry = null;
			clearTimeout(c.holdTimer);
			cancelAnimationFrame(c.frame);
			c.ghost?.remove();
			if (c.slip) deps.slotEls.get(c.id)?.style.removeProperty('transform');
		}
		landingId = null;
		liftedId = null;
		dropMark = null;
		slipMark = null;
	}

	return {
		get busy() {
			return carry !== null;
		},
		get started() {
			return Boolean(carry?.started);
		},
		get landingId() {
			return landingId;
		},
		get liftedId() {
			return liftedId;
		},
		get dropMark() {
			return dropMark;
		},
		get slipMark() {
			return slipMark;
		},
		start: startCarry,
		slipDown,
		move: moveCarry,
		end: endCarry,
		teardown
	};
}
