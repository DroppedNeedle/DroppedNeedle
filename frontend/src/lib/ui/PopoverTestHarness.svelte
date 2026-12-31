<script lang="ts">
	import Popover from './Popover.svelte';

	let { clipped = false, onclose = undefined }: { clipped?: boolean; onclose?: () => void } =
		$props();
</script>

<div class={clipped ? 'ml-60 overflow-x-clip' : undefined} data-testid="clip">
	<button type="button" class="block">Outside the popover</button>
	<Popover label="Filter" title="Filters" count={1} class="w-fit" {onclose}>
		{#snippet children(close)}
			<input aria-label="Minimum" />
			<button type="button" onclick={close}>Done</button>
		{/snippet}
	</Popover>
	<button type="button">Next on the page</button>
</div>
