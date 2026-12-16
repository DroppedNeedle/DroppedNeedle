// The one way a Settings block is a link target. `settingsBlock` marks a
// block with its id; `landOn` opens the fold it sits in, scrolls it to the
// top, moves focus to it and rings it briefly. Pages load their data late, so
// a block that has not drawn yet is landed on as soon as it does, and one
// that is already there is held in place while content above it grows. The
// steering stops the moment the person scrolls, taps or types, and gives up
// after a few seconds: a block absent in this state (a connection not set
// up) leaves the page at its top.
import type { Attachment } from 'svelte/attachments';

import type { SettingsBlockId } from '../state/settingsPages';

interface Target {
	node: HTMLElement;
	/** Opens a fold the component keeps itself (a client card's body). */
	open?: () => void;
}

const WAIT_MS = 10_000;
const STEER_MS = 5_000;
const RING_MS = 1_600;
const STOP_ON = ['wheel', 'touchstart', 'pointerdown', 'keydown'] as const;

const targets = new Map<SettingsBlockId, Target>();
let wanted: SettingsBlockId | null = null;
let session = 0;
let timer: ReturnType<typeof setTimeout> | undefined;
let steering: ResizeObserver | null = null;

/**
 * Marks the element as the block `id`. Pass `open` when the block is a fold
 * the component opens itself; a `<details>` around it opens without help.
 */
export function settingsBlock(id: SettingsBlockId, open?: () => void): Attachment<HTMLElement> {
	return (node) => {
		node.id = id;
		node.dataset.settingsBlock = '';
		const target = { node, open };
		targets.set(id, target);
		if (wanted === id) land(target);
		return () => {
			if (targets.get(id) === target) targets.delete(id);
		};
	};
}

/** Lands on the block now if it is drawn, otherwise as soon as it draws. */
export function landOn(id: SettingsBlockId): void {
	stopLanding();
	wanted = id;
	for (const type of STOP_ON) addEventListener(type, stopLanding, { capture: true, passive: true });
	timer = setTimeout(stopLanding, WAIT_MS);
	const target = targets.get(id);
	if (target) land(target);
}

/** Stops waiting for a block and stops holding one in place. */
export function stopLanding(): void {
	session += 1;
	wanted = null;
	clearTimeout(timer);
	steering?.disconnect();
	steering = null;
	for (const type of STOP_ON) removeEventListener(type, stopLanding, { capture: true });
}

function land({ node, open }: Target): void {
	wanted = null;
	open?.();
	for (
		let fold = node.closest('details');
		fold;
		fold = fold.parentElement?.closest('details') ?? null
	) {
		fold.open = true;
	}
	const current = session;
	// After the fold and the page have drawn: search results hide the page until then.
	requestAnimationFrame(() => {
		if (current !== session || !node.isConnected) return;
		node.scrollIntoView({ block: 'start' });
		if (!node.hasAttribute('tabindex')) node.tabIndex = -1;
		node.focus({ preventScroll: true });
		node.dataset.landed = '';
		setTimeout(() => delete node.dataset.landed, RING_MS);
		clearTimeout(timer);
		timer = setTimeout(stopLanding, STEER_MS);
		steering = new ResizeObserver(() => {
			if (node.isConnected) node.scrollIntoView({ block: 'start' });
		});
		for (let above = node.parentElement; above; above = above.parentElement) {
			steering.observe(above);
		}
	});
}
