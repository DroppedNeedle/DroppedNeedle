<!--
	A Studio card drawn natively at one size: its stock, then its bands, each
	a grid of columns that stack where the look is too narrow for them, each
	column a stack of blocks. The plate is a fixed height; blocks that run
	past it are hidden whole from the end of each column, and the card says
	how many through `onstate`. A card whose sources all answered nothing
	shows the empty line its sentence makes ("No 5-star jazz yet").
	While edited, every block is a button you can click to inspect or click
	and drag to move anywhere in the card (between blocks, across columns,
	splitting a band side by side, or onto a new band below).
-->
<script lang="ts">
	import { onDestroy } from 'svelte';
	import { GripVertical } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import { useBoardSlotCollapse } from '$lib/ui/board/BoardSlot.svelte';
	import type { BoardLook, BoardWidth } from '$lib/ui/board/layout';
	import type { CardStock } from '../queries/cards.svelte';
	import Block from './blocks/Block.svelte';
	import type { CustomBlockHost } from './blocks/CustomBlock.svelte';
	import {
		blockDataFor,
		emptySource,
		isBlockCollapsedEmpty,
		textOption,
		type BlockData
	} from './blockData';
	import type { VisualData } from './data.svelte';
	import {
		BLOCK_LABELS,
		allowsFull,
		type BlockPlace,
		type VisualBlock,
		type VisualCardDefinition,
		type VisualSource
	} from './document';
	import { samePlace, type VisualEditor } from './editor';
	import {
		BAND_GAP,
		BLOCK_GAP,
		COL_GUIDE_PAD,
		COLUMN_GAP,
		EMPTY_BAND,
		NONE_HIDDEN,
		breakpointOf,
		columnWidthCss,
		fitCardBlocks,
		layOut,
		tracksForColumns,
		type CardFit,
		type FlexBlockMetrics,
		type LaidBand,
		type LaidBlock
	} from './layout';
	import { emptyLine, sourceSummary } from './sources';
	import './visualCard.css';

	interface Props {
		definition: VisualCardDefinition;
		title: string;
		stock: CardStock;
		width: BoardWidth;
		look: BoardLook;
		/** Drawn as on a phone's board. */
		phone?: boolean;
		/** The plate's height, as CSS. */
		height: string;
		/** Hug visible content vertically with `height` as a max-height ceiling (live Home). */
		fitContent?: boolean;
		data: VisualData;
		editor?: VisualEditor | null;
		/** Saved card id (or draft id) for sealed Custom code blocks. */
		cardId?: string;
		/** Optional Console bucket prefix for Custom code blocks (defaults to `cardId`). */
		consoleCardId?: string;
		/** Spot id on Home for Custom code blocks. */
		spotId?: string;
		/** Card row height (1..=3) forwarded to Custom code blocks. */
		rows?: number;
		/** True when page CSP is enforced so Custom code blocks may run. */
		cspEnforced?: boolean;
		/** True while arranging on Home so Custom block iframes stay click-through. */
		arranging?: boolean;
		/** Theme key for Studio proofs switching themes live. */
		themeKey?: string;
		/** True for an unsaved draft card (blocks `dn.storage`). */
		draft?: boolean;
		/** Incremented to force-reload Custom code blocks. */
		runEpoch?: number;
		/** How many blocks the plate hides, which ids, clipped shelf items, and any empty source. */
		onstate?: (state: {
			hidden: number;
			hiddenIds: ReadonlySet<string>;
			clipped: number;
			empty: VisualSource | null;
		}) => void;
	}

	let {
		definition,
		title,
		stock,
		width,
		look,
		phone = false,
		height,
		fitContent = false,
		data,
		editor = null,
		cardId = 'studio-draft',
		consoleCardId,
		spotId,
		rows = 1,
		cspEnforced = false,
		arranging = false,
		themeKey = '',
		draft = false,
		runEpoch = 0,
		onstate
	}: Props = $props();

	const at = $derived(breakpointOf(width, phone));
	const laid = $derived(layOut(definition, look, at));
	const blocks = $derived(blockDataFor(definition, data, at, look, !editor, Boolean(editor)));
	const empty = $derived(emptySource(definition, blocks, at));
	const failed = $derived.by(() => {
		for (const source of definition.sources ?? []) {
			const state = data.state(source.id);
			if (state?.status === 'failed') return state;
		}
		return null;
	});
	// paper and torn never sit at full width; drawn plain if asked to
	const surface = $derived<CardStock>(
		!phone && width === 'full' && !allowsFull(stock) ? 'plain' : stock
	);
	const customHost = $derived<CustomBlockHost>({
		cardId,
		consoleCardId,
		spotId,
		stock: surface,
		width,
		rows,
		phone,
		cspEnforced,
		arranging: Boolean(editor) || arranging,
		themeKey,
		draft,
		eager: Boolean(editor),
		runEpoch
	});

	interface ShelfMetric {
		rowHeight: number;
		rowGap: number;
		perRow: number;
		rowHeights?: number[];
		sig?: string;
	}

	let heights = $state<Record<string, number>>({});
	let shelfMetrics = $state<Record<string, ShelfMetric>>({});
	let bodyRoom = $state(0);
	let rulerHeight = $state(0);
	let chromePx = $state(0);
	let failedHeight = $state(0);
	let bodyWidth = $state(0);
	let rootEl = $state<HTMLElement | null>(null);
	let padEl = $state<HTMLElement | null>(null);
	let bodyEl = $state<HTMLElement | null>(null);

	$effect(() => {
		if (!fitContent) {
			chromePx = 0;
			return;
		}
		void surface;
		void rulerHeight;
		let extra = 0;
		if (padEl) {
			const padStyle = getComputedStyle(padEl);
			extra += (parseFloat(padStyle.paddingTop) || 0) + (parseFloat(padStyle.paddingBottom) || 0);
		}
		const stockEl = rootEl?.querySelector<HTMLElement>('.dn-vc__stock');
		if (stockEl) {
			const stockStyle = getComputedStyle(stockEl);
			extra +=
				(parseFloat(stockStyle.borderTopWidth) || 0) +
				(parseFloat(stockStyle.borderBottomWidth) || 0) +
				(parseFloat(stockStyle.paddingTop) || 0) +
				(parseFloat(stockStyle.paddingBottom) || 0);
		}
		chromePx = Math.ceil(extra);
	});

	const failedReserve = $derived(
		fitContent && failed && !editor && failedHeight > 0 ? failedHeight + 8 : 0
	);
	const room = $derived(
		fitContent ? Math.max(0, rulerHeight - chromePx - failedReserve) : bodyRoom
	);

	// In live mode, drop collapsed-empty blocks, empty columns, and empty bands
	// before measuring/fitting so they leave zero ghost gaps or unused grid tracks.
	const activeBands = $derived.by((): LaidBand[] => {
		if (editor) return laid;
		const out: LaidBand[] = [];
		for (const band of laid) {
			const kept = band.columns
				.map((column) =>
					column.filter((each) => {
						const blockData = blocks.get(each.block.id);
						return Boolean(blockData) && !isBlockCollapsedEmpty(each.block, blockData!);
					})
				)
				.filter((column) => column.length > 0);
			if (kept.length === 0) continue;
			const ratio =
				kept.length === 1
					? '1'
					: kept.length === 2 && band.columns.length === 3
						? '1:1'
						: band.ratio;
			out.push({
				...band,
				ratio,
				tracks: tracksForColumns(kept.length, band.columns.length, band.tracks),
				columns: kept,
				empty: false
			});
		}
		return out;
	});

	function flexFor(
		block: VisualBlock,
		blockData: BlockData | undefined
	): FlexBlockMetrics | undefined {
		if (block.kind !== 'shelf' || !blockData || blockData.status === 'loading') return undefined;
		const itemCount = blockData.answer?.items.length ?? 0;
		if (itemCount === 0) return undefined;
		const measured = shelfMetrics[block.id];
		if (measured) {
			return {
				itemCount,
				rowHeight: measured.rowHeight,
				rowHeights: measured.rowHeights,
				rowGap: measured.rowGap,
				perRow: measured.perRow
			};
		}
		const covers = textOption(block, 'show', 'list') === 'covers' && look !== 'narrow';
		return covers
			? { itemCount, rowHeight: 72, rowGap: 8, perRow: 4 }
			: { itemCount, rowHeight: 42, rowGap: 2, perRow: 1 };
	}

	const NONE_FIT: CardFit = { hidden: new Set(), shelfLimits: new Map(), clipped: 0 };
	const floorOf = (band: LaidBand) =>
		editor && band.columns.some((column) => column.length === 0) ? EMPTY_BAND : undefined;
	const fit = $derived.by((): CardFit => {
		if (room <= 0) return NONE_FIT;
		return fitCardBlocks(
			activeBands.map((band) => ({
				min: floorOf(band),
				pad: editor ? COL_GUIDE_PAD : 0,
				columns: band.columns.map((column) =>
					column.map((each) => ({
						id: each.block.id,
						height: heights[each.block.id] ?? 0,
						flex: flexFor(each.block, blocks.get(each.block.id))
					}))
				)
			})),
			room
		);
	});
	const hidden = $derived(room <= 0 ? NONE_HIDDEN : fit.hidden);
	const showEmpty = $derived(!editor && empty !== null);
	const allCollapsed = $derived(!editor && !showEmpty && !failed && activeBands.length === 0);
	const setSlotCollapsed = useBoardSlotCollapse();
	const slotCollapsed = $derived(allCollapsed && fitContent && !arranging);

	$effect(() => {
		setSlotCollapsed?.(slotCollapsed);
	});

	onDestroy(() => {
		setSlotCollapsed?.(false);
	});
	const dropPlaceTarget = $derived(
		editor?.dropTarget?.kind === 'place' ? editor.dropTarget.place : null
	);

	// Measure each Shelf's row step independently of its trimmed height so
	// progressive row fitting never oscillates. List-mode shelves keep per-row
	// heights monotonically per (columnWidth, itemKeys) so trimming a wrapped
	// row never forgets its height.
	$effect(() => {
		void room;
		void bodyWidth;
		void look;
		void width;
		for (const band of activeBands) {
			for (const column of band.columns) {
				for (const each of column) {
					if (each.block.kind !== 'shelf') continue;
					const id = each.block.id;
					const blockData = blocks.get(id);
					const items = blockData?.answer?.items ?? [];
					if (!blockData || blockData.status === 'loading' || items.length === 0) continue;
					void heights[id];
					const node = bodyEl?.querySelector<HTMLElement>(`[data-block="${CSS.escape(id)}"]`);
					if (!node) continue;
					const covers = textOption(each.block, 'show', 'list') === 'covers' && look !== 'narrow';
					const prev = shelfMetrics[id];
					if (covers) {
						const list = node.querySelector<HTMLElement>('.dn-vc-covers');
						const first = list?.querySelector<HTMLElement>('li');
						const rawCols = list ? getComputedStyle(list).gridTemplateColumns.trim() : '';
						const cols =
							rawCols && rawCols !== 'none' ? rawCols.split(/\s+/).filter(Boolean).length : 0;
						const perRow = Math.max(1, cols || 4);
						const rowHeight = first && first.offsetHeight > 0 ? first.offsetHeight : 72;
						const rowGap = list ? Math.round(parseFloat(getComputedStyle(list).rowGap) || 8) : 8;
						if (
							!prev ||
							prev.rowHeight !== rowHeight ||
							prev.rowGap !== rowGap ||
							prev.perRow !== perRow ||
							prev.rowHeights !== undefined
						) {
							shelfMetrics[id] = { rowHeight, rowGap, perRow };
						}
					} else {
						const list = node.querySelector<HTMLElement>('.dn-vc-shelf');
						const rows = list
							? Array.from(list.querySelectorAll<HTMLElement>('.dn-shelf-row'))
							: [];
						const first = rows[0];
						const perRow = 1;
						const rowHeight = first && first.offsetHeight > 0 ? first.offsetHeight : 42;
						const rowGap = list ? Math.round(parseFloat(getComputedStyle(list).rowGap) || 2) : 2;
						const colWidth = Math.round(node.getBoundingClientRect().width);
						const sig = `${colWidth}|${items.map((item) => item.key).join('\0')}`;
						const keepPrev = prev && prev.sig === sig && prev.rowHeights;
						const nextHeights = keepPrev ? [...prev.rowHeights!] : [];
						let heightsChanged = !keepPrev;
						for (let i = 0; i < rows.length; i++) {
							const h = rows[i]?.offsetHeight ?? 0;
							if (h > 0 && nextHeights[i] !== h) {
								nextHeights[i] = h;
								heightsChanged = true;
							}
						}
						if (
							!prev ||
							prev.rowHeight !== rowHeight ||
							prev.rowGap !== rowGap ||
							prev.perRow !== perRow ||
							heightsChanged
						) {
							shelfMetrics[id] = {
								rowHeight,
								rowGap,
								perRow,
								rowHeights: nextHeights,
								sig
							};
						}
					}
				}
			}
		}
	});

	$effect(() => {
		onstate?.({ hidden: hidden.size, hiddenIds: hidden, clipped: fit.clipped, empty });
	});

	function measure(id: string, value: number) {
		if (heights[id] !== value) heights[id] = value;
	}

	/** The place after a drawn column's last block, where its end bar sits. */
	function endPlace(band: LaidBand, column: LaidBlock[], drawn: number): BlockPlace {
		const last = column.findLast((each) => !hidden.has(each.block.id));
		if (last) return { band: band.band, column: last.column, index: last.index + 1 };
		return { band: band.band, column: band.stacked ? 0 : drawn, index: 0 };
	}

	function isDropColumn(band: LaidBand, drawn: number): boolean {
		if (!dropPlaceTarget) return false;
		if (dropPlaceTarget.band !== band.band) return false;
		return band.stacked ? true : dropPlaceTarget.column === drawn;
	}
