<script lang="ts">
	import { untrack } from 'svelte';
	import Board from './Board.svelte';
	import type { BoardItemMeta } from './board/layout';

	interface Props {
		items: BoardItemMeta[];
		arranging?: boolean;
		tapeLook?: 'acid' | 'inverse';
		onchanged?: (items: BoardItemMeta[]) => void;
		onhidden?: (item: BoardItemMeta, index: number) => void;
		onedited?: (item: BoardItemMeta) => void;
	}

	let {
		items: initial,
		arranging = false,
		tapeLook = 'acid',
		onchanged,
		onhidden,
		onedited
	}: Props = $props();

	let items = $state.raw(untrack(() => initial.slice()));
</script>

<Board
	{items}
	{arranging}
	{tapeLook}
	label="Home widgets"
	onchange={(next) => {
		items = next;
		onchanged?.(next);
	}}
	onhide={(item, index) => {
		items = items.filter((each) => each.id !== item.id);
		onhidden?.(item, index);
	}}
	onedit={onedited}
>
	{#snippet widget({ item, look, perRow, fillsRow, arranging: editing })}
		<section
			data-testid="widget-{item.id}"
			data-look={look}
			data-per-row={perRow}
			data-fills={fillsRow}
			data-arranging={editing}
		>
			<h2>{item.title}</h2>
			<button type="button">Play {item.title}</button>
		</section>
	{/snippet}
</Board>
