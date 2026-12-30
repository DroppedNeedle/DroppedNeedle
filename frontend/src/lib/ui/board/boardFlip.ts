import {
	EASE_IN,
	EASE_OVERSHOOT,
	EASE_SPRING,
	MOTION_MS,
	type DropGeometry,
	type DropTarget,
	type RowBand
} from './boardEngine';
import { DESKTOP_TRACKS, desktopSpan, type BoardItemMeta } from './layout';

export const FLIP_ANIMATION_ID = 'dn-board-flip';

export function capturePointer(target: HTMLElement, pointerId: number): boolean {
	try {
		target.setPointerCapture(pointerId);
		return true;
	} catch {
		// the pointer already went up or away: there is nothing to carry
		return false;
	}
}

export function measureSlots(slotEls: ReadonlyMap<string, HTMLElement>): Map<string, DOMRect> {
	const rects = new Map<string, DOMRect>();
	for (const [id, el] of slotEls) rects.set(id, el.getBoundingClientRect());
	return rects;
}

export function cancelFlip(el: HTMLElement): void {
	for (const animation of el.getAnimations()) {
		if (animation.id === FLIP_ANIMATION_ID) animation.cancel();
	}
}

export function flipFrom(
	slotEls: ReadonlyMap<string, HTMLElement>,
	before: ReadonlyMap<string, DOMRect>,
	excludeId: string | null
): void {
	const slots = [...slotEls].filter(([id]) => id !== excludeId);
	for (const [, el] of slots) cancelFlip(el);
	const moves: [HTMLElement, number, number][] = [];
	for (const [id, el] of slots) {
		const was = before.get(id);
		if (!was) continue;
		const now = el.getBoundingClientRect();
		const dx = was.left - now.left;
		const dy = was.top - now.top;
		if (Math.abs(dx) >= 1 || Math.abs(dy) >= 1) moves.push([el, dx, dy]);
	}
	for (const [el, dx, dy] of moves) {
		const animation = el.animate(
			[{ transform: `translate3d(${dx}px, ${dy}px, 0)` }, { transform: 'translate3d(0, 0, 0)' }],
			{ duration: MOTION_MS.slow, easing: EASE_SPRING }
		);
		animation.id = FLIP_ANIMATION_ID;
	}
}

export function slapSlot(el: HTMLElement | undefined, reduced: boolean): void {
	if (!el) return;
	el.scrollIntoView({ block: 'nearest', behavior: reduced ? 'auto' : 'smooth' });
	if (reduced) return;
	el.animate(
		[
			{ transform: 'scale(1.06) rotate(-1.5deg)', opacity: 0 },
			{ transform: 'none', opacity: 1 }
		],
		{ duration: MOTION_MS.slow, easing: EASE_OVERSHOOT }
	);
}

export function pulseResizedBody(el: HTMLElement | undefined, reduced: boolean): void {
	const body = el?.querySelector('.dn-widget-body');
	if (!body || reduced) return;
	body.animate([{ opacity: 0.25 }, { opacity: 1 }], {
		duration: MOTION_MS.fast,
		easing: 'ease-out'
	});
}

export function peelSlotOut(el: HTMLElement): Animation {
	return el.animate(
		[
			{ transform: 'none', opacity: 1 },
			{ transform: 'translate3d(0, -4px, 0) scale(0.96) rotate(1.5deg)', opacity: 0 }
		],
		{ duration: MOTION_MS.standard, easing: EASE_IN, fill: 'forwards' }
	);
}

export function settleLiftedSlot(
	el: HTMLElement,
	liftedAt: DOMRect,
	tilt: number,
	keep: boolean
): void {
	cancelFlip(el);
	const now = el.getBoundingClientRect();
	const settle = el.animate(
		[
			{
				transform: `translate3d(${liftedAt.left - now.left}px, ${liftedAt.top - now.top}px, 0) rotate(${tilt}deg)`
			},
			{ transform: 'none' }
		],
		keep
			? { duration: MOTION_MS.standard, easing: EASE_OVERSHOOT }
			: { duration: MOTION_MS.slow, easing: EASE_SPRING }
	);
	settle.id = FLIP_ANIMATION_ID;
}

// A copy of a node for the carried slip, built element by element: a
// cloned style attribute is an inline style the page's policy refuses, so
// inline styles cross through the CSSOM, which it allows. Ids are left
// behind so nothing in the page is named twice.
function quietCopy(node: Node): Node {
	if (node instanceof Text) return document.createTextNode(node.data);
	if (!(node instanceof Element)) return document.createTextNode('');
	const copy = document.createElementNS(node.namespaceURI, node.localName);
	for (const attribute of node.attributes) {
		if (attribute.name === 'style' || attribute.name === 'id') continue;
		if (attribute.namespaceURI) {
			copy.setAttributeNS(attribute.namespaceURI, attribute.name, attribute.value);
		} else {
			copy.setAttribute(attribute.name, attribute.value);
		}
	}
	if (
		(node instanceof HTMLElement || node instanceof SVGElement) &&
		(copy instanceof HTMLElement || copy instanceof SVGElement)
	) {
		const from = node.style;
		for (let i = 0; i < from.length; i += 1) {
			const name = from.item(i);
			copy.style.setProperty(name, from.getPropertyValue(name), from.getPropertyPriority(name));
		}
	}
	for (const child of node.childNodes) copy.appendChild(quietCopy(child));
	return copy;
}

