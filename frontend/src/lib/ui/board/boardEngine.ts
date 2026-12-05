// The arranging rules, with no Svelte and no DOM in them: where a carried
// widget lands, how it tilts, how a pulled corner snaps to an allowed size,
// and what each key and each phone slip button does to the list and says out
// loud. BoardEditor feeds it numbers it measured once and writes back what it
// returns, so nothing here reads layout.

import { BOARD_WIDTHS, spanFor, tracksFor, type BoardBreakpoint } from './layout';
import type { BoardItemMeta, BoardWidth } from './layout';

/** A mouse or pen picks a widget up after this much travel; a touch at once. */
export const DRAG_THRESHOLD_PX = 4;
/** A phone slip's body picks up after this long a hold. */
export const SLIP_HOLD_MS = 350;
/** After a reflow, no new target until the pointer moved this far... */
export const RETARGET_HYSTERESIS_PX = 6;
/** ...and this long has passed. */
export const SWAP_COOLDOWN_MS = 140;
/** Auto-scroll starts this close to the top or bottom of the view. */
export const AUTO_SCROLL_EDGE_PX = 64;
export const AUTO_SCROLL_MAX_PX = 16;

export const REST_TILT_DEG = -0.6;
export const MAX_TILT_DEG = 2.5;
const TILT_SMOOTHING = 0.18;

/** Past a size limit the ghost gives this share of the extra pull... */
const RESIZE_GIVE = 0.2;
/** ...at most this far. */
const RESIZE_GIVE_MAX_PX = 12;
/** A pull this far past the widest or narrowest size shows MAX or MIN. */
const LIMIT_SHOWN_PX = 24;

/** The kit's timings and easings, for the Web Animations the editor runs. */
export const MOTION_MS = { fast: 120, standard: 180, slow: 260 } as const;
export const EASE_SPRING = 'cubic-bezier(0.23, 1, 0.32, 1)';
export const EASE_OVERSHOOT = 'cubic-bezier(0.34, 1.56, 0.64, 1)';
export const EASE_IN = 'cubic-bezier(0.4, 0, 1, 1)';

const WIDTH_SHORT: Record<BoardWidth, string> = {
	quarter: '1/4',
	half: '1/2',
	three_quarter: '3/4',
	full: 'Full'
};
const WIDTH_LONG: Record<BoardWidth, string> = {
	quarter: 'Quarter',
	half: 'Half',
	three_quarter: 'Three-quarter',
	full: 'Full'
};
const WIDTH_WORDS: Record<BoardWidth, string> = {
	quarter: 'quarter width',
	half: 'half width',
	three_quarter: 'three-quarter width',
	full: 'full width'
};

const DOT = ' · ';

function clamp(value: number, low: number, high: number): number {
	return Math.min(high, Math.max(low, value));
}

function rowsWord(rows: number): string {
	return `${rows} row${rows === 1 ? '' : 's'}`;
}

function sentence(text: string): string {
	return text.charAt(0).toUpperCase() + text.slice(1);
}

function hasRowChoice(item: BoardItemMeta): boolean {
	return item.maxRows > item.minRows;
}

/** "half width, 2 rows"; a widget with one row leaves the rows out. */
export function sizeWords(item: BoardItemMeta, fillsRow = false): string {
	let words = WIDTH_WORDS[item.width];
	if (hasRowChoice(item)) words += `, ${rowsWord(item.rows)}`;
	if (fillsRow) words += ', fills its row';
	return words;
}

/** What a tape prints after the name: "1/2 · 2R · Fills row". */
export function tapeSize(item: BoardItemMeta, fillsRow: boolean): string {
	const parts = [WIDTH_SHORT[item.width]];
	if (hasRowChoice(item)) parts.push(`${item.rows}R`);
	if (fillsRow) parts.push('Fills row');
	return parts.join(DOT);
}

/** A phone slip's size line: "Full · 1 row", "1/4 · Paired". */
export function slipSize(item: BoardItemMeta, paired: boolean): string {
	const parts = [WIDTH_SHORT[item.width]];
	if (paired) parts.push('Paired');
	if (hasRowChoice(item)) parts.push(rowsWord(item.rows));
	return parts.join(DOT);
}

/** The resize readout: "Half · 2 rows · Max". */
export function resizeReadout(item: BoardItemMeta, snap: ResizeSnap): string {
	const parts = [WIDTH_LONG[snap.width]];
	if (hasRowChoice(item)) parts.push(rowsWord(snap.rows));
	if (snap.hitMax) parts.push('Max');
	else if (snap.hitMin) parts.push('Min');
	return parts.join(DOT);
}

