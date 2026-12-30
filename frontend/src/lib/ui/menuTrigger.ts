// Right-click, Menu-key, Shift+F10, and touch long-press trigger action for point-mode ContextMenu.

export interface MenuPoint {
	x: number;
	y: number;
}

interface MenuTriggerParams {
	open: (at: MenuPoint) => void;
	close: () => void;
	/** False leaves the element's own right-click and press alone. */
	enabled?: boolean;
}

const LONG_PRESS_MS = 500;
const LONG_PRESS_SLOP_PX = 10;

/**
 * Opens a point menu from an element: a right-click, the Menu key,
 * Shift+F10, or a long press on a touch screen. A drag that starts
 * cancels a pending long press and closes the menu, so a draggable
 * element keeps its drag.
 */
export function menuTrigger(node: HTMLElement, params: MenuTriggerParams) {
	let { open, close, enabled = true } = params;
	let timer: ReturnType<typeof setTimeout> | null = null;
	let start: MenuPoint | null = null;
	let pressOpened = false;

	function setCallout() {
		if (enabled) node.style.setProperty('-webkit-touch-callout', 'none');
		else node.style.removeProperty('-webkit-touch-callout');
	}
	setCallout();

	function cancelTimer() {
		if (timer) clearTimeout(timer);
		timer = null;
	}

	function besideNode(): MenuPoint {
		const rect = node.getBoundingClientRect();
		return { x: rect.left, y: rect.bottom };
	}

	function onContextMenu(e: MouseEvent) {
		if (!enabled) return;
		e.preventDefault();
		if (pressOpened) return;
		cancelTimer();
		if (start) {
			pressOpened = true;
			open(start);
			return;
		}
		// a keyboard-made event has no pointer position
		const fromKeyboard = e.clientX === 0 && e.clientY === 0;
		open(fromKeyboard ? besideNode() : { x: e.clientX, y: e.clientY });
	}

	function onKeyDown(e: KeyboardEvent) {
		if (!enabled) return;
		if (e.key === 'ContextMenu' || (e.key === 'F10' && e.shiftKey)) {
			e.preventDefault();
			open(besideNode());
		}
	}

	function onPointerDown(e: PointerEvent) {
		pressOpened = false;
		cancelTimer();
		start = null;
		if (!enabled || e.pointerType !== 'touch') return;
		const at = { x: e.clientX, y: e.clientY };
		start = at;
		timer = setTimeout(() => {
			timer = null;
			pressOpened = true;
			open(at);
		}, LONG_PRESS_MS);
	}

	function onPointerMove(e: PointerEvent) {
		if (!timer || !start) return;
		if (Math.hypot(e.clientX - start.x, e.clientY - start.y) > LONG_PRESS_SLOP_PX) cancelTimer();
	}

	// the click that follows the release still needs pressOpened
	function onPointerEnd() {
		cancelTimer();
		start = null;
		setTimeout(() => (pressOpened = false), 0);
	}

	function onDragStart() {
		cancelTimer();
		close();
	}

	// the release after a long press would follow a link or press a button
	function onClick(e: MouseEvent) {
		if (!pressOpened) return;
		e.preventDefault();
		e.stopPropagation();
	}

	const listeners: Array<[string, EventListener, boolean?]> = [
		['contextmenu', onContextMenu as EventListener],
		['keydown', onKeyDown as EventListener],
		['pointerdown', onPointerDown as EventListener],
		['pointermove', onPointerMove as EventListener],
		['pointerup', onPointerEnd],
		['pointercancel', onPointerEnd],
		['dragstart', onDragStart],
		['click', onClick as EventListener, true]
	];
	for (const [ev, fn, cap] of listeners) node.addEventListener(ev, fn, cap);

	return {
		update(next: MenuTriggerParams) {
			({ open, close, enabled = true } = next);
			setCallout();
		},
		destroy() {
			cancelTimer();
			for (const [ev, fn, cap] of listeners) node.removeEventListener(ev, fn, cap);
		}
	};
}
