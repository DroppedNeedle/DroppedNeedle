<!--
	The setup checklist row's body: each step, done or not, and the way into
	the setup guide. The row's value says what is left.
-->
<script lang="ts">
	import { Circle, CircleCheck } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import type { SetupChecklist } from './setupChecklist.svelte';

	let { checklist }: { checklist: SetupChecklist } = $props();
</script>

<ul class="flex flex-col gap-2">
	{#each checklist.items as item (item.label)}
		<li class="flex items-center gap-2 text-sm">
			{#if item.done}
				<CircleCheck class="size-4 shrink-0 text-success" aria-hidden="true" />
				<span class="sr-only">Done:</span>
			{:else}
				<Circle class="size-4 shrink-0 text-muted" aria-hidden="true" />
				<span class="sr-only">To do:</span>
			{/if}
			<span class={item.optional && !item.done ? 'text-muted' : ''}>{item.label}</span>
			{#if item.optional}<StatusChip tone="neutral">Optional</StatusChip>{/if}
		</li>
	{/each}
</ul>
<div>
	<Button variant="outline" size="sm" href={withBasePath('/settings/setup')}>
		Open setup guide
	</Button>
</div>
