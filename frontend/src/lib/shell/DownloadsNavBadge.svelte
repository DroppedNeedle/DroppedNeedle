<script lang="ts">
	import { getDownloadActivitySummaryQuery } from '$lib/features/downloads/queries/DownloadQueries.svelte';

	const query = getDownloadActivitySummaryQuery();
	const count = $derived(query.data?.active_count ?? 0);
	// Shown only while nothing is active: one number, one badge.
	const held = $derived(query.data?.held_count ?? 0);
</script>

{#if count > 0}
	<span
		class="pointer-events-none absolute -top-2 -right-2 inline-flex h-[1.125rem] min-w-[1.125rem] items-center justify-center rounded-full bg-action px-1 text-xs leading-none font-bold text-action-content tabular-nums"
		aria-label="{count} active downloads"
	>
		{count}
	</span>
{:else if held > 0}
	<span
		class="pointer-events-none absolute -top-2 -right-2 inline-flex h-[1.125rem] min-w-[1.125rem] items-center justify-center rounded-full bg-info px-1 text-xs leading-none font-bold text-info-content tabular-nums"
		aria-label="{held} held for you to check"
	>
		{held}
	</span>
{/if}
