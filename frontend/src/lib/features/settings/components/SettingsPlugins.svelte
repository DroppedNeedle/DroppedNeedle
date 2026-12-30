<!--
	Settings > Plugins as two rows that open by themselves: the installed
	plugins, each with its settings (saved with the page, named by the plugin
	in its bar), and installing one from GitHub, which asks before it writes
	anything.
-->
<script lang="ts">
	import { TriangleAlert } from 'lucide-svelte';
	import { getPluginsQuery } from '$lib/features/settings/queries/plugins/PluginQueries.svelte';
	import Card from '$lib/ui/Card.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import PluginCard from './PluginCard.svelte';
	import PluginInstall from './PluginInstall.svelte';
	import SettingsPageBar from './SettingsPageBar.svelte';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import SettingsRow from './SettingsRow.svelte';
	import SettingsValue from './SettingsValue.svelte';
	import { createSettingsPage } from './settingsPage.svelte';

	const page = createSettingsPage('plugins');
	const pluginsQuery = getPluginsQuery();
	const plugins = $derived(pluginsQuery.data?.plugins);
	const broken = $derived(
		(plugins ?? []).filter((plugin) => plugin.error || plugin.runtime?.state === 'failed')
	);
</script>

<div class="flex flex-col gap-4">
	<SettingsPaneHeader page="plugins" />

	<div class="dn-set-rows">
		<SettingsRow
			block="installed-plugins"
			chip={broken.length > 0 ? { label: 'Needs you', tone: 'warning' } : null}
		>
			{#snippet value()}
				<SettingsValue
					loading={!plugins && !pluginsQuery.isError}
					failed={!plugins && pluginsQuery.isError}
					text={broken.length > 0
						? `${broken.map((plugin) => plugin.display_name).join(', ')} not working`
						: plugins?.length
							? plugins.map((plugin) => plugin.display_name).join(', ')
							: 'None'}
				/>
			{/snippet}
			<QueryBoundary
				query={pluginsQuery}
				what="the plugins"
				isEmpty={(data) => data.plugins.length === 0}
			>
				{#snippet empty()}
					<p class="text-sm text-muted">
						No plugins yet. Install one below, or drop a folder into <code>plugins/</code> and reload.
					</p>
				{/snippet}
				{#snippet children(data)}
					<div class="divide-y divide-line">
						{#each data.plugins as plugin (plugin.name)}
							<PluginCard {plugin} />
						{/each}
					</div>
				{/snippet}
			</QueryBoundary>
		</SettingsRow>
		<SettingsRow block="install-plugin">
			{#snippet value()}
				<SettingsValue text="From a GitHub repository" />
			{/snippet}
			<Card variant="note" tone="warning" padding="sm">
				<p class="flex items-start gap-2 text-sm">
					<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
					<span>
						A plugin runs as its own program with the same file and network access as DroppedNeedle.
						It is not sandboxed: only install ones you trust.
					</span>
				</p>
			</Card>
			<PluginInstall />
		</SettingsRow>
	</div>

	<SettingsPageBar {page} />
</div>
