<!--
	Arranging a Board, loaded only when a board is first arranged. The board
	becomes a cutting mat over the desktop's four tracks (a tablet arranges
	the same grid) and each widget a slip with a tape carrying its name and
	size: the tape is the handle (drag it, or Space to pick it up), the X disc
	hides, the pencil edits a custom widget and the folded corner resizes. A
	widget goes where it is dropped: into free tracks on a row, nothing else
	moving, or onto a new row between two others; a widget it lands on moves
	down out of its way. Every row keeps its place while arranging, an empty
	one included, with an open row below the last. Under 768px each widget
	folds into a 56px slip with Move up, Move down and Options. The widget's
	own content is inert while arranging. A pointer carries a small slip and
	shows where it would land, and the board changes once, on the drop; a
	resize once, on release. One quiet status line says what happened. The
	board is measured once per gesture, never while the pointer moves;
	everything is still under reduced motion.
-->
<script lang="ts" generics="T extends BoardItemMeta">
	import { tick, type Snippet } from 'svelte';
	import { prefersReducedMotion } from 'svelte/motion';
	import {
		placeWords,
		reduceKeyboard,
		sizeWords,
		stepSize,
		type Carried,
		type KeyboardAction
	} from './boardEngine';
	import {
		DESKTOP_TRACKS,
		packBoard,
		placeGrid,
		type BoardBreakpoint,
		type BoardItemMeta,
		type BoardWidgetContext,
		type PackedItem
	} from './layout';
	import { flipFrom, measureSlots, peelSlotOut, pulseResizedBody, slapSlot } from './boardFlip';
	import {
		createBoardPointerCarry,
		type BoardPointerCarryController
	} from './boardPointerCarry.svelte';
	import { createBoardResize, type BoardResizeController } from './boardResize.svelte';
	import BoardDesktopMat from './BoardDesktopMat.svelte';
	import BoardSlipPanel from './BoardSlipPanel.svelte';
	import './board-editor.css';

	interface Props {
		items: readonly T[];
		widget: Snippet<[BoardWidgetContext<T>]>;
		breakpoint: BoardBreakpoint;
		/** Covers across the whole board, from Board's one ResizeObserver. */
		across: number;
		label: string;
		tapeLook: 'acid' | 'inverse';
		onchange?: (items: T[]) => void;
		onhide?: (item: T, index: number) => void;
		onedit?: (item: T) => void;
	}

	let { items, widget, breakpoint, across, label, tapeLook, onchange, onhide, onedit }: Props =
		$props();

	const helpId = $props.id();

	// The board as a keyboard move shows it, before it reaches onchange.
	let draft = $state.raw<readonly T[] | null>(null);
	// The DOM order held still while a keyboard move runs, so focus stays.
	let stableIds = $state.raw<string[] | null>(null);
	let carried = $state.raw<Carried<T> | null>(null);
	let announcement = $state('');
	let entering = $state(!prefersReducedMotion.current);

	let root = $state<HTMLElement | null>(null);
	let boardEl = $state<HTMLElement | null>(null);

	const shown = $derived(placeGrid(draft ?? items));
	const phone = $derived(breakpoint === 'phone');
	const tracks = $derived(phone ? 2 : DESKTOP_TRACKS);
	const packed = $derived(packBoard(shown, phone ? 'phone' : 'desktop', true));
	const byId = $derived(new Map(packed.map((entry) => [entry.item.id, entry])));
	const lastRow = $derived(shown.reduce((deepest, item) => Math.max(deepest, item.row ?? 0), -1));
	const emptyRows = $derived.by(() => {
		const rows: number[] = [];
		for (let row = 0; row < lastRow; row += 1) {
			if (!shown.some((item) => item.row === row)) rows.push(row);
		}
		return rows;
	});
	const domIds = $derived.by(() => {
		const ids = packed.map((entry) => entry.item.id);
		if (!stableIds) return ids;
		const kept = stableIds.filter((id) => byId.has(id));
		return [...kept, ...ids.filter((id) => !kept.includes(id))];
	});

	// A registry of the slots' nodes, read by measuring code, never by the template.
	const slotEls = new Map<string, HTMLElement>(); // eslint-disable-line svelte/prefer-svelte-reactivity
	let destroyed = false;

	function track(id: string) {
		return (node: HTMLElement) => {
			slotEls.set(id, node);
			return () => {
				if (slotEls.get(id) === node) slotEls.delete(id);
			};
		};
	}

	let announceFrame = 0;
	function announce(message: string): void {
		if (!message) return;
		announcement = '';
		cancelAnimationFrame(announceFrame);
		announceFrame = requestAnimationFrame(() => (announcement = message));
	}

	function titleOf(id: string): string {
		return shown.find((item) => item.id === id)?.title ?? '';
	}

	function listPlace(list: readonly T[], id: string): string {
		return `${list.findIndex((item) => item.id === id) + 1} of ${list.length}`;
	}

	function placeIn(list: readonly T[], id: string): string {
		const item = list.find((each) => each.id === id);
		if (!item) return '';
		return phone ? listPlace(list, id) : placeWords(item);
	}

	function handleLabel(entry: PackedItem<T>): string {
		const where = phone ? `${entry.index + 1} of ${packed.length}` : placeWords(entry.item);
		return `${entry.item.title}, ${sizeWords(entry.item)}, ${where}`;
	}

	function focusHandle(id: string): void {
		slotEls.get(id)?.querySelector<HTMLElement>('[data-board-handle]')?.focus();
	}

	// ---- after a change: widgets glide from where they were (FLIP, translate only) ----

	let flipBefore: Map<string, DOMRect> | null = null;
	let flipBreakpoint: BoardBreakpoint | null = null;
	let keepFocus: HTMLElement | null = null;
	let knownIds: Set<string> | null = null;
	let resizedId: string | null = null;

	const pointerCarry: BoardPointerCarryController = createBoardPointerCarry<T>({
		phone: () => phone,
		shown: () => shown,
		packed: () => packed,
		boardEl: () => boardEl,
		slotEls,
		isResizeBusy: (): boolean => resizer.busy,
		dropKeyboardCarry: () => {
			if (carried) applyKey({ type: 'drop' });
		},
		titleOf,
		placeIn,
		announce,
		onchange: () => onchange
	});

	const resizer: BoardResizeController<T> = createBoardResize<T>({
		shown: () => shown,
		boardEl: () => boardEl,
		slotEls,
		isCarryBusy: (): boolean => pointerCarry.busy,
		dropKeyboardCarry: () => {
			if (carried) applyKey({ type: 'drop' });
		},
		markResized: (id) => {
			resizedId = id;
		},
		announce,
		onchange: () => onchange
	});

	$effect.pre(() => {
		void domIds;
		void packed;
		if (slotEls.size === 0) return;
		flipBefore = measureSlots(slotEls);
		flipBreakpoint = breakpoint;
		const active = document.activeElement;
		keepFocus = active instanceof HTMLElement && root?.contains(active) ? active : null;
	});

	$effect(() => {
		void domIds;
		const ids = packed.map((entry) => entry.item.id);
		const before = flipBefore;
		const sameScreen = flipBreakpoint === breakpoint;
		flipBefore = null;
		const focus = keepFocus;
		keepFocus = null;
		if (focus && focus.isConnected && document.activeElement !== focus) {
			focus.focus({ preventScroll: true });
		}
		if (before && sameScreen && !prefersReducedMotion.current) {
			flipFrom(slotEls, before, pointerCarry.liftedId);
		}
		const added = knownIds ? ids.filter((id) => !knownIds?.has(id)) : [];
		knownIds = new Set(ids);
		for (const id of added) slapSlot(slotEls.get(id), prefersReducedMotion.current);
		if (resizedId) {
			pulseResizedBody(slotEls.get(resizedId), prefersReducedMotion.current);
			resizedId = null;
		}
	});

	$effect(() => {
		if (!entering) return;
		const timer = setTimeout(() => (entering = false), 600);
		return () => clearTimeout(timer);
	});

	// ---- the keyboard ----

	function applyKey(action: KeyboardAction): void {
		const result = reduceKeyboard({ items: shown, carried }, action);
		if (result.carried) {
			if (!carried) stableIds = domIds.slice();
			draft = result.items;
		} else {
			if (result.committed) onchange?.(result.items.slice());
			draft = null;
			stableIds = null;
		}
		carried = result.carried;
		announce(result.announcement);
	}

	const KEY_MOVE: Record<string, [number, number]> = {
		ArrowLeft: [-1, 0],
		ArrowRight: [1, 0],
		ArrowUp: [0, -1],
		ArrowDown: [0, 1]
	};

	function handleKey(event: KeyboardEvent, id: string): void {
		const key = event.key;
		if (!carried) {
			if (key === ' ' || key === 'Enter') {
				event.preventDefault();
				if (pointerCarry.busy || resizer.busy) return;
				applyKey({ type: 'grab', id });
			}
			return;
		}
		if (carried.id !== id) return;
		if (key === ' ' || key === 'Enter') {
			event.preventDefault();
			applyKey({ type: 'drop' });
		} else if (key === 'Escape') {
			event.preventDefault();
			event.stopPropagation();
			applyKey({ type: 'cancel' });
		} else if (key === 'Tab') {
			applyKey({ type: 'drop' });
		} else if (key in KEY_MOVE) {
			event.preventDefault();
			const [dx, dy] = KEY_MOVE[key];
			if (!event.shiftKey) applyKey({ type: 'move', dx, dy });
			else if (dx) applyKey({ type: 'resizeWidth', delta: dx });
			else applyKey({ type: 'resizeRows', delta: dy });
		} else if (key === 'Home' || key === 'End') {
			event.preventDefault();
			applyKey({ type: 'moveEdge', edge: key === 'Home' ? 'start' : 'end' });
		}
	}

	function handleBlur(id: string): void {
		if (carried?.id === id) applyKey({ type: 'drop' });
	}

	function cornerKey(event: KeyboardEvent, id: string): void {
		const move = KEY_MOVE[event.key];
		if (!move) return;
		event.preventDefault();
		const [dx, dy] = move;
		const step = stepSize(shown, id, dx ? 'width' : 'rows', dx || dy);
		announce(step.announcement);
		if (!step.changed) return;
		resizedId = id;
		onchange?.(step.items.slice());
	}

	function onWindowKey(event: KeyboardEvent): void {
		if (event.key !== 'Escape') return;
		if (pointerCarry.started) {
			event.preventDefault();
			void pointerCarry.end(null, false);
		} else if (resizer.busy) {
			event.preventDefault();
			resizer.end(null, false);
		}
	}

	// ---- desktop hide ----

	let hiding: Animation | null = null;

	function hide(item: T): void {
		if (hiding || !onhide) return;
		const index = shown.findIndex((each) => each.id === item.id);
		if (index < 0) return;
		const next = shown[index + 1] ?? shown[index - 1] ?? null;
		const el = slotEls.get(item.id);
		const finish = async () => {
			onhide?.(item, index);
			announce(`${item.title} hidden. Undo is in the message.`);
			await tick();
			if (destroyed) return;
			if (next) focusHandle(next.id);
			if (el?.isConnected) for (const animation of el.getAnimations()) animation.cancel();
		};
		if (!el || phone || prefersReducedMotion.current) {
			void finish();
			return;
		}
		const peel = peelSlotOut(el);
		hiding = peel;
		// A peel cancelled by leaving, or by a change of screen, hides nothing.
		peel.finished.then(
			() => {
				if (hiding !== peel || destroyed) return;
				hiding = null;
				void finish();
			},
			() => {
				if (hiding === peel) hiding = null;
			}
		);
	}

	// A gesture never outlives the editor or a change of screen size.
	$effect(() => {
		void breakpoint;
		return () => {
			pointerCarry.teardown();
			resizer.teardown();
			const peel = hiding;
			hiding = null;
			peel?.cancel();
			cancelAnimationFrame(announceFrame);
			document.documentElement.classList.remove('dn-board-dragging', 'dn-board-resizing');
			draft = null;
			stableIds = null;
			carried = null;
		};
	});

	$effect(() => () => {
		destroyed = true;
	});
