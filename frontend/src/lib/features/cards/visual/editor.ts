// What a card needs while it is edited on the Studio's plate: which block
// is selected, lifted from the keyboard, or being dragged with a pointer,
// and where a drop would land (inside a column, splitting a band side by
// side, or starting a new band below).
import type { BlockPlace, VisualBlock } from './document';

export type StudioDropTarget =
	| { kind: 'place'; place: BlockPlace }
	| { kind: 'split'; band: number; side: 'left' | 'right' }
	| { kind: 'new-band' };

export interface VisualEditor {
	readonly selected: string | null;
	/** The block picked up from the keyboard. */
	readonly lifted: string | null;
	/** The block currently being dragged with a pointer. */
	readonly dragging: string | null;
	/** True on desktop where blocks can be dragged directly on the plate. */
	readonly draggable: boolean;
	/** Whether the card can still accept a new band on drop. */
	readonly canAddBand: boolean;
	/** Where a pointer drag would drop. */
	readonly dropTarget: StudioDropTarget | null;
	select(id: string): void;
	/** Optional double-click open hook (used to open the mini Code Studio for custom blocks). */
	onopen?: (id: string) => void;
	keydown(event: KeyboardEvent, id: string): void;
	pointerdown(event: PointerEvent, id: string): void;
	/** A block's name on its button: "Headline: Kind of Blue". */
	name(block: VisualBlock): string;
}

export const samePlace = (a: BlockPlace | null, b: BlockPlace | null) =>
	Boolean(a && b && a.band === b.band && a.column === b.column && a.index === b.index);

export function sameDropTarget(a: StudioDropTarget | null, b: StudioDropTarget | null): boolean {
	if (!a || !b) return a === b;
	if (a.kind !== b.kind) return false;
	if (a.kind === 'new-band') return true;
	if (a.kind === 'split' && b.kind === 'split') {
		return a.band === b.band && a.side === b.side;
	}
	if (a.kind === 'place' && b.kind === 'place') {
		return samePlace(a.place, b.place);
	}
	return false;
}
