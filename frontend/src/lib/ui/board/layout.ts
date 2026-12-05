// The board's layout rules, with no Svelte and no DOM in them: the widths a
// widget may take, the tracks each screen has, the ordered snap-flow packing
// and the look each widget gets from the space it ends up with. `Board` and
// its editor read these; so do the specs, in milliseconds.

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
}

/** What a board hands the snippet that draws one widget. */
export interface BoardWidgetContext<T extends BoardItemMeta> {
	item: T;
	look: BoardLook;
	/** Covers per row for a shelf in this widget, from the board's width. */
	perRow: number;
	fillsRow: boolean;
	arranging: boolean;
}

/** One widget as the packing placed it. */
export interface PackedItem<T extends BoardItemMeta = BoardItemMeta> {
	item: T;
	/** Its place in the packed list, from 0. */
	index: number;
	/** The tracks its stored width takes on this screen. */
	span: number;
	/** The tracks it takes after a short row's last widget fills what it may. */
	effectiveSpan: number;
	/** It is the last of a short row and runs wider than its stored width. */
	fillsRow: boolean;
	/** A quarter sharing a phone row with another quarter. */
	paired: boolean;
	/** The board row it sits on, from 0. */
	row: number;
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
 * The widest a widget may run on this screen: the span of its widest allowed
 * width. On a phone every widget may take the full width (the medium look),
 * so a lone quarter always fills its row there.
 */
export function maxAllowedSpan(
	item: Pick<BoardItemMeta, 'width' | 'allowedWidths'>,
	breakpoint: BoardBreakpoint
): number {
	if (breakpoint === 'phone') return tracksFor('phone');
	let widest = spanFor(item.width, breakpoint);
	for (const width of item.allowedWidths) widest = Math.max(widest, spanFor(width, breakpoint));
	return widest;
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

/**
 * Packs widgets in list order, left to right, never reordering for fit. A
 * widget that does not fit in what is left of a row starts the next one, and
 * a short row's last widget runs on to fill what is left, as far as its
 * widest allowed width goes; its stored width stays as it was. In view mode
 * a widget that cannot show is left out first, so it leaves no hole; while
 * arranging it keeps its slot.
 */
export function packBoard<T extends BoardItemMeta>(
	items: readonly T[],
	breakpoint: BoardBreakpoint,
	arranging: boolean
): PackedItem<T>[] {
	const tracks = tracksFor(breakpoint);
	const packed: PackedItem<T>[] = [];
	let used = 0;
	let row = 0;
	let rowStart = 0;

	const endRow = () => {
		if (packed.length === rowStart) return;
		if (used < tracks) {
			const last = packed[packed.length - 1];
			const grown = Math.min(last.span + (tracks - used), maxAllowedSpan(last.item, breakpoint));
			if (grown > last.effectiveSpan) {
				last.effectiveSpan = grown;
				last.fillsRow = true;
			}
		}
		if (breakpoint === 'phone' && packed.length - rowStart === 2) {
			packed[rowStart].paired = true;
			packed[rowStart + 1].paired = true;
		}
		used = 0;
		row += 1;
		rowStart = packed.length;
	};

	for (const item of items) {
		if (!arranging && !item.available) continue;
		const span = Math.min(spanFor(item.width, breakpoint), tracks);
		if (used + span > tracks) endRow();
		packed.push({
			item,
			index: packed.length,
			span,
			effectiveSpan: span,
			fillsRow: false,
			paired: false,
			row,
			look: 'full'
		});
		used += span;
		if (used === tracks) endRow();
	}
	endRow();

	for (const entry of packed) {
		entry.look = resolveLook(entry.effectiveSpan, breakpoint, entry.paired);
	}
	return packed;
}
