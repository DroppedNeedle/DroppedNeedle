<script lang="ts">
	import Popover from './Popover.svelte';
	import { part } from './parts';

	let { clipped = false }: { clipped?: boolean } = $props();
</script>

<div class:clipped data-part={clipped ? part('page') : undefined}>
	<Popover label="Filter" title="Filters" count={1} class="w-fit">
		{#snippet children(close)}
			<input aria-label="Minimum" />
			<button type="button" onclick={close}>Done</button>
		{/snippet}
	</Popover>
	<button type="button">Next on the page</button>
</div>

<style>
	.clipped {
		margin-left: 15rem;
		overflow-x: clip;
	}
</style>
