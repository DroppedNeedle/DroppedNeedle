<!--
	The Studio's right-hand Hierarchy Inspector: a wide acid "+ Add block"
	button at the top (opening the 12-block picker tray right beneath it),
	followed by the full top-to-bottom structure of the card (Bands ->
	Columns -> Blocks). Clicking any block row selects it on the live card
	and expands its settings inline right inside the hierarchy; dragging any
	row reorders it across bands and columns right in the tree, matching
	direct drag-and-drop on the card canvas.
-->
<script lang="ts">
	import { onDestroy } from 'svelte';
	import { ChevronDown, ChevronRight, GripVertical, Plus, Trash2, X } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { slide } from '$lib/ui/motion';
	import { textOption } from '../visual/blockData';
	import {
		BLOCK_LABELS,
		BREAKPOINT_SHORT,
		RATIOS,
		RATIO_COLUMNS,
		VISUAL_LIMITS,
		blockById,
		blockCount,
		sourceLetter,
		type BlockPlace,
		type VisualBandRatio,
		type VisualBlock,
		type VisualBreakpoint
	} from '../visual/document';
	import { samePlace } from '../visual/editor';
	import { NONE_HIDDEN, shownAt } from '../visual/layout';
	import { BLOCK_ICONS } from './blockIcons';
	import BlockPicker from './BlockPicker.svelte';
	import EditTab from './EditTab.svelte';
	import type { StudioChoices } from './choices.svelte';
	import { RATIO_LABELS, type StudioDraft } from './studio.svelte';

	interface Props {
		draft: StudioDraft;
		choices: StudioChoices;
		house: boolean;
		/** Current proof breakpoint, so hidden blocks show a quiet chip. */
		at: VisualBreakpoint;
		/** Ids of blocks currently hidden whole by plate overflow. */
		hiddenIds?: ReadonlySet<string>;
		/** False when the proof is already at its 3-row maximum. */
		canRaiseRows?: boolean;
		/** Currently expanded block row in the hierarchy (lifted so tab switches keep it). */
		expandedId?: string | null;
		/** Code cards are allowed for this viewer; shows Custom code in Add block. */
		codeOn?: boolean;
		/** Opens the mini Code Studio for a Custom block. */
		oneditcode?: (id: string) => void;
	}

	let {
		draft,
		choices,
		house,
		at,
		hiddenIds = NONE_HIDDEN,
		canRaiseRows = true,
		expandedId = $bindable(null),
		codeOn = false,
		oneditcode
	}: Props = $props();

	const DRAG_THRESHOLD_PX = 6;
	const ratios = RATIOS.map((ratio) => ({ value: ratio, label: RATIO_LABELS[ratio] }));

	let pickerOpen = $state(false);
	let pickerTarget = $state<BlockPlace | undefined>(undefined);
	let treeEl = $state<HTMLElement | null>(null);
	let treeDragId = $state<string | null>(null);
	let treeDrop = $state<BlockPlace | null>(null);

	const totalBlocks = $derived(blockCount(draft.definition));

	// Scroll an expanded block into view when picked from the canvas or added,
	// and clear expansion if its block was removed.
	$effect(() => {
		const id = expandedId;
		if (!id) return;
		if (!blockById(draft.definition, id)) {
			expandedId = null;
			return;
		}
		queueMicrotask(() => {
			treeEl
				?.querySelector<HTMLElement>(`[data-tree-block="${CSS.escape(id)}"]`)
				?.scrollIntoView({ block: 'nearest' });
		});
	});

	interface TreeDrag {
		id: string;
		pointerId: number;
		startX: number;
		startY: number;
		started: boolean;
		ghost: HTMLElement | null;
	}

	let activeTreeDrag: TreeDrag | null = null;
	let suppressToggle = false;

	function makeGhost(id: string): HTMLElement {
		const block = blockById(draft.definition, id);
		const label = block ? BLOCK_LABELS[block.kind] : 'Block';
		const layer = document.createElement('div');
		layer.className = 'dn-studio-ghost';
		layer.setAttribute('aria-hidden', 'true');
		const slip = document.createElement('span');
		slip.className = 'dn-studio-ghost__slip';
		slip.textContent = label;
		layer.append(slip);
		document.body.append(layer);
		return layer;
	}

	function hitTreeSlot(clientX: number, clientY: number): BlockPlace | null {
		if (!treeEl) return null;
		const cols = Array.from(treeEl.querySelectorAll<HTMLElement>('[data-tree-col-box]'));
		if (cols.length === 0) return null;
		let bestCol = cols[0];
		let bestDist = Infinity;
		for (const col of cols) {
			const r = col.getBoundingClientRect();
			if (
				clientY >= r.top &&
				clientY <= r.bottom &&
				clientX >= r.left - 24 &&
				clientX <= r.right + 24
			) {
				bestCol = col;
				break;
			}
			const dy = clientY < r.top ? r.top - clientY : clientY - r.bottom;
			if (dy < bestDist) {
				bestDist = dy;
				bestCol = col;
			}
		}
		const colRect = bestCol.getBoundingClientRect();
		if (clientX < colRect.left - 80 || clientX > colRect.right + 80) return null;

		const band = Number(bestCol.dataset.treeBand);
		const column = Number(bestCol.dataset.treeCol);
		const rows = Array.from(bestCol.querySelectorAll<HTMLElement>(':scope > [data-tree-block]'));
		for (const row of rows) {
			const r = row.getBoundingClientRect();
			if (clientY < r.top + r.height / 2) {
				return { band, column, index: Number(row.dataset.treeIdx) };
			}
		}
		return { band, column, index: rows.length };
	}

	function detachTreeDrag() {
		window.removeEventListener('pointermove', onTreeMove);
		window.removeEventListener('pointerup', onTreeUp);
		window.removeEventListener('pointercancel', onTreeCancel);
		window.removeEventListener('keydown', onTreeKeyDown, true);
	}

	function finishTreeDrag(commit: boolean, pointerStillDown = false) {
		const drag = activeTreeDrag;
		if (!drag) return;
		activeTreeDrag = null;
		detachTreeDrag();
		drag.ghost?.remove();

		const target = treeDrop;
		const wasStarted = drag.started;
		treeDragId = null;
		treeDrop = null;
		if (!wasStarted) return;

		if (commit && target) {
			draft.dropMove(drag.id, target);
		} else if (!commit) {
			draft.status = 'Move cancelled.';
		}

		if (pointerStillDown) {
			const release = () => {
				window.removeEventListener('pointerup', release);
				window.removeEventListener('pointercancel', release);
				window.setTimeout(() => {
					suppressToggle = false;
				}, 0);
			};
			window.addEventListener('pointerup', release, { once: true });
			window.addEventListener('pointercancel', release, { once: true });
		} else {
			window.setTimeout(() => {
				suppressToggle = false;
			}, 0);
		}
	}

	function onTreeMove(event: PointerEvent) {
		const drag = activeTreeDrag;
		if (!drag || event.pointerId !== drag.pointerId) return;
		if (!drag.started) {
			const travel = Math.hypot(event.clientX - drag.startX, event.clientY - drag.startY);
			if (travel < DRAG_THRESHOLD_PX) return;
			drag.started = true;
			suppressToggle = true;
			treeDragId = drag.id;
			expandedId = null;
			draft.select(drag.id);
			drag.ghost = makeGhost(drag.id);
		}
		event.preventDefault();
		if (drag.ghost) {
			drag.ghost.style.transform = `translate3d(${(event.clientX - 14).toFixed(1)}px, ${(event.clientY - 16).toFixed(1)}px, 0)`;
		}
		const next = hitTreeSlot(event.clientX, event.clientY);
		if (!samePlace(treeDrop, next)) treeDrop = next;
	}

	function onTreeUp(event: PointerEvent) {
		if (!activeTreeDrag || event.pointerId !== activeTreeDrag.pointerId) return;
		finishTreeDrag(true);
	}

	function onTreeCancel(event: PointerEvent) {
		if (!activeTreeDrag || event.pointerId !== activeTreeDrag.pointerId) return;
		finishTreeDrag(false);
	}

	function onTreeKeyDown(event: KeyboardEvent) {
		if (event.key !== 'Escape' || !activeTreeDrag?.started) return;
		event.preventDefault();
		event.stopPropagation();
		finishTreeDrag(false, true);
	}

	function startTreeDrag(event: PointerEvent, id: string) {
		if (event.pointerType === 'mouse' && event.button !== 0) return;
		if (activeTreeDrag) finishTreeDrag(false);
		activeTreeDrag = {
			id,
			pointerId: event.pointerId,
			startX: event.clientX,
			startY: event.clientY,
			started: false,
			ghost: null
		};
		window.addEventListener('pointermove', onTreeMove, { passive: false });
		window.addEventListener('pointerup', onTreeUp);
		window.addEventListener('pointercancel', onTreeCancel);
		window.addEventListener('keydown', onTreeKeyDown, true);
	}

	onDestroy(() => {
		finishTreeDrag(false);
	});

	function togglePicker(target?: BlockPlace) {
		if (pickerOpen && target === undefined && pickerTarget === undefined) {
			pickerOpen = false;
			return;
		}
		pickerTarget = target;
		pickerOpen = true;
	}

	function toggleBlock(id: string) {
		if (suppressToggle) return;
		if (draft.selected === id && expandedId === id) {
			expandedId = null;
		} else {
			draft.select(id);
			expandedId = id;
		}
	}

	function previewOf(block: VisualBlock): string {
		if (block.kind === 'custom') {
			const h = block.code?.height ?? VISUAL_LIMITS.customDefaultHeight;
			const reads = block.code?.reads?.length ?? 0;
			const readText = reads === 0 ? 'No reads' : `${reads} ${reads === 1 ? 'read' : 'reads'}`;
			return `${h}px · ${readText}`;
		}
		if (block.text?.trim()) return block.text.trim();
		if (block.kind === 'buttons') {
			const first = textOption(block, 'first', 'play');
			const second = textOption(block, 'second', 'open');
			return second === 'none' ? first : `${first} · ${second}`;
		}
		if (block.kind === 'cover') {
			const size = textOption(block, 'size', 'md');
			const label = size === 'sm' ? 'Small' : size === 'lg' ? 'Large' : 'Medium';
			return block.source ? `Source ${sourceLetter(block.source)} · ${label}` : label;
		}
		if (block.kind === 'shelf') {
			const mode = textOption(block, 'show', 'list') === 'covers' ? 'Covers' : 'List';
			return block.source ? `Source ${sourceLetter(block.source)} · ${mode}` : mode;
		}
		if (block.kind === 'rule') {
			return textOption(block, 'look', 'hairline');
		}
		if (block.source) {
			return block.field
				? `Source ${sourceLetter(block.source)} · ${block.field}`
				: `Source ${sourceLetter(block.source)}`;
		}
		return '';
	}

	function onKeyDown(event: KeyboardEvent) {
		if (event.key === 'Escape' && pickerOpen) {
			event.preventDefault();
			event.stopPropagation();
			pickerOpen = false;
			pickerTarget = undefined;
		}
	}