/** The options a phone slip offers for its width, narrowest first. */
export function widthChoices(item: BoardItemMeta): { value: BoardWidth; label: string }[] {
	return BOARD_WIDTHS.filter((width) => item.allowedWidths.includes(width)).map((width) => ({
		value: width,
		label: WIDTH_SHORT[width]
	}));
}

// ---- carrying a widget with the pointer ----

/** A slot's layout box, in the board's own coordinates. */
export interface SlotBox {
	left: number;
	top: number;
	width: number;
	height: number;
	/** It spans every track, so before and after go by height, not width. */
	fullRow: boolean;
}

/**
 * The place a carried widget would take, from where the pointer is over the
 * slots' boxes, measured once and kept: crossing a slot's midpoint (its
 * horizontal one, or its vertical one for a slot that spans the row) puts the
 * carried widget on that side of it. Above every slot is first, below every
 * slot is last. Null when nothing would change.
 */
export function findInsertIndex(
	slots: readonly SlotBox[],
	x: number,
	y: number,
	from: number
): number | null {
	if (from < 0 || from >= slots.length) return null;
	let top = Infinity;
	let bottom = -Infinity;
	for (let i = 0; i < slots.length; i += 1) {
		const slot = slots[i];
		top = Math.min(top, slot.top);
		bottom = Math.max(bottom, slot.top + slot.height);
		const inside =
			x >= slot.left && x <= slot.left + slot.width && y >= slot.top && y <= slot.top + slot.height;
		if (!inside) continue;
		if (i === from) return null;
		const before = slot.fullRow ? y < slot.top + slot.height / 2 : x < slot.left + slot.width / 2;
		let to = i + (before ? 0 : 1);
		if (from < to) to -= 1;
		return to === from ? null : to;
	}
	if (y < top) return from === 0 ? null : 0;
	if (y > bottom) return from === slots.length - 1 ? null : slots.length - 1;
	return null;
}

/** Holds a new target back for a moment after each reflow. */
export interface RetargetGate {
	lockedUntil: number;
	x: number;
	y: number;
	armed: boolean;
}

export function openGate(): RetargetGate {
	return { lockedUntil: 0, x: 0, y: 0, armed: false };
}

/** A new target may be taken once the cooldown is over and the pointer moved. */
export function mayRetarget(gate: RetargetGate, x: number, y: number, now: number): boolean {
	if (now < gate.lockedUntil) return false;
	if (gate.armed && Math.hypot(x - gate.x, y - gate.y) < RETARGET_HYSTERESIS_PX) return false;
	return true;
}

/** Closes the gate after a reflow, at the pointer's place and time. */
export function closeGate(x: number, y: number, now: number): RetargetGate {
	return { lockedUntil: now + SWAP_COOLDOWN_MS, x, y, armed: true };
}

/** The pointer's sideways speed in px/ms, smoothed over the last moves. */
export function blendVelocity(previous: number, dx: number, dtMs: number): number {
	return previous * 0.55 + (dx / Math.max(8, dtMs)) * 0.45;
}

/** The tilt a carried slip leans toward: -0.6deg at rest, up to 2.5deg each way. */
export function tiltTarget(vx: number, reduced: boolean): number {
	if (reduced) return 0;
	return clamp(REST_TILT_DEG + vx * 2, -MAX_TILT_DEG, MAX_TILT_DEG);
}

/** One frame of the tilt, low-passed toward its target. None under reduced motion. */
export function stepTilt(current: number, vx: number, reduced: boolean): number {
	if (reduced) return 0;
	return current + (tiltTarget(vx, false) - current) * TILT_SMOOTHING;
}

/** How far to scroll this frame while carrying near the top or bottom of the view. */
export function autoScrollStep(y: number, viewTop: number, viewBottom: number): number {
	if (y < viewTop + AUTO_SCROLL_EDGE_PX) {
		const depth = (viewTop + AUTO_SCROLL_EDGE_PX - y) / AUTO_SCROLL_EDGE_PX;
		return -Math.min(AUTO_SCROLL_MAX_PX, depth * AUTO_SCROLL_MAX_PX);
	}
	if (y > viewBottom - AUTO_SCROLL_EDGE_PX) {
		const depth = (y - (viewBottom - AUTO_SCROLL_EDGE_PX)) / AUTO_SCROLL_EDGE_PX;
		return Math.min(AUTO_SCROLL_MAX_PX, depth * AUTO_SCROLL_MAX_PX);
	}
	return 0;
}

