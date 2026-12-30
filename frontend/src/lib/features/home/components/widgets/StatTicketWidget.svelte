<!--
	The library's numbers on paper: one figure on a ticket in the narrow
	look, two side by side in the medium look, and a till strip of up to
	four on a paper card from the wide look. Every figure comes from the one
	library stats answer the Your Music card reads too.
-->
<script lang="ts">
	import { getLibraryStatsQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
	import BarcodeTicket from '$lib/ui/BarcodeTicket.svelte';
	import Card from '$lib/ui/Card.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import ReceiptStrip from '$lib/ui/ReceiptStrip.svelte';
	import { getLayoutStatMetricsQuery } from '../../queries/widgetData.svelte';
	import { needsLayoutStatMetrics, statFigure } from '../../state/stats';
	import type { CustomWidgetProps } from './types';

	let { config, look }: CustomWidgetProps<'stat_ticket'> = $props();

	const query = getLibraryStatsQuery();
	const needsExtra = $derived(needsLayoutStatMetrics(config.metrics));
	const extraQuery = getLayoutStatMetricsQuery(() => needsExtra);
	const tickets = $derived(look === 'narrow' ? 1 : look === 'medium' ? 2 : 0);
</script>

<QueryBoundary {query} what="your library's numbers">
	{#snippet loading()}
		<div class="skeleton skeleton-shimmer h-24 w-full"></div>
	{/snippet}
	{#snippet children(stats)}
		{#if needsExtra && extraQuery.isPending}
			<div class="skeleton skeleton-shimmer h-24 w-full"></div>
		{:else}
			{@const figures = config.metrics.map((metric) =>
				statFigure(stats, metric, extraQuery.data ?? null)
			)}
			<section aria-label={config.title ?? 'Your library in numbers'}>
				{#if config.title}<h2 class="dn-stat__title">{config.title}</h2>{/if}
				{#if tickets > 0}
					<div class="dn-stat__tickets">
						{#each figures.slice(0, tickets) as entry (entry.label)}
							<BarcodeTicket
								figure={entry.figure}
								lines={[entry.label, entry.line]}
								spoken="{entry.figure} {entry.label}"
							/>
						{/each}
					</div>
				{:else}
					<Card variant="paper" padding="sm">
						<ReceiptStrip
							flat
							label="Your library in numbers"
							cells={figures.map((entry) => ({ figure: entry.figure, label: entry.label }))}
						/>
					</Card>
				{/if}
			</section>
		{/if}
	{/snippet}
</QueryBoundary>

<style>
	.dn-stat__title {
		margin-bottom: 0.75rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.14em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	/* each ticket keeps its own width; two sit side by side where they fit
	   and stack where they don't */
	.dn-stat__tickets {
		display: flex;
		flex-wrap: wrap;
		align-items: flex-start;
		gap: 1rem;
	}
</style>
