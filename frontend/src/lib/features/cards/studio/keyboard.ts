// The keys a block on the Studio's plate answers, as on the Home board's
// arrange mode: Space picks it up, the arrows move it, Enter drops it and
// Escape puts it back where it was.

export interface BlockKeyTarget {
	readonly lifted: string | null;
	select(id: string): void;
	lift(id: string): void;
	drop(): void;
	cancel(): void;
	move(id: string, step: -1 | 1): boolean;
	moveAcross(id: string, step: -1 | 1): boolean;
}

/** Acts on one key pressed on a block; true when the key was the Studio's. */
export function blockKey(event: KeyboardEvent, id: string, target: BlockKeyTarget): boolean {
	const held = target.lifted === id;
	switch (event.key) {
		case ' ':
		case 'Spacebar':
			if (held) target.drop();
			else target.lift(id);
			return true;
		case 'Enter':
			if (held) target.drop();
			else target.select(id);
			return true;
		case 'Escape':
			if (!held) return false;
			target.cancel();
			return true;
		case 'ArrowUp':
		case 'ArrowDown':
			if (!held) return false;
			target.move(id, event.key === 'ArrowUp' ? -1 : 1);
			return true;
		case 'ArrowLeft':
		case 'ArrowRight':
			if (!held) return false;
			target.moveAcross(id, event.key === 'ArrowLeft' ? -1 : 1);
			return true;
		default:
			return false;
	}
}