/** A copy of the list with one entry moved from one place to another. */
export function moveInList<T>(list: readonly T[], from: number, to: number): T[] {
	const next = list.slice();
	const [moved] = next.splice(from, 1);
	next.splice(to, 0, moved);
	return next;
}

// ---- pulling the corner ----

/** One width a widget may take, with the pixels it spans on this screen. */
export interface ResizeOption {
	width: BoardWidth;
	span: number;
	px: number;
}

/**
 * The widths a corner can snap to on this screen, narrowest first, one per
 * span. On a tablet a quarter and a half take the same track, as do
 * three-quarters and full: the width the widget has now is kept for its own
 * span, and the wider one stands for the other, so pulling a full widget to
 * one tablet track makes it a half, never a desktop quarter.
 */
export function resizeOptions(
	item: BoardItemMeta,
	breakpoint: BoardBreakpoint,
	boardWidthPx: number,
	gapPx: number
): ResizeOption[] {
	const tracks = tracksFor(breakpoint);
	const track = (boardWidthPx - gapPx * (tracks - 1)) / tracks;
	const options: ResizeOption[] = [];
	for (const width of BOARD_WIDTHS) {
		if (!item.allowedWidths.includes(width)) continue;
		const span = Math.min(spanFor(width, breakpoint), tracks);
		const same = options.find((option) => option.span === span);
		if (!same) options.push({ width, span, px: span * track + (span - 1) * gapPx });
		else if (same.width !== item.width) same.width = width;
	}
	return options.sort((a, b) => a.span - b.span);
}

/** Whether the corner has anything to do here: two spans to choose from, or rows. */
export function canResize(item: BoardItemMeta, breakpoint: BoardBreakpoint): boolean {
	if (hasRowChoice(item)) return true;
	const spans = new Set(item.allowedWidths.map((width) => spanFor(width, breakpoint)));
	return spans.size > 1;
}

export interface ResizeInput {
	/** The width the widget has now, kept when it has no other to snap to. */
	width: BoardWidth;
	/** From `resizeOptions`, narrowest first. */
	options: readonly ResizeOption[];
	startWidthPx: number;
	startHeightPx: number;
	/** The pointer's travel since the corner was taken. */
	dx: number;
	dy: number;
	rows: number;
	minRows: number;
	maxRows: number;
	/** The height one row of content takes. */
	rowStepPx: number;
	reduced: boolean;
}

export interface ResizeSnap {
	width: BoardWidth;
	rows: number;
	/** Pulled past the narrowest width or the fewest rows. */
	hitMin: boolean;
	/** Pulled past the widest width or the most rows. */
	hitMax: boolean;
	/** How far the ghost gives past a width limit: + past the widest, - past the narrowest. */
	overflowPx: number;
	ghostWidthPx: number;
	ghostHeightPx: number;
}

function give(px: number, reduced: boolean): number {
	return reduced ? 0 : Math.min(RESIZE_GIVE_MAX_PX, px * RESIZE_GIVE);
}

/**
 * Snaps a pulled corner to the nearest allowed width and row count. Past a
 * limit the ghost gives a fifth of the extra pull, 12px at most, and says
 * MAX or MIN; under reduced motion it gives nothing but still says so.
 */
