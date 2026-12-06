// How a Studio card lays out at one size: which blocks show there, which
// bands keep their columns, and which blocks do not fit the plate. A plate
// is a fixed height, so content that runs past it is overset, the print
// word: whole blocks drop from the end of each column and the card says
// how many.
import type { BoardLook, BoardWidth } from '$lib/ui/board/layout';
import {
	BREAKPOINT_SHORT,
	RATIO_COLUMNS,
	RATIO_TRACKS,
	type VisualBandRatio,
	type VisualBlock,
	type VisualBreakpoint,
	type VisualCardDefinition
} from './document';

/** Space between blocks in a column, between columns and between bands, in px. */
export const BLOCK_GAP = 8;
export const COLUMN_GAP = 16;
export const BAND_GAP = 12;
/** Vertical padding (top + bottom) of `.dn-vc__col.is-guide` while edited, in px. */
export const COL_GUIDE_PAD = 8;
/** An empty band's height while it is edited, so it can take a block. */
export const EMPTY_BAND = 44;

export function breakpointOf(width: BoardWidth, phone: boolean): VisualBreakpoint {
	return phone ? 'phone' : width;
}

/** Three columns stack below the wide look; two stack at narrow. */
export function bandStacks(columns: number, look: BoardLook): boolean {
	if (columns >= 3) return look === 'narrow' || look === 'medium';
	if (columns === 2) return look === 'narrow';
	return false;
}

/** A block with no Show at list shows everywhere. */
export function shownAt(block: Pick<VisualBlock, 'show_at'>, at: VisualBreakpoint): boolean {
	const list = block.show_at ?? [];
	return list.length === 0 || list.includes(at);
}

/** A block as laid out, with where it sits in the document. */
export interface LaidBlock {
	block: VisualBlock;
	column: number;
	index: number;
}

export interface LaidBand {
	id: string;
	band: number;
	ratio: VisualBandRatio;
	/** The grid tracks: one when stacked. */
	tracks: string;
	stacked: boolean;
	/** The columns drawn: one holding them all when stacked. */
	columns: LaidBlock[][];
	/** True when no block of the band shows at this size. */
	empty: boolean;
}

/** The card at one size: shown blocks only, bands stacked where they collapse. */
export function layOut(
	def: VisualCardDefinition,
	look: BoardLook,
	at: VisualBreakpoint
): LaidBand[] {
	return def.bands.map((band, b) => {
		const count = RATIO_COLUMNS[band.ratio];
		const stacked = bandStacks(count, look);
		const columns = band.columns.map((column, c) =>
			column.blocks
				.map((block, index) => ({ block, column: c, index }))
				.filter((laid) => shownAt(laid.block, at))
		);
		return {
			id: band.id,
			band: b,
			ratio: band.ratio,
			tracks: stacked ? RATIO_TRACKS['1'] : RATIO_TRACKS[band.ratio],
			stacked,
			columns: stacked ? [columns.flat()] : columns,
			empty: columns.every((column) => column.length === 0)
		};
	});
}

/** Grid tracks when some columns of a band are omitted in live mode. */
export function tracksForColumns(
	visibleCount: number,
	originalCount: number,
	originalTracks: string
): string {
	if (visibleCount >= originalCount) return originalTracks;
	if (visibleCount <= 1) return RATIO_TRACKS['1'];
	if (visibleCount === 2) return 'repeat(2, minmax(0, 1fr))';
	return originalTracks;
}

/** Original column width CSS expression so an overset column keeps measuring at its real width. */
export function columnWidthCss(band: Pick<LaidBand, 'ratio' | 'stacked'>, drawn: number): string {
	if (band.stacked) return '100%';
	switch (band.ratio) {
		case '1:1':
			return 'calc((100% - var(--dn-vc-column-gap)) / 2)';
		case '2:1':
			return drawn === 0
				? 'calc((100% - var(--dn-vc-column-gap)) * 2 / 3)'
				: 'calc((100% - var(--dn-vc-column-gap)) / 3)';
		case '1:2':
			return drawn === 0
				? 'calc((100% - var(--dn-vc-column-gap)) / 3)'
				: 'calc((100% - var(--dn-vc-column-gap)) * 2 / 3)';
		case '1:1:1':
			return 'calc((100% - 2 * var(--dn-vc-column-gap)) / 3)';
		default:
			return '100%';
	}
}

/**
 * Progressive row-fitting geometry for a Shelf block (list or cover grid),
 * tracked independently of its trimmed DOM height so clipping never oscillates.
 */
export interface FlexBlockMetrics {
	/** Total items the Shelf's source holds. */
	itemCount: number;
	/** Fallback height of one row of items, in px. */
	rowHeight: number;
	/** Measured per-row heights in list mode, so wrapped 2-line rows fit cleanly. */
	rowHeights?: readonly number[];
	/** Vertical gap between rows, in px. */
	rowGap: number;
	/** Items per visual row (1 for list mode, >= 1 for covers grid). */
	perRow?: number;
}

