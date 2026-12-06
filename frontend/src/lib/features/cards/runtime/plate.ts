// Fixed-height plate geometry shared between CodeCardWidget (skeleton + host
// wrapper), CodeCardFrame, and dn.size updates. Matches `.dn-board` row gaps
// (`1.5rem` on phone, `2rem` from 768px) via `--dn-board-row-gap`.

import { TABLET_MIN_PX, type BoardLook, type BoardWidth } from '$lib/ui/board/layout';
import type { DnSize } from './protocol';

export const PLATE_ROW_UNIT_REM = 14;
export const MIN_PLATE_ROWS = 1;
export const MAX_PLATE_ROWS = 3;

export function clampPlateRows(rows: number | null | undefined): number {
	const value = typeof rows === 'number' && Number.isFinite(rows) ? Math.trunc(rows) : 1;
	return Math.min(Math.max(value, MIN_PLATE_ROWS), MAX_PLATE_ROWS);
}

/**
 * Deterministic fixed plate height CSS expression so a code card never shifts
 * surrounding widgets during boot or after data loads.
 */
export function plateHeightCss(rows: number | null | undefined): string {
	const count = clampPlateRows(rows);
	if (count === 1) return `${PLATE_ROW_UNIT_REM}rem`;
	return `calc(${count} * ${PLATE_ROW_UNIT_REM}rem + ${count - 1} * var(--dn-board-row-gap, 2rem))`;
}

export function buildDnSize(args: {
	width: BoardWidth;
	rows: number;
	look: BoardLook;
	rect: { width: number; height: number };
	viewportWidth?: number;
	/** Set by a proof drawing the phone board on a wider screen. */
	phone?: boolean;
}): DnSize {
	const viewport =
		args.viewportWidth ?? (typeof window !== 'undefined' ? window.innerWidth : TABLET_MIN_PX);
	return {
		width: args.width,
		rows: clampPlateRows(args.rows),
		look: args.look,
		w: Math.max(0, Math.round(args.rect.width)),
		h: Math.max(0, Math.round(args.rect.height)),
		phone: args.phone ?? viewport < TABLET_MIN_PX
	};
}