export function computeResizeSnap(input: ResizeInput): ResizeSnap {
	const { options, reduced } = input;
	let width = options[0]?.width ?? input.width;
	let ghostWidthPx = input.startWidthPx;
	let overflowPx = 0;
	let hitMin = false;
	let hitMax = false;

	// With one width or none only the rows move, so there is no sideways limit.
	if (options.length > 1) {
		const want = input.startWidthPx + input.dx;
		let best = options[0];
		for (const option of options) {
			if (Math.abs(option.px - want) < Math.abs(best.px - want)) best = option;
		}
		const narrowest = options[0];
		const widest = options[options.length - 1];
		width = best.width;
		ghostWidthPx = best.px;
		if (best === widest && want > widest.px) {
			const over = want - widest.px;
			overflowPx = give(over, reduced);
			ghostWidthPx = widest.px + overflowPx;
			hitMax = over > LIMIT_SHOWN_PX;
		} else if (best === narrowest && want < narrowest.px) {
			const under = narrowest.px - want;
			overflowPx = -give(under, reduced);
			ghostWidthPx = narrowest.px + overflowPx;
			hitMin = under > LIMIT_SHOWN_PX;
		}
	}

	let rows = input.rows;
	let ghostHeightPx = input.startHeightPx;
	if (input.maxRows > input.minRows && input.rowStepPx > 0) {
		const wantHeight = input.startHeightPx + input.dy;
		const fraction = wantHeight / input.rowStepPx;
		rows = clamp(Math.round(fraction), input.minRows, input.maxRows);
		ghostHeightPx = rows * input.rowStepPx;
		if (fraction > input.maxRows + 0.35) {
			ghostHeightPx += give(wantHeight - input.maxRows * input.rowStepPx, reduced);
			if (fraction > input.maxRows + 0.7) hitMax = true;
		} else if (fraction < input.minRows - 0.35) {
			ghostHeightPx -= give(input.minRows * input.rowStepPx - wantHeight, reduced);
			if (fraction < input.minRows - 0.7) hitMin = true;
		}
	}

	return { width, rows, hitMin, hitMax, overflowPx, ghostWidthPx, ghostHeightPx };
}

// ---- the keyboard ----

/** The widget picked up from the keyboard, and the list as it was. */
export interface Carried<T extends BoardItemMeta> {
	id: string;
	origin: readonly T[];
}

export type KeyboardAction =
	| { type: 'grab'; id: string }
	| { type: 'move'; delta: number }
	| { type: 'moveEdge'; edge: 'start' | 'end' }
	| { type: 'resizeWidth'; delta: number }
	| { type: 'resizeRows'; delta: number }
	| { type: 'drop' }
	| { type: 'cancel' };

export interface KeyboardState<T extends BoardItemMeta> {
	items: readonly T[];
	carried: Carried<T> | null;
}

export interface KeyboardResult<T extends BoardItemMeta> extends KeyboardState<T> {
	/** One sentence for the board's status line; empty when nothing happened. */
	announcement: string;
	/** On a drop that changed something: `items` is the list to keep. */
	committed: boolean;
}

function sameList<T extends BoardItemMeta>(a: readonly T[], b: readonly T[]): boolean {
	if (a.length !== b.length) return false;
	return a.every(
		(item, i) => item.id === b[i].id && item.width === b[i].width && item.rows === b[i].rows
	);
}

export interface SizeStep<T extends BoardItemMeta> {
	items: readonly T[];
	changed: boolean;
	announcement: string;
}

/**
 * One step to the next narrower or wider allowed width, or one row fewer or
 * more: what Shift and the arrows do to a carried widget, and the arrows do
 * on its resize corner.
 */
export function stepSize<T extends BoardItemMeta>(
	items: readonly T[],
	id: string,
	axis: 'width' | 'rows',
	delta: number
): SizeStep<T> {
	const index = items.findIndex((item) => item.id === id);
	if (index < 0) return { items, changed: false, announcement: '' };
	const item = items[index];
	let next: T;
	if (axis === 'width') {
		const widths = BOARD_WIDTHS.filter((width) => item.allowedWidths.includes(width));
		if (widths.length < 2)
			return { items, changed: false, announcement: 'This one has one width.' };
		const at = widths.indexOf(item.width) + delta;
		if (at < 0) return { items, changed: false, announcement: 'Already as narrow as it goes.' };
		if (at >= widths.length) {
			return { items, changed: false, announcement: 'Already as wide as it goes.' };
		}
		next = { ...item, width: widths[at] };
	} else {
		if (!hasRowChoice(item))
			return { items, changed: false, announcement: 'This one has one row.' };
		const rows = item.rows + delta;
		if (rows < item.minRows) {
			return { items, changed: false, announcement: `Already ${rowsWord(item.minRows)}.` };
		}
		if (rows > item.maxRows) {
			return { items, changed: false, announcement: `Already ${rowsWord(item.maxRows)}.` };
		}
		next = { ...item, rows };
	}
	const list = items.slice();
	list[index] = next;
	return { items: list, changed: true, announcement: `${sentence(sizeWords(next))}.` };
}

function placeOf<T extends BoardItemMeta>(items: readonly T[], id: string): string {
	return `${items.findIndex((item) => item.id === id) + 1} of ${items.length}`;
}

/**
 * The keyboard on a widget's tape: Space or Enter picks it up and drops it,
 * the arrows move it one place, Home and End to the ends, Shift and the
 * arrows resize it, and Escape puts it back where and how it was.
 */
