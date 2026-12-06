// The arranging rules, with no Svelte and no DOM in them: where a carried
// widget would land and what that does to the others, how it tilts, how a
// pulled corner snaps to an allowed size, and what each key and each phone
// slip button does to the board and says out loud. BoardEditor feeds it
// numbers it measured once and writes back what it returns, so nothing here
// reads layout. Every list it takes and gives back is placed (each widget
// has its desktop `col` and `row`) and in reading order.

import {
	BOARD_WIDTHS,
	DESKTOP_TRACKS,
	byPlace,
	desktopSpan,
	spanFor,
	tracksFor,
	type BoardBreakpoint
} from './layout';
import type { BoardItemMeta, BoardWidth } from './layout';

/** A mouse or pen picks a widget up after this much travel; a touch at once. */
export const DRAG_THRESHOLD_PX = 4;
/** A phone slip's body picks up after this long a hold. */
export const SLIP_HOLD_MS = 350;
/** Auto-scroll starts this close to the top or bottom of the view. */
export const AUTO_SCROLL_EDGE_PX = 88;
export const AUTO_SCROLL_MAX_PX = 20;
/** A narrow widget carried this close to a row's top or bottom edge goes between rows. */
export const ROW_EDGE_PX = 20;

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
export function sizeWords(item: BoardItemMeta): string {
	let words = WIDTH_WORDS[item.width];
	if (hasRowChoice(item)) words += `, ${rowsWord(item.rows)}`;
	return words;
}

/** What a tape prints after the name: "1/2 · 2R". */
export function tapeSize(item: BoardItemMeta): string {
	const parts = item.tapeTag ? [item.tapeTag, WIDTH_SHORT[item.width]] : [WIDTH_SHORT[item.width]];
	if (hasRowChoice(item)) parts.push(`${item.rows}R`);
	return parts.join(DOT);
}

/** "row 2, column 3", counted from 1. */
export function placeWords(item: Pick<BoardItemMeta, 'col' | 'row'>): string {
	return `row ${(item.row ?? 0) + 1}, column ${(item.col ?? 0) + 1}`;
}