</script>

<!-- svelte-ignore a11y_no_static_element_interactions -->
<div
	class="dn-insp"
	class:is-dragging={Boolean(treeDragId)}
	bind:this={treeEl}
	onkeydown={onKeyDown}
>
	<div class="dn-insp__top">
		<Button
			variant={pickerOpen ? 'outline' : 'primary'}
			size="md"
			icon={pickerOpen ? X : Plus}
			class="w-full justify-center"
			aria-expanded={pickerOpen}
			disabled={!pickerOpen && totalBlocks >= VISUAL_LIMITS.blocks}
			onclick={() => togglePicker()}
		>
			{pickerOpen ? 'Close block picker' : 'Add block'}
		</Button>
		{#if pickerOpen}
			<div class="dn-insp__tray" transition:slide={{ duration: 150 }}>
				{#if pickerTarget}
					<p class="dn-studio-hint">
						Adding to Band {pickerTarget.band + 1}, Column {pickerTarget.column + 1}
					</p>
				{/if}
				<BlockPicker
					{draft}
					at={pickerTarget}
					{codeOn}
					onadded={() => {
						pickerOpen = false;
						pickerTarget = undefined;
						expandedId = draft.selected;
					}}
				/>
			</div>
		{/if}
	</div>

	<div class="dn-insp__head">
		<span class="dn-studio-group">Hierarchy</span>
		<span class="dn-insp__count">{totalBlocks} / {VISUAL_LIMITS.blocks}</span>
		<Button
			variant="ghost"
			size="xs"
			icon={Plus}
			disabled={draft.definition.bands.length >= VISUAL_LIMITS.bands}
			onclick={() => draft.addBand()}
		>
			Band
		</Button>
	</div>

	<div class="dn-insp__bands">
		{#each draft.definition.bands as band, b (band.id)}
			{@const colCount = RATIO_COLUMNS[band.ratio]}
			{@const bandEmpty = band.columns.every((col) => col.blocks.length === 0)}
			<section class="dn-insp__band" aria-label="Band {b + 1}">
				<div class="dn-insp__band-head">
					<span class="dn-insp__band-label">Band {b + 1}</span>
					<div class="dn-insp__band-ctrl">
						<SelectField
							label="Band {b + 1} columns"
							bare
							size="sm"
							options={ratios}
							bind:value={() => band.ratio, (ratio: VisualBandRatio) => draft.ratio(b, ratio)}
						/>
						{#if draft.definition.bands.length > 1}
							<IconButton
								variant="ghost"
								size="xs"
								icon={Trash2}
								label="Remove band {b + 1}"
								disabled={!bandEmpty}
								onclick={() => draft.removeBand(b)}
							/>
						{/if}
					</div>
				</div>

				<div class="dn-insp__cols">
					{#each band.columns as column, c (c)}
						{@const isDropCol = Boolean(treeDrop && treeDrop.band === b && treeDrop.column === c)}
						{@const isInsertEnd = samePlace(treeDrop, {
							band: b,
							column: c,
							index: column.blocks.length
						})}
						<div class="dn-insp__col">
							{#if colCount > 1}
								<div class="dn-insp__col-head">
									<span>Column {c + 1}</span>
									<IconButton
										variant="ghost"
										size="xs"
										icon={Plus}
										label="Add block to band {b + 1}, column {c + 1}"
										disabled={totalBlocks >= VISUAL_LIMITS.blocks ||
											column.blocks.length >= VISUAL_LIMITS.blocksPerColumn}
										onclick={() =>
											togglePicker({ band: b, column: c, index: column.blocks.length })}
									/>
								</div>
							{/if}

							<div
								class="dn-insp__list"
								class:is-drop-col={isDropCol}
								class:is-insert-end={isInsertEnd}
								data-tree-col-box=""
								data-tree-band={b}
								data-tree-col={c}
							>
								{#if column.blocks.length === 0}
									<div class="dn-insp__empty">
										<span>{treeDragId ? 'Drop here' : 'Empty'}</span>
										{#if !treeDragId}
											<Button
												variant="ghost"
												size="xs"
												icon={Plus}
												disabled={totalBlocks >= VISUAL_LIMITS.blocks}
												onclick={() => togglePicker({ band: b, column: c, index: 0 })}
											>
												Add
											</Button>
										{/if}
									</div>
								{:else}
									{#each column.blocks as block, idx (block.id)}
										{@const Icon = BLOCK_ICONS[block.kind]}
										{@const selected = draft.selected === block.id}
										{@const open = selected && expandedId === block.id}
										{@const preview = previewOf(block)}
										<div
											class="dn-insp__item"
											class:is-selected={selected}
											class:is-open={open}
											class:is-source={treeDragId === block.id}
											class:is-insert={samePlace(treeDrop, { band: b, column: c, index: idx })}
											data-tree-block={block.id}
											data-tree-idx={idx}
										>
											<div class="dn-insp__row">
												<button
													type="button"
													class="dn-insp__trigger"
													aria-expanded={open}
													onpointerdown={(event) => startTreeDrag(event, block.id)}
													onclick={() => toggleBlock(block.id)}
												>
													<GripVertical class="size-3.5 shrink-0 text-muted" aria-hidden="true" />
													<span class="dn-insp__icon" class:is-active={selected} aria-hidden="true">
														<Icon class="size-3.5" />
													</span>
													<span class="dn-insp__meta">
														<span class="dn-insp__name">
															{block.kind === 'custom'
																? block.text?.trim() || 'Custom block'
																: BLOCK_LABELS[block.kind]}
														</span>
														{#if preview}
															<span class="dn-insp__sub">{preview}</span>
														{/if}
													</span>
													{#if !shownAt(block, at)}
														<StatusChip size="xs">Off at {BREAKPOINT_SHORT[at]}</StatusChip>
													{:else if hiddenIds.has(block.id)}
														<StatusChip size="xs" tone="warning">Too tall</StatusChip>
													{/if}
													<span class="dn-insp__chev" aria-hidden="true">
														{#if open}
															<ChevronDown class="size-4" />
														{:else}
															<ChevronRight class="size-4" />
														{/if}
													</span>
												</button>
											</div>

											{#if open}
												<div class="dn-insp__detail" transition:slide={{ duration: 150 }}>
													<EditTab
														{draft}
														{choices}
														{house}
														{hiddenIds}
														{canRaiseRows}
														embedded
														{oneditcode}
														onduplicated={() => (expandedId = draft.selected)}
													/>
												</div>
											{/if}
										</div>
									{/each}
								{/if}
							</div>
						</div>
					{/each}
				</div>
			</section>
		{/each}
	</div>
</div>

<style>
	.dn-insp {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 0.875rem;
		min-width: 0;
	}
	.dn-insp.is-dragging {
		user-select: none;
		cursor: grabbing;
	}
	.dn-insp__top {
		display: grid;
		gap: 0.625rem;
	}
	.dn-insp__tray {
		display: grid;
		gap: 0.625rem;
		padding: 0.75rem;
		border: 1px solid var(--dn-edge);
		border-radius: var(--radius-box, 0.75rem);
		background: var(--color-base-200);
	}
	.dn-insp__head {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		padding-top: 0.125rem;
	}
	.dn-insp__head .dn-studio-group {
		margin: 0;
	}
	.dn-insp__count {
		margin-right: auto;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-variant-numeric: tabular-nums;
		color: var(--dn-muted);
	}
	.dn-insp__bands {
		display: grid;
		gap: 0.75rem;
	}
	.dn-insp__band {
		display: grid;
		gap: 0.5rem;
		padding: 0.625rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-box, 0.75rem);
		background: var(--color-base-200);
	}
	.dn-insp__band-head {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem;
	}
	.dn-insp__band-label {
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 700;
		letter-spacing: 0.12em;
		text-transform: uppercase;
		color: var(--dn-muted);
		white-space: nowrap;
	}
	.dn-insp__band-ctrl {
		display: inline-flex;
		align-items: center;
		gap: 0.25rem;
		min-width: 0;
	}
	.dn-insp__cols {
		display: grid;
		gap: 0.5rem;
	}
	.dn-insp__col {
		display: grid;
		gap: 0.375rem;
	}
	.dn-insp__col-head {
		display: flex;
		align-items: center;
		justify-content: space-between;
		padding-inline: 0.125rem;
		font-family: var(--font-mono);
		font-size: 0.625rem;
		font-weight: 600;
		letter-spacing: 0.12em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-insp__empty {
		display: flex;
		align-items: center;
		justify-content: space-between;
		min-height: 2.375rem;
		padding: 0.25rem 0.5rem;
		border: 1px dashed var(--dn-line);
		border-radius: var(--radius-field, 0.5rem);
		font-size: 0.75rem;
		color: var(--dn-muted);
	}
	.dn-insp__list {
		position: relative;
		display: grid;
		gap: 0.375rem;
		border-radius: var(--radius-field, 0.5rem);
	}
	.dn-insp__list.is-drop-col .dn-insp__empty {
		border-color: var(--dn-action-edge);
		background: color-mix(in oklab, var(--dn-selected) 55%, transparent);
		color: var(--dn-title, var(--color-base-content));
	}
	.dn-insp__list.is-insert-end::after {
		content: '';
		position: absolute;
		right: 0;
		bottom: -4px;
		left: 0;
		z-index: 3;
		height: 3px;
		border-radius: 2px;
		background: var(--dn-action-edge);
	}
	.dn-insp__item {
		position: relative;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-field, 0.5rem);
		background: var(--color-base-100);
		transition:
			border-color 140ms,
			opacity 140ms;
	}
	.dn-insp__item:hover {
		border-color: var(--dn-edge);
	}
	.dn-insp__item.is-selected {
		border-color: var(--dn-action-edge);
	}
	.dn-insp__item.is-source {
		opacity: 0.35;
	}
	.dn-insp__item.is-insert::before {
		content: '';
		position: absolute;
		top: -4px;
		right: 0;
		left: 0;
		z-index: 3;
		height: 3px;
		border-radius: 2px;
		background: var(--dn-action-edge);
	}
	.dn-insp__row {
		display: flex;
		align-items: center;
	}
	.dn-insp__trigger {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		width: 100%;
		min-height: 2.625rem;
		padding: 0.375rem 0.5rem;
		border: 0;
		border-radius: calc(var(--radius-field, 0.5rem) - 1px);
		background: transparent;
		color: inherit;
		text-align: left;
		cursor: grab;
		touch-action: none;
	}
	.dn-insp__item.is-open .dn-insp__trigger {
		border-bottom-left-radius: 0;
		border-bottom-right-radius: 0;
	}
	.dn-insp__item.is-selected .dn-insp__trigger {
		background: color-mix(in oklab, var(--dn-selected) 55%, transparent);
	}
	.dn-insp__trigger:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: -2px;
	}
	.dn-insp__icon {
		display: grid;
		place-items: center;
		width: 1.5rem;
		height: 1.5rem;
		flex-shrink: 0;
		border: 1px solid var(--dn-line);
		border-radius: 0.375rem;
		background: var(--color-base-200);
		color: var(--dn-muted);
	}
	.dn-insp__icon.is-active {
		border-color: var(--dn-action-edge);
		background: var(--dn-action);
		color: var(--dn-action-content);
	}
	.dn-insp__meta {
		display: flex;
		flex: 1 1 auto;
		flex-direction: column;
		min-width: 0;
	}
	.dn-insp__name {
		font-size: 0.8125rem;
		font-weight: 600;
		line-height: 1.25;
	}
	.dn-insp__sub {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		color: var(--dn-muted);
	}
	.dn-insp__chev {
		flex-shrink: 0;
		color: var(--dn-muted);
	}
	.dn-insp__detail {
		padding: 0.75rem;
		border-top: 1px solid var(--dn-line);
		border-radius: 0 0 calc(var(--radius-field, 0.5rem) - 1px)
			calc(var(--radius-field, 0.5rem) - 1px);
		background: var(--color-base-100);
	}
</style>
