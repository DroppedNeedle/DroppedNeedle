<script lang="ts">
	import { ArrowDown, ArrowUp, ArrowUpDown } from 'lucide-svelte';

	interface Props {
		label: string;
		order?: 'asc' | 'desc';
		onSort?: () => void;
	}

	let { label, order, onSort }: Props = $props();
</script>

<div
	role="columnheader"
	aria-sort={order === 'asc' ? 'ascending' : order === 'desc' ? 'descending' : undefined}
	class="min-w-0"
>
	{#if onSort}
		<button
			type="button"
			class="inline-flex max-w-full items-center gap-1 text-left font-semibold hover:underline"
			onclick={onSort}
		>
			<span class="truncate">{label}</span>
			{#if order === 'asc'}
				<ArrowUp size={12} class="shrink-0" aria-hidden="true" />
			{:else if order === 'desc'}
				<ArrowDown size={12} class="shrink-0" aria-hidden="true" />
			{:else}
				<ArrowUpDown size={12} class="shrink-0 text-muted" aria-hidden="true" />
			{/if}
		</button>
	{:else}
		<span class="block truncate">{label}</span>
	{/if}
</div>
