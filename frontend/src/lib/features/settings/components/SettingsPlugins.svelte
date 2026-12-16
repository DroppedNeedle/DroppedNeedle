<script lang="ts">
	import { settingsBlock } from './settingsLanding';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import { getPluginsQuery } from '$lib/features/settings/queries/plugins/PluginQueries.svelte';
	import Card from '$lib/ui/Card.svelte';
	import PluginCard from './PluginCard.svelte';
	import PluginInstall from './PluginInstall.svelte';

	const pluginsQuery = getPluginsQuery();
	const plugins = $derived(pluginsQuery.data?.plugins ?? []);
</script>

<div class="space-y-5">
	<SettingsPaneHeader
		title="Plugins"
		description="Plugins add download sources, scrobble webhooks, streaming and more. Each one runs as its own program on your server, with the same file and network access as DroppedNeedle. It is not sandboxed: only install plugins you trust. See PLUGINS.md in the repository."
	/>
	<Card {@attach settingsBlock('installed-plugins')}>
		<PluginInstall />

		{#if pluginsQuery.isLoading}
			<div class="skeleton h-20 w-full rounded-xl"></div>
		{:else if plugins.length === 0}
			<p class="py-4 text-sm text-muted">
				No plugins yet. Install one above, or drop a folder into <code>plugins/</code> and reload.
			</p>
		{:else}
			<div class="space-y-4 pt-2">
				{#each plugins as plugin (plugin.name)}
					<PluginCard {plugin} />
				{/each}
			</div>
		{/if}
	</Card>
</div>
