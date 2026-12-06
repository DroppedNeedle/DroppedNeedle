<!--
	The Studio's plate: the card in the proof at its true size, drawn by the
	same renderer as Home. On desktop, every block can be clicked to inspect
	on the right or clicked and dragged directly around the card (between
	blocks, across columns, onto a band edge to split side by side, or onto
	a new band below).
-->
<script lang="ts">
	import { onDestroy, tick } from 'svelte';
	import { prefersReducedMotion } from 'svelte/motion';
	import Tape from '$lib/ui/Tape.svelte';
	import Proof from '../make/Proof.svelte';
	import { PROOF_WIDTH_SHORT, type ProofView } from '../make/proof';
	import VisualCard from '../visual/VisualCard.svelte';
	import { headlineText, kickerText } from '../visual/blockData';
	import type { VisualData } from '../visual/data.svelte';
	import {
		BLOCK_LABELS,
		VISUAL_LIMITS,
		allowsFull,
		blockById,
		placeOf,
		sourceById,
		type VisualBlock,
		type VisualSource
	} from '../visual/document';
	import { sameDropTarget, type StudioDropTarget, type VisualEditor } from '../visual/editor';
	import { NONE_HIDDEN, breakpointOf, hiddenLine } from '../visual/layout';
	import { emptyLine } from '../visual/sources';
	import { UNTITLED } from './copy';
	import { blockKey } from './keyboard';
	import type { StudioDraft } from './studio.svelte';

	interface Props {
		draft: StudioDraft;
		data: VisualData;
		view: ProofView;
		/** Widths the card's stock allows. */
		sizes: readonly ('quarter' | 'half' | 'three_quarter' | 'full')[];
		strip?: boolean;
		/** Stretch the cutting mat to fill the desktop workspace pane. */
		fill?: boolean;
		/** Blocks this size hides. */
		hidden?: number;
		/** Ids of blocks this size hides whole. */
		hiddenIds?: ReadonlySet<string>;
		/** A block was picked or added on the plate. */
		onpick?: () => void;
		/** Double-clicking a custom block opens its mini Code Studio. */
		oneditcode?: (id: string) => void;
		/** Enable desktop canvas drag-and-drop and foot guidance; off on phone slips. */
		tools?: boolean;
		/** Saved card id or draft id for Custom code blocks. */
		cardId?: string;
		/** Console bucket prefix for Custom code blocks. */
		consoleCardId?: string;
		/** True when page CSP is enforced so Custom code blocks may run. */
		cspEnforced?: boolean;
		/** True until the card has been saved. */
		isDraft?: boolean;
		/** Incremented to reload Custom code blocks after editing. */
		runEpoch?: number;
	}

	let {
		draft,
		data,
		view = $bindable(),
		sizes,
		strip = true,
		fill = false,
		hidden = $bindable(0),
		hiddenIds = $bindable(NONE_HIDDEN),
		onpick,
		oneditcode,
		tools = true,
		cardId = 'studio-draft',
		consoleCardId,
		cspEnforced = false,
		isDraft = true,
		runEpoch = 0
	}: Props = $props();

	const DRAG_THRESHOLD_PX = 6;

	let draggingId = $state<string | null>(null);
	let dropTarget = $state<StudioDropTarget | null>(null);
	let clipped = $state(0);
	let empty = $state<VisualSource | null>(null);
	let root = $state<HTMLElement | null>(null);

	interface PointerDrag {
		id: string;
		pointerId: number;
		startX: number;
		startY: number;
		x: number;
		y: number;
		t: number;
		vx: number;
		tilt: number;
		started: boolean;
		ghost: HTMLElement | null;
	}

	let activeDrag: PointerDrag | null = null;
	let suppressClick = false;

	function name(block: VisualBlock): string {
		const source = sourceById(draft.definition, block.source);
		const words =
			block.kind === 'headline'
				? headlineText(block, null)
				: block.kind === 'kicker' || block.kind === 'note'
					? kickerText(block, { item: null, source })
					: '';
		return words ? `${BLOCK_LABELS[block.kind]}: ${words}` : `${BLOCK_LABELS[block.kind]} block`;
	}

	function focusBlock(id: string) {
		void tick().then(() => {
			root?.querySelector<HTMLElement>(`[data-block="${CSS.escape(id)}"]`)?.focus();
		});
	}

	function makeGhost(id: string): HTMLElement {
		const block = blockById(draft.definition, id);
		const label = block ? name(block) : 'Block';
		const layer = document.createElement('div');
		layer.className = 'dn-studio-ghost';
		layer.setAttribute('aria-hidden', 'true');
		layer.dataset.theme = view.theme;
		const slip = document.createElement('span');
		slip.className = 'dn-studio-ghost__slip';
		slip.textContent = label;
		layer.append(slip);
		document.body.append(layer);
		return layer;
	}

	function positionGhost(drag: PointerDrag) {
		if (!drag.ghost) return;
		const tilt = prefersReducedMotion.current ? 0 : drag.tilt;
		const x = drag.x - 16;
		const y = drag.y - 18;
		drag.ghost.style.transform = `translate3d(${x.toFixed(1)}px, ${y.toFixed(1)}px, 0) rotate(${tilt.toFixed(2)}deg)`;
	}

	function canSplitBand(draggedId: string, bandIndex: number): boolean {
		const band = draft.definition.bands[bandIndex];
		const from = placeOf(draft.definition, draggedId);
		if (!band || !from) return false;
		if (band.columns.length >= 3) return false;
		if (from.band === bandIndex) {
			const sourceCol = band.columns[from.column];
			return Boolean(sourceCol && sourceCol.blocks.length > 1);
		}
		return true;
	}

	function hitTarget(clientX: number, clientY: number, draggedId: string): StudioDropTarget | null {
		const cardEl = root?.querySelector<HTMLElement>('.dn-vc');
		if (!cardEl) return null;
		const cardRect = cardEl.getBoundingClientRect();
		const margin = 56;
		if (
			clientX < cardRect.left - margin ||
			clientX > cardRect.right + margin ||
			clientY < cardRect.top - margin ||
			clientY > cardRect.bottom + margin
		) {
			return null;
		}

		const newBandEl = cardEl.querySelector<HTMLElement>('[data-drop-new-band]');
		if (newBandEl) {
			const nbRect = newBandEl.getBoundingClientRect();
			if (clientY >= nbRect.top - 4) {
				return { kind: 'new-band' };
			}
		}

		const bandEls = Array.from(cardEl.querySelectorAll<HTMLElement>('[data-drop-band]')).filter(
			(el) => !el.classList.contains('is-out')
		);
		if (bandEls.length === 0) return null;

		// Pick the band containing clientY, else the closest band vertically.
		let bestBand = bandEls[0];
		let bestDist = Infinity;
		for (const el of bandEls) {
			const r = el.getBoundingClientRect();
			if (clientY >= r.top && clientY <= r.bottom) {
				bestBand = el;
				break;
			}
			const dist = clientY < r.top ? r.top - clientY : clientY - r.bottom;
			if (dist < bestDist) {
				bestDist = dist;
				bestBand = el;
			}
		}

		const bandIndex = Number(bestBand.dataset.dropBand);
		const bandRect = bestBand.getBoundingClientRect();
		const stacked = bestBand.dataset.stacked === '1';

		// Dragging to the left or right edge of a 1- or 2-column band splits it side by side.
		if (!stacked && canSplitBand(draggedId, bandIndex)) {
			const edge = Math.min(48, Math.max(24, bandRect.width * 0.16));
			if (clientX <= bandRect.left + edge) {
				return { kind: 'split', band: bandIndex, side: 'left' };
			}
			if (clientX >= bandRect.right - edge) {
				return { kind: 'split', band: bandIndex, side: 'right' };
			}
		}

		const colEls = Array.from(bestBand.querySelectorAll<HTMLElement>('[data-drop-col]'));
		if (colEls.length === 0) return null;

		let bestCol = colEls[0];
		let bestColDist = Infinity;
		for (const el of colEls) {
			const r = el.getBoundingClientRect();
			if (clientX >= r.left && clientX <= r.right) {
				bestCol = el;
				break;
			}
			const dist = clientX < r.left ? r.left - clientX : clientX - r.right;
			if (dist < bestColDist) {
				bestColDist = dist;
				bestCol = el;
			}
		}

		const shownBlocks = Array.from(
			bestCol.querySelectorAll<HTMLElement>(':scope > [data-block]')
		).filter((node) => !node.classList.contains('is-over'));

		for (const node of shownBlocks) {
			const rect = node.getBoundingClientRect();
			if (clientY < rect.top + rect.height / 2) {
				return {
					kind: 'place',
					place: {
						band: Number(node.dataset.band),
						column: Number(node.dataset.col),
						index: Number(node.dataset.idx)
					}
				};
			}
		}

		return {
			kind: 'place',
			place: {
				band: Number(bestCol.dataset.band),
				column: Number(bestCol.dataset.col),
				index: Number(bestCol.dataset.endIdx)
			}
		};
	}

	function detachDragListeners() {
		window.removeEventListener('pointermove', onPointerMove);
		window.removeEventListener('pointerup', onPointerUp);
		window.removeEventListener('pointercancel', onPointerCancel);
		window.removeEventListener('keydown', onDragKeyDown, true);
	}

	function finishDrag(commit: boolean, pointerStillDown = false) {
		const drag = activeDrag;
		if (!drag) return;
		activeDrag = null;
		detachDragListeners();
		drag.ghost?.remove();

		const target = dropTarget;
		const wasStarted = drag.started;
		draggingId = null;
		dropTarget = null;
		if (!wasStarted) return;

		if (commit && target) {
			if (target.kind === 'place') {
				draft.dropMove(drag.id, target.place);
			} else if (target.kind === 'split') {
				draft.splitDrop(drag.id, target.band, target.side);
			} else if (target.kind === 'new-band') {
				draft.dropInNewBand(drag.id);
			}
		} else if (!commit) {
			draft.status = 'Move cancelled.';
		}

		if (pointerStillDown) {
			const release = () => {
				window.removeEventListener('pointerup', release);
				window.removeEventListener('pointercancel', release);
				window.setTimeout(() => {
					suppressClick = false;
				}, 0);
			};
			window.addEventListener('pointerup', release, { once: true });
			window.addEventListener('pointercancel', release, { once: true });
		} else {
			window.setTimeout(() => {
				suppressClick = false;
			}, 0);
		}
	}

	function onPointerMove(event: PointerEvent) {
		const drag = activeDrag;
		if (!drag || event.pointerId !== drag.pointerId) return;
		const now = performance.now();
		if (!drag.started) {
			const travel = Math.hypot(event.clientX - drag.startX, event.clientY - drag.startY);
			if (travel < DRAG_THRESHOLD_PX) return;
			drag.started = true;
			suppressClick = true;
			draggingId = drag.id;
			draft.select(drag.id);
			onpick?.();
			drag.ghost = makeGhost(drag.id);
			draft.status = `Moving ${draft.label(blockById(draft.definition, drag.id))}. Drop in a column, at an edge to split, or press Escape.`;
		}
		event.preventDefault();
		const dt = Math.max(8, now - drag.t);
		const instantVx = (event.clientX - drag.x) / dt;
		drag.vx = drag.vx * 0.72 + instantVx * 0.28;
		drag.tilt = Math.max(-5, Math.min(5, drag.vx * 5));
		drag.t = now;
		drag.x = event.clientX;
		drag.y = event.clientY;
		positionGhost(drag);
		const nextTarget = hitTarget(event.clientX, event.clientY, drag.id);
		if (!sameDropTarget(dropTarget, nextTarget)) {
			dropTarget = nextTarget;
		}
	}

	function onPointerUp(event: PointerEvent) {
		if (!activeDrag || event.pointerId !== activeDrag.pointerId) return;
		finishDrag(true);
	}

	function onPointerCancel(event: PointerEvent) {
		if (!activeDrag || event.pointerId !== activeDrag.pointerId) return;
		finishDrag(false);
	}

	function onDragKeyDown(event: KeyboardEvent) {
		if (event.key !== 'Escape' || !activeDrag?.started) return;
		event.preventDefault();
		event.stopPropagation();
		finishDrag(false, true);
	}

	onDestroy(() => {
		finishDrag(false);
	});

	const editor: VisualEditor = {
		get selected() {
			return draft.selected;
		},
		get lifted() {
			return draft.lifted;
		},
		get dragging() {
			return draggingId;
		},
		get draggable() {
			return tools;
		},
		get canAddBand() {
			return draft.definition.bands.length < VISUAL_LIMITS.bands;
		},
		get dropTarget() {
			return dropTarget;
		},
		select(id) {
			if (suppressClick) return;
			draft.select(id);
			onpick?.();
		},
		onopen(id) {
			if (suppressClick) return;
			draft.select(id);
			oneditcode?.(id);
		},
		keydown(event, id) {
			if (!blockKey(event, id, draft)) return;
			if (event.key === 'Enter' && draft.lifted === null) onpick?.();
			event.preventDefault();
			event.stopPropagation();
			focusBlock(id);
		},
		pointerdown(event, id) {
			if (!tools) return;
			if (event.pointerType === 'mouse' && event.button !== 0) return;
			if (activeDrag) finishDrag(false);
			activeDrag = {
				id,
				pointerId: event.pointerId,
				startX: event.clientX,
				startY: event.clientY,
				x: event.clientX,
				y: event.clientY,
				t: performance.now(),
				vx: 0,
				tilt: 0,
				started: false,
				ghost: null
			};
			window.addEventListener('pointermove', onPointerMove, { passive: false });
			window.addEventListener('pointerup', onPointerUp);
			window.addEventListener('pointercancel', onPointerCancel);
			window.addEventListener('keydown', onDragKeyDown, true);
		},
		name
	};

	const at = $derived(breakpointOf(view.width, view.phone));
	const effectiveStock = $derived(
		!view.phone && view.width === 'full' && !allowsFull(draft.stock) ? 'plain' : draft.stock
	);
	const sizeLabel = $derived(
		`${view.phone ? 'Phone' : PROOF_WIDTH_SHORT[view.width]} · ${view.rows} ${view.rows === 1 ? 'row' : 'rows'}`
	);