</script>

<svelte:window onkeydown={onWindowKey} />

<div class="dn-board-editor" bind:this={root}>
	{#if phone}
		<BoardSlipPanel
			{domIds}
			{byId}
			{shown}
			packedLength={packed.length}
			{label}
			{helpId}
			liftedId={pointerCarry.liftedId}
			carriedId={carried?.id ?? null}
			slipMark={pointerCarry.slipMark}
			bind:boardEl
			{root}
			{track}
			{handleLabel}
			{focusHandle}
			{announce}
			onslipdown={pointerCarry.slipDown}
			oncarrystart={(event, id) => pointerCarry.start(event, id, 'handle')}
			oncarrymove={pointerCarry.move}
			oncarryend={pointerCarry.end}
			onhandlekey={handleKey}
			onhandleblur={handleBlur}
			{onchange}
			{onhide}
			{onedit}
		/>
	{:else}
		<BoardDesktopMat
			{domIds}
			{byId}
			{tracks}
			{across}
			{emptyRows}
			{lastRow}
			{label}
			{helpId}
			{tapeLook}
			{entering}
			landingId={pointerCarry.landingId}
			carriedId={carried?.id ?? null}
			resizingId={resizer.resizingId}
			dropMark={pointerCarry.dropMark}
			resizeGhost={resizer.resizeGhost}
			bind:boardEl
			{widget}
			{track}
			{handleLabel}
			oncarrystart={(event, id) => pointerCarry.start(event, id, 'handle')}
			oncarrymove={pointerCarry.move}
			oncarryend={pointerCarry.end}
			onhandlekey={handleKey}
			onhandleblur={handleBlur}
			onresizestart={resizer.start}
			onresizemove={resizer.move}
			onresizeend={resizer.end}
			oncornerkey={cornerKey}
			onhide={onhide ? hide : undefined}
			{onedit}
		/>
	{/if}
	<p class="sr-only" id={helpId}>
		Space picks up. Arrow keys move a column or a row. Shift and arrow keys resize. Space drops.
		Escape cancels.
	</p>
	<p class="sr-only" role="status">{announcement}</p>
</div>