</script>

{#snippet body()}
	<div class="dn-vc__pad" class:is-padded={surface !== 'plain'} bind:this={padEl}>
		<div
			class="dn-vc__body"
			class:is-dragging={Boolean(editor?.dragging)}
			style:--dn-vc-band-gap="{BAND_GAP}px"
			style:--dn-vc-block-gap="{BLOCK_GAP}px"
			style:--dn-vc-column-gap="{COLUMN_GAP}px"
			bind:this={bodyEl}
			bind:clientHeight={bodyRoom}
			bind:clientWidth={bodyWidth}
		>
			{#if showEmpty && empty}
				<div class="dn-vc-empty">
					<p class="dn-vc-kicker">{title}</p>
					<p class="dn-vc-empty__line">{emptyLine(empty)}</p>
					<p class="dn-vc-empty__why">Shows {sourceSummary(empty)}.</p>
				</div>
			{:else if allCollapsed}
				<div class="dn-vc-empty">
					<p class="dn-vc-kicker">{title}</p>
					<p class="dn-vc-empty__why">Hidden while empty</p>
				</div>
			{:else}
				{#each activeBands as band (band.id)}
					{@const out =
						!floorOf(band) &&
						!(editor && band.band === 0) &&
						band.columns.every((column) => column.every((each) => hidden.has(each.block.id)))}
					{@const visibleColCount = editor
						? band.columns.length
						: band.columns.filter((column) => column.some((each) => !hidden.has(each.block.id)))
								.length}
					{@const bandTracks =
						editor || out
							? band.tracks
							: tracksForColumns(visibleColCount, band.columns.length, band.tracks)}
					{@const splitLeft =
						editor?.dropTarget?.kind === 'split' &&
						editor.dropTarget.band === band.band &&
						editor.dropTarget.side === 'left'}
					{@const splitRight =
						editor?.dropTarget?.kind === 'split' &&
						editor.dropTarget.band === band.band &&
						editor.dropTarget.side === 'right'}
					<div
						class="dn-vc__band"
						class:is-out={out}
						class:is-edited={Boolean(editor)}
						class:is-split-left={splitLeft}
						class:is-split-right={splitRight}
						data-drop-band={editor ? band.band : undefined}
						data-cols={editor ? band.columns.length : undefined}
						data-stacked={editor ? (band.stacked ? '1' : '0') : undefined}
						style:grid-template-columns={bandTracks}
						style:min-height={floorOf(band) ? `${EMPTY_BAND}px` : undefined}
					>
						{#each band.columns as column, drawn (drawn)}
							{@const end = endPlace(band, column, drawn)}
							{@const allHidden =
								Boolean(editor) &&
								column.length > 0 &&
								column.every((each) => hidden.has(each.block.id))}
							{@const liveColOut =
								!editor && !out && column.every((each) => hidden.has(each.block.id))}
							<div
								class="dn-vc__col"
								role={editor ? 'group' : undefined}
								aria-label={editor ? 'Column' : undefined}
								data-drop-col={editor ? '' : undefined}
								data-band={editor ? band.band : undefined}
								data-col={editor ? end.column : undefined}
								data-end-idx={editor ? end.index : undefined}
								class:is-guide={Boolean(editor)}
								class:is-empty={column.length === 0}
								class:is-overflow={allHidden}
								class:is-out={liveColOut}
								class:is-drop-col={editor ? isDropColumn(band, drawn) : false}
								class:is-insert-end={editor ? samePlace(dropPlaceTarget, end) : false}
								style:width={liveColOut ? columnWidthCss(band, drawn) : undefined}
								aria-hidden={liveColOut ? 'true' : undefined}
							>
								{#if editor && column.length === 0}
									<span class="dn-vc__col-hint" aria-hidden="true">
										{editor.dragging ? 'Drop here' : 'Empty column'}
									</span>
								{:else if editor && allHidden}
									{@const firstId = column[0]?.block.id}
									<button
										type="button"
										class="dn-vc__col-overflow"
										onclick={() => firstId && editor.select(firstId)}
									>
										{column.length}
										{column.length === 1 ? 'block' : 'blocks'} too tall - click to inspect
									</button>
								{/if}
								{#each column as each (each.block.id)}
									{@const id = each.block.id}
									{@const blockData = blocks.get(id)}
									{@const maxItems = fit.shelfLimits.get(id)}
									{#if blockData}
										{#if editor}
											<div
												class="dn-vc__block is-edited"
												class:is-draggable={editor.draggable}
												class:is-over={hidden.has(id)}
												class:is-selected={editor.selected === id}
												class:is-lifted={editor.lifted === id}
												class:is-dragging-source={editor.dragging === id}
												class:is-insert={samePlace(dropPlaceTarget, {
													band: band.band,
													column: each.column,
													index: each.index
												})}
												data-block={id}
												data-kind={each.block.kind}
												data-band={band.band}
												data-col={each.column}
												data-idx={each.index}
												role="button"
												tabindex={hidden.has(id) ? -1 : 0}
												aria-pressed={editor.selected === id}
												aria-label={editor.name(each.block)}
												onpointerdown={(event) => editor.pointerdown(event, id)}
												onclick={() => editor.select(id)}
												ondblclick={() => {
													if (each.block.kind === 'custom') editor.onopen?.(id);
												}}
												onkeydown={(event) => editor.keydown(event, id)}
												bind:offsetHeight={null, (value: number) => measure(id, value)}
											>
												{#if editor.draggable}
													<span class="dn-vc__grip" aria-hidden="true">
														<GripVertical class="size-3" />
														<span>{BLOCK_LABELS[each.block.kind]}</span>
													</span>
												{/if}
												<div class="dn-vc__inner" inert>
													<Block block={each.block} data={blockData} {maxItems} {customHost} />
												</div>
											</div>
										{:else}
											<div
												class="dn-vc__block"
												class:is-over={hidden.has(id)}
												data-block={id}
												data-kind={each.block.kind}
												aria-hidden={hidden.has(id) ? 'true' : undefined}
												bind:offsetHeight={null, (value: number) => measure(id, value)}
											>
												<Block block={each.block} data={blockData} {maxItems} {customHost} />
											</div>
										{/if}
									{/if}
								{/each}
							</div>
						{/each}
					</div>
				{/each}
				{#if editor?.dragging && editor.canAddBand}
					<div
						class="dn-vc__new-band"
						class:is-active={editor.dropTarget?.kind === 'new-band'}
						data-drop-new-band=""
						aria-hidden="true"
					>
						Drop for a new band
					</div>
				{/if}
			{/if}
		</div>
		{#if failed && !editor}
			<p
				class="dn-vc-failed"
				role="alert"
				bind:offsetHeight={
					null,
					(value: number) => {
						if (failedHeight !== value) failedHeight = value;
					}
				}
			>
				Couldn't read this card's music.
				<Button variant="caps-link" size="xs" onclick={failed.retry}>Retry</Button>
			</p>
		{/if}
	</div>
{/snippet}

{#if slotCollapsed}
	<div class="dn-vc is-collapsed" aria-hidden="true"></div>
{:else}
	<div
		class="dn-vc"
		class:is-fit={fitContent}
		data-look={look}
		data-stock={surface}
		style:height={fitContent ? undefined : height}
		style:max-height={fitContent ? height : undefined}
		role="group"
		aria-label={title}
		bind:this={rootEl}
	>
		{#if fitContent}
			<div
				class="dn-vc__ruler"
				style:height
				aria-hidden="true"
				bind:clientHeight={rulerHeight}
			></div>
		{/if}
		{#if surface === 'plain'}
			{@render body()}
		{:else}
			<Card variant={surface} padding="none" class="dn-vc__stock">
				{@render body()}
			</Card>
		{/if}
	</div>
{/if}
