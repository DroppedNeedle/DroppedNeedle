<!--
	A table's Columns menu: a tick for each column, shown or hidden. The
	columns keep the order of `labels`.
-->
<script module lang="ts">
	/**
	 * The columns a saved list names, in the order of `labels`: `defaults`
	 * while nothing is saved, and none for a saved list naming none.
	 */
	export function readColumns<Column extends string>(
		saved: string | null,
		labels: Record<Column, string>,
		defaults: Column[]
	): Column[] {
		const chosen: string[] = saved === null ? defaults : saved.split(',');
		return (Object.keys(labels) as Column[]).filter((column) => chosen.includes(column));
	}
</script>

<script lang="ts" generics="Column extends string">
	import { Columns3 } from 'lucide-svelte';
	import Popover from '$lib/ui/Popover.svelte';

	interface Props {
		title: string;
		labels: Partial<Record<Column, string>>;
		selected: Column[];
		onchange: (columns: Column[]) => void;
	}

	let { title, labels, selected, onchange }: Props = $props();
	const columns = $derived(Object.keys(labels) as Column[]);

	function toggle(column: Column): void {
		onchange(
			columns.filter((id) => (id === column ? !selected.includes(id) : selected.includes(id)))
		);
	}
</script>

<Popover label="Columns" {title} icon={Columns3} look="icon">
	{#each columns as column (column)}
		<label class="flex min-h-11 items-center gap-2 text-sm">
			<input
				type="checkbox"
				class="checkbox checkbox-sm"
				checked={selected.includes(column)}
				onchange={() => toggle(column)}
			/>
			{labels[column]}
		</label>
	{/each}
</Popover>
