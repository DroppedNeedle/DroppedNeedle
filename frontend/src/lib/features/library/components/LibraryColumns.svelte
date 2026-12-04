<script module lang="ts">
	export function readColumns<Column extends string>(
		saved: string | null,
		labels: Record<Column, string>,
		defaults: Column[]
	): Column[] {
		if (saved === null) return defaults;
		return [...new Set(saved.split(','))].filter((column): column is Column =>
			Object.hasOwn(labels, column)
		);
	}
</script>

<script lang="ts" generics="Column extends string">
	import { ArrowDown, ArrowUp, Columns3 } from 'lucide-svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Popover from '$lib/ui/Popover.svelte';

	interface Props {
		title: string;
		labels: Record<Column, string>;
		selected: Column[];
		onchange: (columns: Column[]) => void;
	}

	let { title, labels, selected, onchange }: Props = $props();
	const options = $derived([
		...selected,
		...(Object.keys(labels) as Column[]).filter((column) => !selected.includes(column))
	]);

	function move(from: number, to: number): void {
		const next = [...selected];
		[next[from], next[to]] = [next[to], next[from]];
		onchange(next);
	}
</script>

<Popover label="Columns" {title} icon={Columns3}>
	{#each options as column, index (column)}
		{@const visible = index < selected.length}
		<div class="flex items-center gap-1">
			<label class="flex min-h-9 flex-1 items-center gap-2 text-sm">
				<input
					type="checkbox"
					class="checkbox checkbox-sm"
					checked={visible}
					onchange={() =>
						onchange(visible ? selected.filter((id) => id !== column) : [...selected, column])}
				/>
				{labels[column]}
			</label>
			{#if visible}
				<IconButton
					size="xs"
					icon={ArrowUp}
					label="Move {labels[column]} earlier"
					disabled={index === 0}
					onclick={() => move(index, index - 1)}
				/>
				<IconButton
					size="xs"
					icon={ArrowDown}
					label="Move {labels[column]} later"
					disabled={index === selected.length - 1}
					onclick={() => move(index, index + 1)}
				/>
			{/if}
		</div>
	{/each}
</Popover>
