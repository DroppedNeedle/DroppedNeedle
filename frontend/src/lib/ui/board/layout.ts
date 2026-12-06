// The board's layout rules, with no Svelte and no DOM in them: the widths a
// widget may take, the tracks each screen has, where each widget sits on the
// desktop's four tracks and how that reads on a tablet and a phone, and the
// look each widget gets from the space it has. `Board` and its editor read
// these; so do the specs, in milliseconds.

/** A widget's stored width, kept as its desktop width. */
export type BoardWidth = 'quarter' | 'half' | 'three_quarter' | 'full';

/** What a widget's content does with the space it has. */
export type BoardLook = 'narrow' | 'medium' | 'wide' | 'full';

/** Desktop is 1280px and up, tablet 768 to 1279px, phone under 768px. */
export type BoardBreakpoint = 'desktop' | 'tablet' | 'phone';

export const BOARD_WIDTHS: readonly BoardWidth[] = ['quarter', 'half', 'three_quarter', 'full'];

/** The viewport widths where the board gains tracks, the same as board.css. */
export const DESKTOP_MIN_PX = 1280;
export const TABLET_MIN_PX = 768;

/** Tracks across a desktop board, the grid a widget's `col` is counted on. */
export const DESKTOP_TRACKS = 4;
/** The deepest desktop row a widget may be placed on, as the server checks. */
export const MAX_ROW = 200;

/** What the board needs to know about one widget. */
export interface BoardItemMeta {
	id: string;
	/** The widget's name, on its tape and in what the board announces. */
	title: string;
	width: BoardWidth;
	rows: number;
	/** The widths it may take, narrowest first; `width` is one of them. */
	allowedWidths: readonly BoardWidth[];
	minRows: number;
	maxRows: number;
	/**
	 * Whether it can show now. One that cannot (a service not linked, a role
	 * that cannot see it, Now playing while nobody plays) takes no space in
	 * view mode and keeps its slot while arranging.
	 */
	available: boolean;
	/** Why it cannot show, on its slot while arranging. */
	unavailableReason?: string;
	/** Where that is put right, as a built in-app address. */
	unavailableFix?: { label: string; href: string };
	/** A widget the person made, which shows an Edit button while arranging. */
	editableCustom?: boolean;
	/** A short word for its kind on its tape while arranging, such as "Code card". */
	tapeTag?: string;
	/** A note pinned under its tape while arranging, such as "3 errors - Console". */
	tapeNote?: string;
	/** The desktop track it starts on, 0 to 3, set with `row`; unset flows it in list order. */
	col?: number | null;
	/** The desktop row it sits on, from 0, set with `col`. */
	row?: number | null;
}

/** What placing needs to know about a widget. */
export interface Placeable {
	width: BoardWidth;
	col?: number | null;
	row?: number | null;
}

/** What a board hands the snippet that draws one widget. */
export interface BoardWidgetContext<T extends BoardItemMeta> {
	item: T;
	look: BoardLook;
	/** Covers per row for a shelf in this widget, from the board's width. */
	perRow: number;
	arranging: boolean;
}

/** One widget where this screen puts it. */
export interface PackedItem<T extends BoardItemMeta = BoardItemMeta> {
	item: T;
	/** Its place in reading order, from 0. */
	index: number;
	/** The tracks it takes on this screen. */
	span: number;
	/** The grid track it starts on, from 0. */
	col: number;
	/** The grid row it sits on on this screen, from 0. */
	displayRow: number;
	/** A quarter sharing a phone row with another quarter. */
	paired: boolean;
	look: BoardLook;
}

const SPANS: Record<BoardBreakpoint, Record<BoardWidth, number>> = {
	desktop: { quarter: 1, half: 2, three_quarter: 3, full: 4 },
	tablet: { quarter: 1, half: 1, three_quarter: 2, full: 2 },
	phone: { quarter: 1, half: 2, three_quarter: 2, full: 2 }
};

export function breakpointFor(viewportPx: number): BoardBreakpoint {
	if (viewportPx >= DESKTOP_MIN_PX) return 'desktop';
	if (viewportPx >= TABLET_MIN_PX) return 'tablet';
	return 'phone';
}

/** Four tracks on a desktop; two on a tablet; two half-tracks on a phone. */
export function tracksFor(breakpoint: BoardBreakpoint): number {
	return breakpoint === 'desktop' ? 4 : 2;
}

export function spanFor(width: BoardWidth, breakpoint: BoardBreakpoint): number {
	return SPANS[breakpoint][width];
}

