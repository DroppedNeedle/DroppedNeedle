<script lang="ts">
	import Popover from './Popover.svelte';

	let { clipped = false }: { clipped?: boolean } = $props();
</script>

<div class={clipped ? 'ml-60 overflow-x-clip' : undefined} data-testid="clip">
	<Popover label="Filter" title="Filters" count={1} class="w-fit">
		{#snippet children(close)}
			<input aria-label="Minimum" />
			<button type="button" onclick={close}>Done</button>
		{/snippet}
	</Popover>
	<button type="button">Next on the page</button>
</div>