// The small slip a pointer carries, outside the board: the widget's tape
// and its width on four cells, so every row stays in sight under it.
export function makeCarrySlip<T extends BoardItemMeta>(
	slot: HTMLElement,
	item: T | undefined
): HTMLElement {
	const layer = document.createElement('div');
	layer.className = 'dn-board-ghost';
	layer.setAttribute('aria-hidden', 'true');
	const theme = slot.closest('[data-theme]')?.getAttribute('data-theme');
	if (theme) layer.dataset.theme = theme;
	const slip = document.createElement('div');
	slip.className = 'dn-board-carry';
	const tape = slot.querySelector('.dn-board-tape')?.firstElementChild;
	if (tape) slip.append(quietCopy(tape));
	const cells = document.createElement('span');
	cells.className = 'dn-board-carry-cells';
	const span = item ? desktopSpan(item.width) : DESKTOP_TRACKS;
	for (let cell = 0; cell < DESKTOP_TRACKS; cell += 1) {
		const mark = document.createElement('i');
		if (cell < span) mark.dataset.on = '';
		cells.append(mark);
	}
	slip.append(cells);
	layer.append(slip);
	document.body.append(layer);
	return layer;
}

export function measureDesktopGrid(board: HTMLElement): {
	originLeft: number;
	originTop: number;
	rowGap: number;
	geometry: DropGeometry;
} {
	const style = getComputedStyle(board);
	const gap = parseFloat(style.columnGap) || 0;
	const bands = new Map<number, RowBand>();
	for (const el of board.querySelectorAll<HTMLElement>('[data-row]')) {
		const row = Number(el.dataset.row);
		const top = el.offsetTop;
		const bottom = top + el.offsetHeight;
		const band = bands.get(row);
		bands.set(
			row,
			band
				? { row, top: Math.min(band.top, top), bottom: Math.max(band.bottom, bottom) }
				: { row, top, bottom }
		);
	}
	return {
		originLeft: board.offsetLeft,
		originTop: board.offsetTop,
		rowGap: parseFloat(style.rowGap) || 0,
		geometry: {
			rows: [...bands.values()].sort((a, b) => a.row - b.row),
			trackPx: (board.clientWidth - gap * (DESKTOP_TRACKS - 1)) / DESKTOP_TRACKS,
			gapPx: gap
		}
	};
}

export interface DropMark {
	kind: DropTarget['kind'];
	top: number;
	height: number;
	left: number;
	width: number;
	barLeft: number;
	barWidth: number;
}

// The bar above the first row sits clear of its tapes, in the mat's top margin.
const ROW_ZERO_BAR_PX = 22;

export function computeDropMark<T extends BoardItemMeta>(
	item: T | undefined,
	geometry: DropGeometry,
	originLeft: number,
	originTop: number,
	boardWidth: number,
	rowGap: number,
	target: DropTarget | null
): DropMark | null {
	const { rows, trackPx, gapPx } = geometry;
	if (!target || !item || rows.length === 0) return null;
	const span = desktopSpan(item.width);
	const left = originLeft + target.col * (trackPx + gapPx);
	const width = span * trackPx + (span - 1) * gapPx;
	const mark = { left, width, barLeft: originLeft, barWidth: boardWidth };
	if (target.kind === 'cell') {
		const band = rows.find((each) => each.row === target.row);
		if (!band) return null;
		return {
			kind: 'cell',
			top: originTop + band.top,
			height: band.bottom - band.top,
			...mark
		};
	}
	const at = rows.findIndex((each) => each.row === target.beforeRow);
	const y =
		at === 0
			? rows[0].top - ROW_ZERO_BAR_PX
			: at < 0
				? rows[rows.length - 1].bottom + rowGap / 2
				: (rows[at - 1].bottom + rows[at].top) / 2;
	return { kind: 'insert-row', top: originTop + y, height: 0, ...mark };
}

export function sameDropTarget(a: DropTarget | null, b: DropTarget | null): boolean {
	if (!a || !b) return a === b;
	if (a.kind === 'cell' && b.kind === 'cell') return a.row === b.row && a.col === b.col;
	if (a.kind === 'insert-row' && b.kind === 'insert-row') {
		return a.beforeRow === b.beforeRow && a.col === b.col;
	}
	return false;
}