export interface MeasuredBlock {
	id: string;
	height: number;
	/** Present for Shelf blocks with items so they fit row-by-row instead of hiding whole. */
	flex?: FlexBlockMetrics;
}

/** A laid card's measured heights: each band's columns of blocks, in order. */
export interface MeasuredBand {
	/** A floor for the band, such as an empty band's guide while editing. */
	min?: number;
	/** Extra vertical padding inside each column (e.g. Studio guide padding). */
	pad?: number;
	columns: MeasuredBlock[][];
}

export interface CardFit {
	/** Blocks hidden whole because they did not fit. */
	hidden: Set<string>;
	/** Max items to render for each progressive Shelf block that was trimmed. */
	shelfLimits: Map<string, number>;
	/** Total items clipped across progressive Shelf blocks that still showed at least one row. */
	clipped: number;
}

/**
 * Fits a card's measured bands into a plate `room` px tall. Bands take room in
 * order, each as tall as its tallest column. Progressive Shelf blocks (`flex`)
 * trim cleanly to whole rows when at least one row fits, instead of disappearing
 * whole; any block after a trimmed or hidden block in the same column is hidden,
 * and every band after a cut is hidden.
 */
export function fitCardBlocks(bands: readonly MeasuredBand[], room: number): CardFit {
	const hidden = new Set<string>();
	const shelfLimits = new Map<string, number>();
	let clipped = 0;
	let left = room;
	let placed = false;

	for (const band of bands) {
		const ids = band.columns.flat();
		if (ids.length === 0 && !band.min) continue;
		const space = left - (placed ? BAND_GAP : 0);
		if (space <= 0) {
			for (const block of ids) hidden.add(block.id);
			left = 0;
			continue;
		}
		const pad = band.pad ?? 0;
		const colSpace = Math.max(0, space - pad);
		let tallest = 0;
		let cut = false;

		for (const column of band.columns) {
			let used = 0;
			let fits = true;
			for (const block of column) {
				const gap = used > 0 ? BLOCK_GAP : 0;
				const remaining = colSpace - used - gap;
				const flex = block.flex;

				if (fits && flex && flex.itemCount > 0 && flex.rowHeight > 0) {
					const perRow = Math.max(1, flex.perRow ?? 1);
					let fitRows = 0;
					let usedHeight = 0;
					if (perRow === 1 && flex.rowHeights && flex.rowHeights.length > 0) {
						for (let i = 0; i < flex.itemCount; i++) {
							const rowH = flex.rowHeights[i] ?? flex.rowHeight;
							const nextH = usedHeight + (fitRows > 0 ? flex.rowGap : 0) + rowH;
							if (nextH <= remaining) {
								usedHeight = nextH;
								fitRows += 1;
							} else {
								break;
							}
						}
					} else {
						const totalRows = Math.ceil(flex.itemCount / perRow);
						const rowStep = flex.rowHeight + flex.rowGap;
						fitRows =
							remaining >= flex.rowHeight
								? Math.min(totalRows, Math.floor((remaining + flex.rowGap) / rowStep))
								: 0;
						usedHeight = fitRows > 0 ? fitRows * flex.rowHeight + (fitRows - 1) * flex.rowGap : 0;
					}
					if (fitRows >= 1) {
						const maxItems = Math.min(flex.itemCount, fitRows * perRow);
						const clippedHere = maxItems < flex.itemCount;
						const blockUsed = clippedHere ? usedHeight : Math.max(usedHeight, block.height);
						used += gap + blockUsed;
						if (clippedHere) {
							shelfLimits.set(block.id, maxItems);
							clipped += flex.itemCount - maxItems;
							fits = false;
							cut = true;
						}
					} else {
						fits = false;
						cut = true;
						hidden.add(block.id);
					}
					continue;
				}

				const next = used + gap + block.height;
				if (fits && next <= colSpace) {
					used = next;
				} else {
					fits = false;
					cut = true;
					hidden.add(block.id);
				}
			}
			tallest = Math.max(tallest, used);
		}

		const bandHeight = Math.max(band.min ?? 0, tallest > 0 ? tallest + pad : 0);
		if (cut) {
			left = 0;
		} else if (bandHeight > 0) {
			left = space - bandHeight;
			placed = true;
		}
	}

	return { hidden, shelfLimits, clipped };
}

/**
 * The blocks that do not fit a plate `room` px tall. Bands take the room in
 * order, each as tall as its tallest column; a band that runs past what is
 * left drops whole blocks from the end of each column until it fits, and
 * every band after it is hidden.
 */
export function oversetBlocks(bands: readonly MeasuredBand[], room: number): Set<string> {
	return fitCardBlocks(bands, room).hidden;
}

/** "2 blocks hidden at 1/4", "1 block hidden on a phone". */
export function hiddenLine(count: number, at: VisualBreakpoint): string {
	const where = at === 'phone' ? 'on a phone' : `at ${BREAKPOINT_SHORT[at]}`;
	return `${count} ${count === 1 ? 'block' : 'blocks'} hidden ${where}`;
}

/** No blocks hidden, before a plate is measured. */
export const NONE_HIDDEN: ReadonlySet<string> = new Set();