/** A phone slip's size line: "Full · 1 row", "1/4 · Paired". */
export function slipSize(item: BoardItemMeta, paired: boolean): string {
	const parts = item.tapeTag ? [item.tapeTag, WIDTH_SHORT[item.width]] : [WIDTH_SHORT[item.width]];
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

// ---- the board's moves ----

const colOf = (item: BoardItemMeta) => item.col ?? 0;
const rowOf = (item: BoardItemMeta) => item.row ?? 0;
const spanOf = (item: BoardItemMeta) => desktopSpan(item.width);

function overlaps(a: BoardItemMeta, b: BoardItemMeta): boolean {
	return colOf(a) < colOf(b) + spanOf(b) && colOf(b) < colOf(a) + spanOf(a);
}

function alone<T extends BoardItemMeta>(items: readonly T[], item: T): boolean {
	return !items.some((each) => each.id !== item.id && rowOf(each) === rowOf(item));
}

function lastRow(items: readonly BoardItemMeta[]): number {
	return items.reduce((deepest, item) => Math.max(deepest, rowOf(item)), -1);
}

/** Whether `item` would fit at this row and column with nothing under it. */
export function fitsAt<T extends BoardItemMeta>(
	items: readonly T[],
	item: T,
	row: number,
	col: number
): boolean {
	const probe = { ...item, row, col };
	return !items.some((each) => each.id !== item.id && rowOf(each) === row && overlaps(each, probe));
}

/** Whether two placed lists lay out the same board. */
export function sameLayout<T extends BoardItemMeta>(a: readonly T[], b: readonly T[]): boolean {
	if (a.length !== b.length) return false;
	const before = new Map(b.map((item) => [item.id, item]));
	return a.every((item) => {
		const was = before.get(item.id);
		return (
			was !== undefined &&
			was.width === item.width &&
			was.rows === item.rows &&
			colOf(was) === colOf(item) &&
			rowOf(was) === rowOf(item)
		);
	});
}

// Each widget `moved` now covers goes down a row, and each those then
// cover, row by row; nothing it does not cover moves.
function pushDown<T extends BoardItemMeta>(list: T[], moved: T) {
	let row = rowOf(moved);
	let going = list.filter(
		(each) => each.id !== moved.id && rowOf(each) === row && overlaps(each, moved)
	);
	while (going.length > 0) {
		row += 1;
		const below = list.filter(
			(each) =>
				each.id !== moved.id &&
				rowOf(each) === row &&
				!going.includes(each) &&
				going.some((mover) => overlaps(each, mover))
		);
		for (const each of going) each.row = row;
		going = below;
	}
}

function closeRow<T extends BoardItemMeta>(list: T[], row: number) {
	if (list.some((each) => rowOf(each) === row)) return;
	for (const each of list) if (rowOf(each) > row) each.row = rowOf(each) - 1;
}

function edit<T extends BoardItemMeta>(items: readonly T[], id: string) {
	const list = items.map((item) => ({ ...item }));
	const moved = list.find((item) => item.id === id);
	return { list, moved };
}

/**
 * A new row before `beforeRow` holding only the widget, at `col`: every
 * widget on that row and below goes down one, keeping its column. A row the
 * widget leaves empty closes up.
 */
export function insertRow<T extends BoardItemMeta>(
	items: readonly T[],
	id: string,
	beforeRow: number,
	col: number
): T[] {
	const { list, moved } = edit(items, id);
	if (!moved) return items.slice();
	const was = rowOf(moved);
	for (const each of list)
		if (each !== moved && rowOf(each) >= beforeRow) each.row = rowOf(each) + 1;
	moved.row = beforeRow;
	moved.col = Math.min(Math.max(col, 0), DESKTOP_TRACKS - spanOf(moved));
	closeRow(list, was >= beforeRow ? was + 1 : was);
	return list.sort(byPlace);
}

/**
 * The widget at this row and column. Into empty tracks nothing else moves;
 * a widget it covers goes down out of its way. With `tidy`, a row it leaves
 * empty closes up; without, the row stays while arranging, so nothing below
 * jumps.
 */
export function placeCell<T extends BoardItemMeta>(
	items: readonly T[],
	id: string,
	row: number,
	col: number,
	tidy = false
): T[] {
	const { list, moved } = edit(items, id);
	if (!moved) return items.slice();
	const was = rowOf(moved);
	moved.row = row;
	moved.col = Math.min(Math.max(col, 0), DESKTOP_TRACKS - spanOf(moved));
	pushDown(list, moved);
	if (tidy && was !== row) closeRow(list, was);
	return list.sort(byPlace);
}

/** A new width and rows: a wider widget steps left to fit and moves what it now covers down. */
export function resizeTo<T extends BoardItemMeta>(
	items: readonly T[],
	id: string,
	width: BoardWidth,
	rows: number
): T[] {
	const { list, moved } = edit(items, id);
	if (!moved) return items.slice();
	moved.width = width;
	moved.rows = rows;
	moved.col = Math.min(colOf(moved), DESKTOP_TRACKS - spanOf(moved));
	pushDown(list, moved);
	return list.sort(byPlace);
}

/**
 * The widget moved to `to` in reading order, as a phone slip moves: onto a
 * row of its own just above the widget it now comes before, or just below
 * the row of the one it now comes after.
 */
export function moveToIndex<T extends BoardItemMeta>(
	items: readonly T[],
	id: string,
	to: number
): T[] {
	const from = items.findIndex((item) => item.id === id);
	if (from < 0 || to === from) return items.slice();
	const item = items[from];
	const others = items.filter((each) => each.id !== id);
	if (to < from) return insertRow(items, id, rowOf(others[to]), colOf(item));
	return insertRow(items, id, rowOf(others[to - 1]) + 1, colOf(item));
}

// ---- carrying a widget with the pointer ----

/** One desktop row's band, in the board's own coordinates. */
export interface RowBand {
	row: number;
	top: number;
	bottom: number;
}

/** The board as measured when a widget was picked up. */
export interface DropGeometry {
	/** Every row from 0 to the last, empty ones included, top to bottom. */
	rows: readonly RowBand[];
	trackPx: number;
	gapPx: number;
}

export type DropTarget =
	| { kind: 'insert-row'; beforeRow: number; col: number }
	| { kind: 'cell'; row: number; col: number };

/**
 * Where a carried widget would land, from the pointer over the board. A
 * full-width widget goes between rows: the top half of a row puts it above,
 * the bottom half below. A narrower one goes between rows within 20px of a
 * row's edge, and into that row's tracks under the pointer anywhere else,
 * as does any widget over an empty row; below the last row is a new row.
 * Null when nothing would change.
 */
export function findDropTarget<T extends BoardItemMeta>(
	geometry: DropGeometry,
	items: readonly T[],
	id: string,
	x: number,
	y: number
): DropTarget | null {
	const item = items.find((each) => each.id === id);
	const { rows } = geometry;
	if (!item || rows.length === 0) return null;
	const span = spanOf(item);
	const col = Math.min(
		Math.max(Math.floor(x / (geometry.trackPx + geometry.gapPx)), 0),
		DESKTOP_TRACKS - span
	);
	let target: DropTarget = { kind: 'insert-row', beforeRow: rows[rows.length - 1].row + 1, col };
	for (const band of rows) {
		// an empty row takes a widget of any width straight into it
		const open = !items.some((each) => each.id !== id && rowOf(each) === band.row);
		const edge =
			span >= DESKTOP_TRACKS && !open
				? (band.bottom - band.top) / 2
				: Math.min(ROW_EDGE_PX, (band.bottom - band.top) / 4);
		if (y < band.top + edge) {
			target = { kind: 'insert-row', beforeRow: band.row, col };
			break;
		}
		if ((open || span < DESKTOP_TRACKS) && y <= band.bottom - edge) {
			target = { kind: 'cell', row: band.row, col };
			break;
		}
	}
	const row = rowOf(item);
	const same =
		col === colOf(item) &&
		(target.kind === 'cell'
			? target.row === row
			: alone(items, item) && (target.beforeRow === row || target.beforeRow === row + 1));
	return same ? null : target;
}

/** The board once a carried widget lands on its target. */
export function applyDrop<T extends BoardItemMeta>(
	items: readonly T[],
	id: string,
	target: DropTarget
): T[] {
	return target.kind === 'insert-row'
		? insertRow(items, id, target.beforeRow, target.col)
		: placeCell(items, id, target.row, target.col);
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

/** The widget picked up from the keyboard, and the board as it was. */
export interface Carried<T extends BoardItemMeta> {
	id: string;
	origin: readonly T[];
}

export type KeyboardAction =
	| { type: 'grab'; id: string }
	| { type: 'move'; dx: number; dy: number }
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
	/** On a drop that changed something: `items` is the board to keep. */
	committed: boolean;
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
	const item = items.find((each) => each.id === id);
	if (!item) return { items, changed: false, announcement: '' };
	let width = item.width;
	let rows = item.rows;
	if (axis === 'width') {
		const widths = BOARD_WIDTHS.filter((each) => item.allowedWidths.includes(each));
		if (widths.length < 2)
			return { items, changed: false, announcement: 'This one has one width.' };
		const at = widths.indexOf(item.width) + delta;
		if (at < 0) return { items, changed: false, announcement: 'Already as narrow as it goes.' };
		if (at >= widths.length) {
			return { items, changed: false, announcement: 'Already as wide as it goes.' };
		}
		width = widths[at];
	} else {
		if (!hasRowChoice(item))
			return { items, changed: false, announcement: 'This one has one row.' };
		rows = item.rows + delta;
		if (rows < item.minRows) {
			return { items, changed: false, announcement: `Already ${rowsWord(item.minRows)}.` };
		}
		if (rows > item.maxRows) {
			return { items, changed: false, announcement: `Already ${rowsWord(item.maxRows)}.` };
		}
	}
	const list = resizeTo(items, id, width, rows);
	const next = list.find((each) => each.id === id) ?? item;
	return { items: list, changed: true, announcement: `${sentence(sizeWords(next))}.` };
}

// One column left or right: into free tracks, or past the widget beside it,
// the two swapping places.
function stepSideways<T extends BoardItemMeta>(items: readonly T[], item: T, dx: number): T[] {
	const col = colOf(item) + dx;
	if (fitsAt(items, item, rowOf(item), col)) return placeCell(items, item.id, rowOf(item), col);
	const { list, moved } = edit(items, item.id);
	const beside = list.find(
		(each) =>
			each.id !== item.id &&
			rowOf(each) === rowOf(item) &&
			(dx > 0
				? colOf(each) === colOf(item) + spanOf(item)
				: colOf(each) + spanOf(each) === colOf(item))
	);
	if (!moved || !beside) return items.slice();
	if (dx > 0) {
		beside.col = colOf(item);
		moved.col = colOf(item) + spanOf(beside);
	} else {
		moved.col = colOf(beside);
		beside.col = colOf(beside) + spanOf(item);
	}
	return list.sort(byPlace);
}

// One row up or down: into the free tracks under it on the next row, else
// onto a row of its own past that row.
function stepVertical<T extends BoardItemMeta>(items: readonly T[], item: T, dy: number): T[] {
	const row = rowOf(item);
	const col = colOf(item);
	const only = alone(items, item);
	const to = row + dy;
	if (to < 0 || to > lastRow(items)) {
		if (only) return items.slice();
		return insertRow(items, item.id, dy < 0 ? 0 : row + 1, col);
	}
	if (fitsAt(items, item, to, col)) return placeCell(items, item.id, to, col, true);
	if (dy > 0) return insertRow(items, item.id, only ? row + 2 : row + 1, col);
	return insertRow(items, item.id, only ? row - 1 : row, col);
}

function placeOf<T extends BoardItemMeta>(items: readonly T[], id: string): string {
	const item = items.find((each) => each.id === id);
	return item ? placeWords(item) : '';
}

/**
 * The keyboard on a widget's tape: Space or Enter picks it up and drops it,
 * the arrows move it a column or a row, Home and End to the top and bottom,
 * Shift and the arrows resize it, and Escape puts it back where and how it
 * was.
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
			announcement: `${item.title} picked up. ${sentence(placeWords(item))}.`,
			committed: false
		};
	}
	if (!carried) return quiet;
	const item = items.find((each) => each.id === carried.id);
	if (!item) return { ...quiet, carried: null };
	const title = item.title;

	switch (action.type) {
		case 'move':
		case 'moveEdge': {
			let next: T[];
			let stuck: string;
			if (action.type === 'moveEdge') {
				const top = action.edge === 'start';
				next = insertRow(items, item.id, top ? 0 : lastRow(items) + 1, colOf(item));
				stuck = top ? 'Already at the top.' : 'Already at the bottom.';
			} else if (action.dx !== 0) {
				const col = colOf(item) + action.dx;
				const edgeWord = action.dx < 0 ? 'Already at the left edge.' : 'Already at the right edge.';
				if (col < 0 || col + spanOf(item) > DESKTOP_TRACKS)
					return { ...quiet, announcement: edgeWord };
				next = stepSideways(items, item, action.dx);
				stuck = edgeWord;
			} else {
				next = stepVertical(items, item, action.dy);
				stuck = action.dy < 0 ? 'Already at the top.' : 'Already at the bottom.';
			}
			if (sameLayout(next, items)) return { ...quiet, announcement: stuck };
			return {
				items: next,
				carried,
				announcement: `${sentence(placeOf(next, item.id))}.`,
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
				committed: !sameLayout(items, carried.origin)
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
			const list = moveToIndex(items, item.id, to);
			const at = list.findIndex((each) => each.id === item.id);
			return {
				items: list,
				changed: true,
				announcement: `${item.title} moved to ${at + 1} of ${items.length}.`
			};
		}
		case 'setWidth': {
			if (!item.allowedWidths.includes(action.width) || action.width === item.width) {
				return { items, changed: false, announcement: '' };
			}
			return {
				items: resizeTo(items, item.id, action.width, item.rows),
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