export function reduceKeyboard<T extends BoardItemMeta>(
	state: KeyboardState<T>,
	action: KeyboardAction
): KeyboardResult<T> {
	const { items, carried } = state;
	const quiet = { items, carried, announcement: '', committed: false };

	if (action.type === 'grab') {
		const item = items.find((each) => each.id === action.id);
		if (!item) return quiet;
		return {
			items,
			carried: { id: item.id, origin: items },
			announcement: `${item.title} picked up. ${placeOf(items, item.id)}.`,
			committed: false
		};
	}
	if (!carried) return quiet;
	const from = items.findIndex((item) => item.id === carried.id);
	if (from < 0) return { ...quiet, carried: null };
	const title = items[from].title;

	switch (action.type) {
		case 'move':
		case 'moveEdge': {
			const to =
				action.type === 'move'
					? clamp(from + action.delta, 0, items.length - 1)
					: action.edge === 'start'
						? 0
						: items.length - 1;
			if (to === from) {
				return { ...quiet, announcement: to === 0 ? 'Already first.' : 'Already last.' };
			}
			return {
				items: moveInList(items, from, to),
				carried,
				announcement: `Moved to ${to + 1} of ${items.length}.`,
				committed: false
			};
		}
		case 'resizeWidth':
		case 'resizeRows': {
			const step = stepSize(
				items,
				carried.id,
				action.type === 'resizeWidth' ? 'width' : 'rows',
				action.delta
			);
			return { items: step.items, carried, announcement: step.announcement, committed: false };
		}
		case 'drop':
			return {
				items,
				carried: null,
				announcement: `${title} dropped at ${placeOf(items, carried.id)}.`,
				committed: !sameList(items, carried.origin)
			};
		case 'cancel':
			return {
				items: carried.origin,
				carried: null,
				announcement: `Move cancelled. ${title} is back at ${placeOf(carried.origin, carried.id)}.`,
				committed: false
			};
	}
}

// ---- phone slips ----

export type SlipAction =
	| { type: 'moveUp'; id: string }
	| { type: 'moveDown'; id: string }
	| { type: 'setWidth'; id: string; width: BoardWidth }
	| { type: 'setRows'; id: string; rows: number }
	| { type: 'hide'; id: string };

export interface SlipResult<T extends BoardItemMeta> {
	items: readonly T[];
	changed: boolean;
	announcement: string;
	/** On a hide: what was taken off the board and where it was. */
	hidden?: { item: T; index: number };
	/** On a hide: the slip that takes focus next, or null when none is left. */
	focusId?: string | null;
}

/** The buttons on a phone slip and in its Options. */
export function reduceSlips<T extends BoardItemMeta>(
	items: readonly T[],
	action: SlipAction
): SlipResult<T> {
	const index = items.findIndex((item) => item.id === action.id);
	if (index < 0) return { items, changed: false, announcement: '' };
	const item = items[index];

	switch (action.type) {
		case 'moveUp':
		case 'moveDown': {
			const to = index + (action.type === 'moveUp' ? -1 : 1);
			if (to < 0) return { items, changed: false, announcement: 'Already first.' };
			if (to >= items.length) return { items, changed: false, announcement: 'Already last.' };
			return {
				items: moveInList(items, index, to),
				changed: true,
				announcement: `${item.title} moved to ${to + 1} of ${items.length}.`
			};
		}
		case 'setWidth': {
			if (!item.allowedWidths.includes(action.width) || action.width === item.width) {
				return { items, changed: false, announcement: '' };
			}
			const list = items.slice();
			list[index] = { ...item, width: action.width };
			return {
				items: list,
				changed: true,
				announcement: `${item.title}: ${WIDTH_WORDS[action.width]}.`
			};
		}
		case 'setRows': {
			const rows = action.rows;
			if (rows < item.minRows || rows > item.maxRows || rows === item.rows) {
				return { items, changed: false, announcement: '' };
			}
			const list = items.slice();
			list[index] = { ...item, rows };
			return { items: list, changed: true, announcement: `${item.title}: ${rowsWord(rows)}.` };
		}
		case 'hide': {
			const list = items.filter((each) => each.id !== item.id);
			const next = items[index + 1] ?? items[index - 1] ?? null;
			return {
				items: list,
				changed: true,
				announcement: `${item.title} hidden. Undo is in the message.`,
				hidden: { item, index },
				focusId: next ? next.id : null
			};
		}
	}
}
