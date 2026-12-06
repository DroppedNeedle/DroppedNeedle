// What a card needs while it is edited on the Studio's plate: which block
// is selected or picked up, and where a drag would drop.
import type { BlockPlace, VisualBlock } from './document';

export interface VisualEditor {
	readonly selected: string | null;
	/** The block picked up from the keyboard. */
	readonly lifted: string | null;
	/** Where a drag would drop: the insert bar's place. */
	readonly insert: BlockPlace | null;
	select(id: string): void;
	keydown(event: KeyboardEvent, id: string): void;
	dragover(event: DragEvent, place: BlockPlace): void;
	drop(event: DragEvent, place: BlockPlace): void;
	dragleave(): void;
	/** A block's name on its button: "Headline: Kind of Blue". */
	name(block: VisualBlock): string;
}

export const samePlace = (a: BlockPlace | null, b: BlockPlace | null) =>
	Boolean(a && b && a.band === b.band && a.column === b.column && a.index === b.index);