/**
 * The look for the space a widget ends up with. A phone never hands a
 * full-width widget the narrow look a desktop quarter gets: only a paired
 * quarter is narrow there.
 */
export function resolveLook(
	effectiveSpan: number,
	breakpoint: BoardBreakpoint,
	pairedQuarterOnPhone: boolean
): BoardLook {
	if (breakpoint === 'phone') return pairedQuarterOnPhone ? 'narrow' : 'medium';
	if (breakpoint === 'tablet') return effectiveSpan <= 1 ? 'medium' : 'full';
	if (effectiveSpan <= 1) return 'narrow';
	if (effectiveSpan === 2) return 'medium';
	if (effectiveSpan === 3) return 'wide';
	return 'full';
}

/** Covers across the whole board: one per 8.5rem, three to seven. */
export function coversAcross(boardWidthPx: number, remPx: number): number {
	return Math.min(7, Math.max(3, Math.floor(boardWidthPx / (8.5 * remPx))));
}

/** A widget's share of the covers across the board, by the tracks it spans. */
export function perRowFor(across: number, effectiveSpan: number, tracks: number): number {
	return Math.max(1, Math.round((across * effectiveSpan) / tracks));
}

/** The tracks a width takes on the desktop. */
export function desktopSpan(width: BoardWidth): number {
	return SPANS.desktop[width];
}

/** Reading order: top to bottom, then left to right. */
export function byPlace<T extends Placeable>(a: T, b: T): number {
	return (a.row ?? 0) - (b.row ?? 0) || (a.col ?? 0) - (b.col ?? 0);
}

/** The desktop tracks taken on each row. */
export class Occupancy {
	#rows = new Map<number, boolean[]>();

	free(row: number, col: number, span: number): boolean {
		const used = this.#rows.get(row);
		if (!used) return true;
		for (let track = col; track < col + span; track += 1) if (used[track]) return false;
		return true;
	}

	take(row: number, col: number, span: number) {
		let used = this.#rows.get(row);
		if (!used) {
			used = new Array<boolean>(DESKTOP_TRACKS).fill(false);
			this.#rows.set(row, used);
		}
		for (let track = col; track < col + span; track += 1) used[track] = true;
	}
}

function standsAt(item: Placeable): boolean {
	const { col, row } = item;
	return (
		Number.isInteger(col) &&
		Number.isInteger(row) &&
		(col as number) >= 0 &&
		(col as number) + desktopSpan(item.width) <= DESKTOP_TRACKS &&
		(row as number) >= 0 &&
		(row as number) <= MAX_ROW
	);
}

/**
 * Every widget with its desktop place, in reading order. A widget keeps the
 * cell it was put in; one with no place (a layout saved before places
 * existed, or a widget added since) takes the first free cell after the
 * widget before it in the list, as does one whose place another widget
 * already holds.
 */
export function placeGrid<T extends Placeable>(items: readonly T[]): T[] {
	const grid = new Occupancy();
	const kept = items.map((item) => {
		if (!standsAt(item)) return false;
		const span = desktopSpan(item.width);
		if (!grid.free(item.row as number, item.col as number, span)) return false;
		grid.take(item.row as number, item.col as number, span);
		return true;
	});
	let row = 0;
	let col = 0;
	const placed = items.map((item, i) => {
		const span = desktopSpan(item.width);
		if (kept[i]) {
			row = item.row as number;
			col = (item.col as number) + span;
			return item;
		}
		for (;;) {
			if (col + span > DESKTOP_TRACKS) {
				row += 1;
				col = 0;
			}
			if (grid.free(row, col, span)) break;
			col += 1;
		}
		grid.take(row, col, span);
		const at = { ...item, col, row };
		col += span;
		return at;
	});
	return placed.sort(byPlace);
}

/** Closes up rows no widget is on, keeping every widget's column and order. */
export function compactRows<T extends Placeable>(items: readonly T[]): T[] {
	const rows = [...new Set(items.map((item) => item.row ?? 0))].sort((a, b) => a - b);
	const dense = new Map(rows.map((row, i) => [row, i]));
	return items.map((item) => {
		const row = dense.get(item.row ?? 0) ?? 0;
		return row === item.row ? item : { ...item, row };
	});
}

