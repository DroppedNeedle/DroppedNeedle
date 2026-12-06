<!--
	A Studio card drawn natively at one size: its stock, then its bands, each
	a grid of columns that stack where the look is too narrow for them, each
	column a stack of blocks. The plate is a fixed height; blocks that run
	past it are hidden whole from the end of each column, and the card says
	how many through `onoverset`. A card whose sources all answered nothing
	shows the empty line its sentence makes ("No 5-star jazz yet").
	While edited, every block is a button that selects it (the selected one
	ringed), columns show dashed guides and take drops, and nothing inside a
	block can be pressed.
-->
<script lang="ts">
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import type { BoardLook, BoardWidth } from '$lib/ui/board/layout';
	import type { CardStock } from '../queries/cards.svelte';
	import Block from './blocks/Block.svelte';
	import { blockDataFor, emptySource } from './blockData';
	import type { VisualData } from './data.svelte';
	import {
		allowsFull,
		type BlockPlace,
		type VisualCardDefinition,
		type VisualSource
	} from './document';
	import { samePlace, type VisualEditor } from './editor';
	import {
		BAND_GAP,
		BLOCK_GAP,
		COLUMN_GAP,
		EMPTY_BAND,
		NONE_HIDDEN,
		breakpointOf,
		layOut,
		oversetBlocks,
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
		data: VisualData;
		editor?: VisualEditor | null;
		/** How many blocks the plate hides, and the source the whole card is empty on. */
		onstate?: (state: { hidden: number; empty: VisualSource | null }) => void;
	}

	let {
		definition,
		title,
		stock,
		width,
		look,
		phone = false,
		height,
		data,
		editor = null,
		onstate
	}: Props = $props();

	const at = $derived(breakpointOf(width, phone));
	const laid = $derived(layOut(definition, look, at));
	const blocks = $derived(blockDataFor(definition, data, at, look, !editor));
	const empty = $derived(emptySource(definition, blocks));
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

	let heights = $state<Record<string, number>>({});
	let room = $state(0);

	const floorOf = (band: LaidBand) =>
		editor && band.columns.some((column) => column.length === 0) ? EMPTY_BAND : undefined;
	const hidden = $derived.by(() => {
		if (room <= 0) return NONE_HIDDEN;
		return oversetBlocks(
			laid.map((band) => ({
				min: floorOf(band),
				columns: band.columns.map((column) =>
					column.map((each) => ({ id: each.block.id, height: heights[each.block.id] ?? 0 }))
				)
			})),
			room
		);
	});
	const showEmpty = $derived(!editor && empty !== null);

	$effect(() => {
		onstate?.({ hidden: hidden.size, empty });
	});

	function measure(id: string, value: number) {
		if (heights[id] !== value) heights[id] = value;
	}

	/** The document place a drop at this point in a drawn column lands on. */
	function dropPlace(
		event: DragEvent,
		band: LaidBand,
		column: LaidBlock[],
		drawn: number
	): BlockPlace {
		const target = event.currentTarget as HTMLElement;
		const shown = Array.from(target.querySelectorAll<HTMLElement>(':scope > [data-block]')).filter(
			(node) => !node.classList.contains('is-over')
		);
		let position = shown.findIndex((node) => {
			const rect = node.getBoundingClientRect();
			return event.clientY < rect.top + rect.height / 2;
		});
		if (position < 0) position = shown.length;
		const before = shown[position]?.dataset.block;
		const laidBefore = column.find((each) => each.block.id === before);
		if (laidBefore) return { band: band.band, column: laidBefore.column, index: laidBefore.index };
		const last = column.findLast((each) => !hidden.has(each.block.id));
		if (last) return { band: band.band, column: last.column, index: last.index + 1 };
		const docColumn = band.stacked ? 0 : drawn;
		return { band: band.band, column: docColumn, index: 0 };
	}

	/** The place after a drawn column's last block, where its end bar sits. */
	function endPlace(band: LaidBand, column: LaidBlock[], drawn: number): BlockPlace {
		const last = column.findLast((each) => !hidden.has(each.block.id));
		if (last) return { band: band.band, column: last.column, index: last.index + 1 };
		return { band: band.band, column: band.stacked ? 0 : drawn, index: 0 };
	}
