<!--
	A table's column heading, for a table built from `role="row"` grids. With
	`onsort` the label is a button that sorts the table by the column: an
	arrow shows the order it is sorted in, or a faint double arrow while it
	is sorted by another column, and `aria-sort` says the same. The button
	is 44px tall, the touch target, so the heading row is at least that.
	Without `onsort` the label is plain text.
-->
<script lang="ts">
	import { ArrowDown, ArrowUp, ArrowUpDown } from 'lucide-svelte';

	interface Props {
		label: string;
		/** The order the table is sorted in by this column; unset while sorted by another. */
		order?: 'asc' | 'desc';
		/** Sorts the table by this column. Leave unset for a column that does not sort. */
		onsort?: () => void;
		/** Layout only: alignment, width. */
		class?: string;
	}

	let { label, order, onsort, class: className = '' }: Props = $props();
</script>

<div
	role="columnheader"
	aria-sort={order === 'asc' ? 'ascending' : order === 'desc' ? 'descending' : undefined}
	class="flex min-w-0 items-center {className}"
>
	{#if onsort}
		<button
			type="button"
			class="inline-flex min-h-11 max-w-full items-center gap-1 text-left font-semibold hover:underline"
			onclick={onsort}
		>
			<span class="truncate">{label}</span>
			{#if order === 'asc'}
				<ArrowUp class="size-3 shrink-0" aria-hidden="true" />
			{:else if order === 'desc'}
				<ArrowDown class="size-3 shrink-0" aria-hidden="true" />
			{:else}
				<ArrowUpDown class="size-3 shrink-0 text-muted" aria-hidden="true" />
			{/if}
		</button>
	{:else}
		<span class="truncate font-semibold">{label}</span>
	{/if}
</div>
