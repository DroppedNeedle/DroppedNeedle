<script lang="ts">
	import { onDestroy, onMount } from 'svelte';
	import { useBoardSlotCollapse } from './board/BoardSlot.svelte';

	interface Props {
		id: string;
		title: string;
		look: string;
		perRow: number;
		arranging: boolean;
		collapsed?: boolean;
		onmount?: (id: string) => void;
	}

	let { id, title, look, perRow, arranging, collapsed = false, onmount }: Props = $props();

	const setCollapsed = useBoardSlotCollapse();

	onMount(() => {
		onmount?.(id);
	});

	$effect(() => {
		setCollapsed?.(!arranging && collapsed);
	});

	onDestroy(() => {
		setCollapsed?.(false);
	});
</script>

<section
	data-testid="widget-{id}"
	data-look={look}
	data-per-row={perRow}
	data-arranging={arranging}
>
	<h2>{title}</h2>
	<button type="button">Play {title}</button>
</section>