</script>

<div class="dn-studio-plate" class:is-fill={fill} bind:this={root}>
	<Proof bind:view {sizes} rows={[1, 2, 3]} {strip} {fill} plain={effectiveStock === 'plain'}>
		{#snippet plate(box, shown)}
			<VisualCard
				definition={draft.definition}
				title={draft.title || UNTITLED}
				stock={draft.stock}
				width={shown.width}
				rows={shown.rows}
				look={box.look}
				phone={shown.phone}
				height="{box.h}px"
				{data}
				{editor}
				{cardId}
				{consoleCardId}
				spotId="studio-{cardId}"
				{cspEnforced}
				themeKey={shown.theme}
				draft={isDraft}
				{runEpoch}
				onstate={(state) => {
					hidden = state.hidden;
					hiddenIds = state.hiddenIds;
					clipped = state.clipped;
					empty = state.empty;
				}}
			/>
		{/snippet}
		{#snippet foot()}
			{#if hidden > 0 || clipped > 0 || empty || tools}
				<span class="dn-studio-plate__foot">
					{#if hidden > 0}
						<Tape look="ink" size="sm">{hiddenLine(hidden, at)}</Tape>
					{:else if clipped > 0}
						<span>
							Showing what fits at {sizeLabel}.{view.rows < 3 ? ' Raise rows to show more.' : ''}
						</span>
					{/if}
					{#if empty}
						<span>Shows "{emptyLine(empty)}" on Home while its source is empty.</span>
					{/if}
					{#if tools && hidden === 0 && clipped === 0 && !empty}
						<span>Click a block to inspect it, or drag it anywhere on the card.</span>
					{/if}
				</span>
			{/if}
		{/snippet}
	</Proof>
</div>

<style>
	.dn-studio-plate {
		display: flex;
		flex-direction: column;
		gap: 0.625rem;
		min-width: 0;
	}
	.dn-studio-plate.is-fill {
		min-height: 0;
		height: 100%;
	}
	.dn-studio-plate__foot {
		display: inline-flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem;
	}
</style>