// The tracks to the right of a widget it may run into in view mode: only
// ones held by a widget that cannot show, as far as its widest allowed
// width; a free track (a gap someone left) or a shown widget stops it.
function grownSpan<T extends BoardItemMeta>(item: T, placed: readonly T[]): number {
	const widest = Math.max(...item.allowedWidths.map(desktopSpan), desktopSpan(item.width));
	let span = desktopSpan(item.width);
	for (let track = (item.col ?? 0) + span; track < DESKTOP_TRACKS && span < widest; track += 1) {
		const holder = placed.find(
			(each) =>
				each.row === item.row &&
				(each.col ?? 0) <= track &&
				track < (each.col ?? 0) + desktopSpan(each.width)
		);
		if (!holder || holder.available) break;
		span += 1;
	}
	return span;
}

function packDesktop<T extends BoardItemMeta>(placed: T[], arranging: boolean): PackedItem<T>[] {
	if (arranging) {
		return placed.map((item, index) => {
			const span = desktopSpan(item.width);
			return {
				item,
				index,
				span,
				col: item.col ?? 0,
				displayRow: item.row ?? 0,
				paired: false,
				look: resolveLook(span, 'desktop', false)
			};
		});
	}
	// In view mode a widget that cannot show takes no space: a row of only
	// those closes up, and a shown widget beside one runs into its tracks.
	// A free track beside a widget stays free.
	const shown = placed.filter((item) => item.available);
	const rows = compactRows(shown);
	return shown.map((item, index) => {
		const span = grownSpan(item, placed);
		return {
			item,
			index,
			span,
			col: item.col ?? 0,
			displayRow: rows[index].row ?? 0,
			paired: false,
			look: resolveLook(span, 'desktop', false)
		};
	});
}

// Two tracks: each desktop row starts a tablet row, and a quarter or half
// on the right half of the desktop keeps to the right track on that first
// tablet row; what runs over starts the next row from the left.
function packTablet<T extends BoardItemMeta>(shown: T[]): PackedItem<T>[] {
	let displayRow = -1;
	let desktopRow: number | null = null;
	let next = 0;
	let first = true;
	const newRow = () => {
		displayRow += 1;
		next = 0;
	};
	return shown.map((item, index) => {
		const span = spanFor(item.width, 'tablet');
		if (item.row !== desktopRow) {
			desktopRow = item.row ?? 0;
			first = true;
			newRow();
		}
		if (next + span > 2) {
			first = false;
			newRow();
		}
		const wants = first && span === 1 && (item.col ?? 0) >= 2 ? 1 : 0;
		const col = Math.max(wants, next);
		next = col + span;
		return {
			item,
			index,
			span,
			col,
			displayRow,
			paired: false,
			look: resolveLook(span, 'tablet', false)
		};
	});
}

// Two half-tracks: quarters side by side on one desktop row pair up, and
// every other widget takes the whole width.
function packPhone<T extends BoardItemMeta>(shown: T[]): PackedItem<T>[] {
	const packed: PackedItem<T>[] = [];
	let displayRow = 0;
	for (let index = 0; index < shown.length; index += 1) {
		const item = shown[index];
		const mate = shown[index + 1];
		if (item.width === 'quarter' && mate?.width === 'quarter' && mate.row === item.row) {
			for (const [col, each] of [item, mate].entries()) {
				packed.push({
					item: each,
					index: index + col,
					span: 1,
					col,
					displayRow,
					paired: true,
					look: resolveLook(1, 'phone', true)
				});
			}
			index += 1;
		} else {
			packed.push({
				item,
				index,
				span: 2,
				col: 0,
				displayRow,
				paired: false,
				look: resolveLook(2, 'phone', false)
			});
		}
		displayRow += 1;
	}
	return packed;
}

/**
 * Where each widget sits on this screen, in reading order. On a desktop a
 * widget sits at its own column and row with any gap beside it kept (in
 * view mode it runs into tracks held only by widgets that cannot show); a
 * tablet and a phone read the desktop's rows top to bottom, left to right.
 * In view mode a widget that cannot show is left out first, so it leaves no
 * hole, and a row with nothing to show closes up; while arranging every
 * widget keeps its slot and every row its place.
 */
export function packBoard<T extends BoardItemMeta>(
	items: readonly T[],
	breakpoint: BoardBreakpoint,
	arranging: boolean
): PackedItem<T>[] {
	const placed = placeGrid(items);
	if (breakpoint === 'desktop') return packDesktop(placed, arranging);
	const shown = arranging ? placed : placed.filter((item) => item.available);
	if (breakpoint === 'tablet') return packTablet(shown);
	return packPhone(shown);
}
