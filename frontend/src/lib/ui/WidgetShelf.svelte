<!--
	A shelf inside a Board widget, laid out for the widget's look: in the
	narrow look a numbered list of 3, 5 or 8 rows for 1, 2 or 3 rows; with
	one row a strip of `across` tiles that scrolls sideways; with 2 or 3 rows
	a grid of that many rows and nothing to scroll. The caller draws a tile
	(`tile`) and a list row (`row`, usually a `ShelfRow`); the shelf picks
	which and how many. Replaces a widget's own list, strip and grid.
-->
<script lang="ts" generics="T">
	import type { Snippet } from 'svelte';
	import HorizontalCarousel from './HorizontalCarousel.svelte';
	import type { BoardLook } from './board/layout';

	interface Props {
		items: readonly T[];
		key: (item: T, index: number) => string;
		look: BoardLook;
		rows: number;
		/** Tiles across the widget; the board's `perRow`, or fewer for wide tiles. */
		across: number;
		tile: Snippet<[T, number]>;
		row: Snippet<[T, number]>;
		/** Use the list in the medium look too (track rows). */
		listInMedium?: boolean;
		/** The list's rows for 1, 2 and 3 rows. */
		listRows?: readonly number[];
		/** Names the list or grid for screen readers. */
		label?: string;
	}

	let {
		items,
		key,
		look,
		rows,
		across,
		tile,
		row,
		listInMedium = false,
		listRows = [3, 5, 8],
		label
	}: Props = $props();

	const listed = $derived(look === 'narrow' || (listInMedium && look === 'medium'));
	const count = $derived(listRows[Math.min(Math.max(rows, 1), listRows.length) - 1] ?? 3);
</script>

{#if listed}
	<ol class="dn-shelf-list" aria-label={label}>
		{#each items.slice(0, count) as item, i (key(item, i))}
			{@render row(item, i)}
		{/each}
	</ol>
{:else if rows > 1}
	<ul class="dn-shelf-grid" style:--dn-per={across} aria-label={label}>
		{#each items.slice(0, across * rows) as item, i (key(item, i))}
			<li class="min-w-0">{@render tile(item, i)}</li>
		{/each}
	</ul>
{:else}
	<div class="dn-shelf-strip" style:--dn-per={across}>
		<HorizontalCarousel class="-mx-4 px-4 pb-2 sm:mx-0 sm:px-0">
			{#each items as item, i (key(item, i))}
				<div class="dn-board-tile shrink-0">{@render tile(item, i)}</div>
			{/each}
		</HorizontalCarousel>
	</div>
{/if}

<style>
	/* one track no wider than the widget, so a long row truncates inside it */
	.dn-shelf-list {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 0.25rem;
	}

	.dn-shelf-grid {
		display: grid;
		grid-template-columns: repeat(var(--dn-per, 3), minmax(0, 1fr));
		gap: 1.25rem 1rem;
	}

	.dn-shelf-strip {
		--dn-cover: calc((100cqw - (var(--dn-per) - 1) * 1rem) / var(--dn-per));
	}
</style>
