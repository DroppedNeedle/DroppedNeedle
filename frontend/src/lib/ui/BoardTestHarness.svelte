<script lang="ts">
	import { untrack } from 'svelte';
	import Board from './Board.svelte';
	import BoardCollapsibleTestItem from './BoardCollapsibleTestItem.svelte';
	import type { BoardItemMeta } from './board/layout';

	interface Props {
		items: BoardItemMeta[];
		arranging?: boolean;
		tapeLook?: 'acid' | 'inverse';
		collapsedIds?: readonly string[];
		onmount?: (id: string) => void;
		onchanged?: (items: BoardItemMeta[]) => void;
		onhidden?: (item: BoardItemMeta, index: number) => void;
		onedited?: (item: BoardItemMeta) => void;
	}

	let {
		items: initial,
		arranging = false,
		tapeLook = 'acid',
		collapsedIds = [],
		onmount,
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
	{#snippet widget({ item, look, perRow, arranging: editing })}
		<BoardCollapsibleTestItem
			id={item.id}
			title={item.title}
			{look}
			{perRow}
			arranging={editing}
			collapsed={collapsedIds.includes(item.id)}
			{onmount}
		/>
	{/snippet}
</Board>
