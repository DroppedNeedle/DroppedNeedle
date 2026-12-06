<!--
	The Studio's plate: the card in the proof at its true size, drawn by the
	same renderer as Home. Each block is a button that selects it, ringed
	while selected; under the proof its tape names it beside Move up, Move
	down and Delete. A block dragged from Add drops where the acid bar
	shows. Under the mat, an ink tape says how many blocks this size hides.
-->
<script lang="ts">
	import { tick } from 'svelte';
	import { ArrowDown, ArrowUp, Trash2 } from 'lucide-svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Tape from '$lib/ui/Tape.svelte';
	import Proof from '../make/Proof.svelte';
	import type { ProofView } from '../make/proof';
	import VisualCard from '../visual/VisualCard.svelte';
	import { headlineText, kickerText } from '../visual/blockData';
	import type { VisualData } from '../visual/data.svelte';
	import {
		BLOCK_LABELS,
		sourceById,
		type BlockPlace,
		type VisualBlock,
		type VisualBlockKind,
		type VisualSource
	} from '../visual/document';
	import { samePlace, type VisualEditor } from '../visual/editor';
	import { breakpointOf, hiddenLine } from '../visual/layout';
	import { emptyLine } from '../visual/sources';
	import { UNTITLED } from './copy';
	import { blockKey } from './keyboard';
	import { BLOCK_DRAG, type StudioDraft } from './studio.svelte';

	interface Props {
		draft: StudioDraft;
		data: VisualData;
		view: ProofView;
		/** Widths the card's stock allows. */
		sizes: readonly ('quarter' | 'half' | 'three_quarter' | 'full')[];
		strip?: boolean;
		/** Blocks this size hides. */
		hidden?: number;
		/** A block was picked on the plate. */
		onpick?: () => void;
		/** The selected block's tape and buttons under the proof; a phone's slips have their own. */
		tools?: boolean;
	}

	let {
		draft,
		data,
		view = $bindable(),
		sizes,
		strip = true,
		hidden = $bindable(0),
		onpick,
		tools = true
	}: Props = $props();

	let insert = $state<BlockPlace | null>(null);
	let empty = $state<VisualSource | null>(null);
	let root = $state<HTMLElement | null>(null);

	const KINDS = new Set(Object.keys(BLOCK_LABELS));
	const isKind = (value: string): value is VisualBlockKind => KINDS.has(value);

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

	const editor: VisualEditor = {
		get selected() {
			return draft.selected;
		},
		get lifted() {
			return draft.lifted;
		},
		get insert() {
			return insert;
		},
		select(id) {
			draft.select(id);
			onpick?.();
		},
		keydown(event, id) {
			if (!blockKey(event, id, draft)) return;
			if (event.key === 'Enter' && draft.lifted === null) onpick?.();
			event.preventDefault();
			event.stopPropagation();
			focusBlock(id);
		},
		dragover(event, place) {
			if (!event.dataTransfer?.types.includes(BLOCK_DRAG)) return;
			event.preventDefault();
			event.dataTransfer.dropEffect = 'copy';
			if (!samePlace(insert, place)) insert = place;
		},
		drop(event, place) {
			insert = null;
			const kind = event.dataTransfer?.getData(BLOCK_DRAG) ?? '';
			if (!isKind(kind)) return;
			event.preventDefault();
			draft.add(kind, place);
		},
		dragleave() {
			insert = null;
		},
		name
	};

	const at = $derived(breakpointOf(view.width, view.phone));
</script>

<div class="dn-studio-plate" bind:this={root}>
	<Proof bind:view {sizes} rows={[1, 2, 3]} {strip}>
		{#snippet plate(box, shown)}
			<VisualCard
				definition={draft.definition}
				title={draft.title || UNTITLED}
				stock={draft.stock}
				width={shown.width}
				look={box.look}
				phone={shown.phone}
				height="{box.h}px"
				{data}
				{editor}
				onstate={(state) => {
					hidden = state.hidden;
					empty = state.empty;
				}}
			/>
		{/snippet}
		{#snippet foot()}
			<span class="dn-studio-plate__foot">
				{#if hidden > 0}
					<Tape look="ink" size="sm">{hiddenLine(hidden, at)}</Tape>
				{/if}
				{#if empty}
					<span>Shows "{emptyLine(empty)}" on Home while its source is empty.</span>
				{/if}
			</span>
		{/snippet}
	</Proof>
	{#if tools && draft.block}
		{@const block = draft.block}
		{@const label = BLOCK_LABELS[block.kind]}
		<div class="dn-studio-sel" role="group" aria-label="Selected block">
			<Tape look="ink" size="sm">{label}</Tape>
			<span class="dn-studio-sel__tools">
				<IconButton
					variant="ghost"
					size="sm"
					icon={ArrowUp}
					label="Move {label} up"
					onclick={() => draft.move(block.id, -1)}
				/>
				<IconButton
					variant="ghost"
					size="sm"
					icon={ArrowDown}
					label="Move {label} down"
					onclick={() => draft.move(block.id, 1)}
				/>
				<IconButton
					variant="ghost"
					size="sm"
					icon={Trash2}
					label="Delete {label}"
					onclick={() => draft.remove(block.id)}
				/>
			</span>
		</div>
	{/if}
</div>

<style>
	.dn-studio-plate__foot {
		display: inline-flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem;
	}
	.dn-studio-plate {
		display: grid;
		gap: 0.5rem;
	}
	.dn-studio-sel {
		display: flex;
		align-items: center;
		gap: 0.5rem;
	}
	.dn-studio-sel__tools {
		display: inline-flex;
		gap: 0.125rem;
	}
</style>
