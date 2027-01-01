<script lang="ts">
	import { Tag } from 'lucide-svelte';
	import { getLabelSearchQuery } from '../queries/LabelQueries.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import Button from '$lib/ui/Button.svelte';
	import SectionHead from '$lib/ui/SectionHead.svelte';
	import Card from '$lib/ui/Card.svelte';
	import { withBasePath } from '$lib/utils/basePath';

	let { query, compact = false }: { query: string; compact?: boolean } = $props();
	const labels = getLabelSearchQuery(() => query);
	const items = $derived(labels.data?.pages.flatMap((page) => page.items) ?? []);
	const shown = $derived(compact ? items.slice(0, 6) : items);
</script>

<section aria-label="Label search results">
	<SectionHead
		title="Labels"
		href={compact && items.length > 0
			? withBasePath(`/search/labels?q=${encodeURIComponent(query)}`)
			: null}
		moreLabel="View more"
	/>
	<QueryBoundary query={labels} what="labels">
		{#if shown.length === 0}
			<EmptyState
				icon={Tag}
				title="No labels found"
				description="Try another label name or spelling."
			/>
		{:else}
			<div class="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
				{#each shown as label (label.id)}
					<Card>
						<a
							class="block min-h-11 font-display text-2xl text-title hover:underline"
							href={withBasePath(`/labels/${label.id}`)}
						>
							{label.name}
						</a>
						<p class="font-mono text-xs text-muted">
							{[label.country, label.disambiguation].filter(Boolean).join(' · ') || 'Record label'}
						</p>
					</Card>
				{/each}
			</div>
			{#if !compact && labels.hasNextPage}
				<Button
					class="mt-5"
					loading={labels.isFetchingNextPage}
					onclick={() => labels.fetchNextPage()}
				>
					More labels
				</Button>
			{/if}
		{/if}
	</QueryBoundary>
</section>
