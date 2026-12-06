// The proof's geometry: the plate a card gets on Home, in true pixels, on
// a ruler of the board it sits on. A desktop board of four tracks as wide
// as it is at 1440px, or a phone's two half tracks at 390px, with the
// board's own gaps and the 14rem row unit `plate.ts` holds Home to.
import {
	BOARD_WIDTHS,
	desktopSpan,
	resolveLook,
	type BoardLook,
	type BoardWidth
} from '$lib/ui/board/layout';
import { PLATE_ROW_UNIT_REM } from '../runtime/plate';

export type ProofTheme = 'dark' | 'light' | 'midnight';

/** What the strip chose: a desktop width or the phone, rows and a theme. */
export interface ProofView {
	width: BoardWidth;
	rows: number;
	phone: boolean;
	theme: ProofTheme;
}

/** The plate and the board around it, in CSS pixels at full size. */
export interface ProofBox {
	/** The board's width. */
	board: number;
	track: number;
	gap: number;
	w: number;
	h: number;
	look: BoardLook;
	/** Tracks drawn on the ruler. */
	tracks: number;
}

const REM = 16;
/** The desktop board at 1440px, the sidebar and the page's gutters taken off. */
export const DESKTOP_BOARD_PX = 1184;
const DESKTOP_GAP_PX = 28;
const DESKTOP_ROW_GAP_PX = 32;
/** A 390px phone with its 16px gutters. */
export const PHONE_BOARD_PX = 358;
const PHONE_GAP_PX = 12;
const PHONE_ROW_GAP_PX = 24;

export const PROOF_WIDTH_SHORT: Record<BoardWidth, string> = {
	quarter: '1/4',
	half: '1/2',
	three_quarter: '3/4',
	full: 'Full'
};

export function proofBox(view: Pick<ProofView, 'width' | 'rows' | 'phone'>): ProofBox {
	const rows = Math.min(Math.max(Math.trunc(view.rows) || 1, 1), 3);
	const row = PLATE_ROW_UNIT_REM * REM;
	if (view.phone) {
		const track = (PHONE_BOARD_PX - PHONE_GAP_PX) / 2;
		const paired = view.width === 'quarter';
		return {
			board: PHONE_BOARD_PX,
			track,
			gap: PHONE_GAP_PX,
			w: Math.round(paired ? track : PHONE_BOARD_PX),
			h: rows * row + (rows - 1) * PHONE_ROW_GAP_PX,
			look: resolveLook(paired ? 1 : 2, 'phone', paired),
			tracks: 2
		};
	}
	const track = (DESKTOP_BOARD_PX - 3 * DESKTOP_GAP_PX) / 4;
	const span = desktopSpan(view.width);
	return {
		board: DESKTOP_BOARD_PX,
		track,
		gap: DESKTOP_GAP_PX,
		w: Math.round(span * track + (span - 1) * DESKTOP_GAP_PX),
		h: rows * row + (rows - 1) * DESKTOP_ROW_GAP_PX,
		look: resolveLook(span, 'desktop', false),
		tracks: 4
	};
}

/** The theme the page shows now, which a proof opens in. */
export function themeOfPage(): ProofTheme {
	if (typeof document === 'undefined') return 'dark';
	const name = document.documentElement.getAttribute('data-theme');
	return name === 'light' || name === 'midnight' ? name : 'dark';
}

/** "PROOF · 1/2 · 1 ROW · 64%". */
export function proofReadout(view: ProofView, scale: number): string {
	const where = view.phone
		? `PHONE ${view.width === 'quarter' ? '1/2' : 'FULL'}`
		: PROOF_WIDTH_SHORT[view.width].toUpperCase();
	const rows = `${view.rows} ${view.rows === 1 ? 'ROW' : 'ROWS'}`;
	return ['PROOF', where, rows, `${Math.round(scale * 100)}%`].join(' · ');
}

/** The view a card opens at: its first size and row count, kept inside what it offers. */
export function fitView(
	view: ProofView,
	sizes: readonly BoardWidth[] | undefined,
	rows: readonly number[] | undefined
): ProofView {
	const widths = sizes && sizes.length > 0 ? sizes : BOARD_WIDTHS;
	const counts = rows && rows.length > 0 ? rows : [1];
	return {
		...view,
		width: widths.includes(view.width) ? view.width : (widths[0] ?? 'half'),
		rows: counts.includes(view.rows) ? view.rows : (counts[0] ?? 1)
	};
}

/** "This card leaves out 1/4", for a width it does not offer. */
export function leavesOut(width: BoardWidth): string {
	return `This card leaves out ${PROOF_WIDTH_SHORT[width]}`;
}

/** "This card offers 1-2 rows", for a row count it leaves out. */
export function rowsOffered(rows: readonly number[]): string {
	const sorted = [...rows].sort((a, b) => a - b);
	const low = sorted[0] ?? 1;
	const high = sorted[sorted.length - 1] ?? low;
	if (low === high) return `This card offers ${low} ${low === 1 ? 'row' : 'rows'}`;
	return `This card offers ${low}-${high} rows`;
}