</script>

{#snippet body()}
	<div class="dn-vc__pad" class:is-padded={surface !== 'plain'}>
		<div
			class="dn-vc__body"
			style:--dn-vc-band-gap="{BAND_GAP}px"
			style:--dn-vc-block-gap="{BLOCK_GAP}px"
			style:--dn-vc-column-gap="{COLUMN_GAP}px"
			bind:clientHeight={room}
		>
			{#if showEmpty && empty}
				<div class="dn-vc-empty">
					<p class="dn-vc-kicker">{title}</p>
					<p class="dn-vc-empty__line">{emptyLine(empty)}</p>
					<p class="dn-vc-empty__why">Shows {sourceSummary(empty)}.</p>
				</div>
			{:else}
				{#each laid as band (band.id)}
					{@const out =
						!floorOf(band) &&
						band.columns.every((column) => column.every((each) => hidden.has(each.block.id)))}
					<div
						class="dn-vc__band"
						class:is-out={out}
						class:is-edited={Boolean(editor)}
						style:grid-template-columns={band.tracks}
						style:min-height={floorOf(band) ? `${EMPTY_BAND}px` : undefined}
					>
						{#each band.columns as column, drawn (drawn)}
							{@const end = endPlace(band, column, drawn)}
							<div
								class="dn-vc__col"
								role={editor ? 'group' : undefined}
								aria-label={editor ? 'Column' : undefined}
								class:is-guide={Boolean(editor)}
								class:is-empty={column.length === 0}
								class:is-insert-end={editor ? samePlace(editor.insert, end) : false}
								ondragover={editor
									? (event) => editor.dragover(event, dropPlace(event, band, column, drawn))
									: undefined}
								ondrop={editor
									? (event) => editor.drop(event, dropPlace(event, band, column, drawn))
									: undefined}
								ondragleave={editor ? () => editor.dragleave() : undefined}
							>
								{#each column as each (each.block.id)}
									{@const id = each.block.id}
									{@const blockData = blocks.get(id)}
									{#if blockData}
										{#if editor}
											<div
												class="dn-vc__block is-edited"
												class:is-over={hidden.has(id)}
												class:is-selected={editor.selected === id}
												class:is-lifted={editor.lifted === id}
												class:is-insert={samePlace(editor.insert, {
													band: band.band,
													column: each.column,
													index: each.index
												})}
												data-block={id}
												role="button"
												tabindex={hidden.has(id) ? -1 : 0}
												aria-pressed={editor.selected === id}
												aria-label={editor.name(each.block)}
												onclick={() => editor.select(id)}
												onkeydown={(event) => editor.keydown(event, id)}
												bind:offsetHeight={null, (value: number) => measure(id, value)}
											>
												<div class="dn-vc__inner" inert>
													<Block block={each.block} data={blockData} />
												</div>
											</div>
										{:else}
											<div
												class="dn-vc__block"
												class:is-over={hidden.has(id)}
												data-block={id}
												aria-hidden={hidden.has(id) ? 'true' : undefined}
												bind:offsetHeight={null, (value: number) => measure(id, value)}
											>
												<Block block={each.block} data={blockData} />
											</div>
										{/if}
									{/if}
								{/each}
							</div>
						{/each}
					</div>
				{/each}
			{/if}
		</div>
		{#if failed && !editor}
			<p class="dn-vc-failed" role="alert">
				Couldn't read this card's music.
				<Button variant="caps-link" size="xs" onclick={failed.retry}>Retry</Button>
			</p>
		{/if}
	</div>
{/snippet}

<div
	class="dn-vc"
	data-look={look}
	data-stock={surface}
	style:height
	role="group"
	aria-label={title}
>
	{#if surface === 'plain'}
		{@render body()}
	{:else}
		<Card variant={surface} padding="none" class="dn-vc__stock">
			{@render body()}
		</Card>
	{/if}
</div>
