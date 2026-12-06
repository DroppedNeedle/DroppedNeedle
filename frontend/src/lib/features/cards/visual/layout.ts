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
	type VisualBlock,
	type VisualBreakpoint,
	type VisualCardDefinition
} from './document';

/** Space between blocks in a column, between columns and between bands, in px. */
export const BLOCK_GAP = 8;
export const COLUMN_GAP = 16;
export const BAND_GAP = 12;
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
			tracks: stacked ? RATIO_TRACKS['1'] : RATIO_TRACKS[band.ratio],
			stacked,
			columns: stacked ? [columns.flat()] : columns,
			empty: columns.every((column) => column.length === 0)
		};
	});
}

/** A laid card's measured heights: each band's columns of blocks, in order. */
export interface MeasuredBand {
	/** A floor for the band, such as an empty band's guide while editing. */
	min?: number;
	columns: { id: string; height: number }[][];
}

/**
 * The blocks that do not fit a plate `room` px tall. Bands take the room in
 * order, each as tall as its tallest column; a band that runs past what is
 * left drops whole blocks from the end of each column until it fits, and
 * every band after it is hidden.
 */
export function oversetBlocks(bands: readonly MeasuredBand[], room: number): Set<string> {
	const hidden = new Set<string>();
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
		let tallest = band.min ?? 0;
		let cut = false;
		for (const column of band.columns) {
			let used = 0;
			let fits = true;
			for (const block of column) {
				const next = used + (used > 0 ? BLOCK_GAP : 0) + block.height;
				if (fits && next <= space) {
					used = next;
				} else {
					fits = false;
					cut = true;
					hidden.add(block.id);
				}
			}
			tallest = Math.max(tallest, used);
		}
		if (cut) left = 0;
		else if (tallest > 0) {
			left = space - tallest;
			placed = true;
		}
	}
	return hidden;
}

/** "2 blocks hidden at 1/4", "1 block hidden on a phone". */
export function hiddenLine(count: number, at: VisualBreakpoint): string {
	const where = at === 'phone' ? 'on a phone' : `at ${BREAKPOINT_SHORT[at]}`;
	return `${count} ${count === 1 ? 'block' : 'blocks'} hidden ${where}`;
}

/** No blocks hidden, before a plate is measured. */
export const NONE_HIDDEN: ReadonlySet<string> = new Set();
