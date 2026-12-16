<!--
	The Plugin sources row: the download sources plugins add, with their
	health. They are set up in Plugins and join the order above.
-->
<script lang="ts">
	import { Puzzle } from 'lucide-svelte';
	import { getPluginSourcesQuery } from '$lib/features/settings/queries/plugins/PluginSourceQueries.svelte';
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import PluginHealthBadge from './PluginHealthBadge.svelte';

	const sourcesQuery = getPluginSourcesQuery();
</script>

<QueryBoundary query={sourcesQuery} what="the plugin sources">
	{#snippet children(data)}
		{#if data.sources.length === 0}
			<p class="text-sm text-muted">
				No plugin sources installed.
				<a href={settingsHref('installed-plugins')} class="link">Plugins</a>
			</p>
		{:else}
			<ul class="flex flex-col gap-2">
				{#each data.sources as source (source.key)}
					<li
						class="flex flex-wrap items-center gap-x-3 gap-y-2 rounded-box border border-line bg-base-100 p-2.5"
					>
						<Puzzle class="size-4 shrink-0 text-muted" aria-hidden="true" />
						<span class="min-w-0 flex-1 basis-40">
							<span class="block truncate font-medium">{source.display_name || source.key}</span>
							{#if source.health_message}
								<span class="block truncate text-xs text-muted">{source.health_message}</span>
							{/if}
						</span>
						{#if !source.configured && source.health !== 'unknown'}
							<StatusChip tone="neutral">Not configured</StatusChip>
						{/if}
						<PluginHealthBadge health={source.health} />
						<a href={settingsHref('installed-plugins')} class="link text-sm whitespace-nowrap">
							Configure in Plugins
						</a>
					</li>
				{/each}
			</ul>
		{/if}
	{/snippet}
</QueryBoundary>
