<!--
	Settings > Sources as folded rows with one save for the page: the source
	order, each client, Usenet search and plugin sources. Each row's value
	comes from a read the page makes anyway; its body is drawn when it first
	opens. Enable switches and orders wait for Save like any other edit.
-->
<script lang="ts">
	import {
		getDownloadClientConfigQuery,
		getDownloadClientStatusQuery
	} from '$lib/features/downloads/queries/DownloadClientQueries.svelte';
	import {
		getDeemixConfigQuery,
		getDeemixStatusQuery,
		getNzbgetConfigQuery,
		getNzbgetStatusQuery,
		getSabnzbdConfigQuery,
		getSabnzbdStatusQuery,
		getSourcePriorityQuery
	} from '$lib/features/downloads/queries/DownloadClientsQueries.svelte';
	import { getPluginSourcesQuery } from '$lib/features/settings/queries/plugins/PluginSourceQueries.svelte';
	import { getUsenetIndexerState } from '$lib/features/settings/queries/usenetIndexer.svelte';
	import {
		getIndexersQuery,
		getSearchBackendQuery
	} from '$lib/features/downloads/queries/IndexerQueries.svelte';
	import { getProwlarrConfigQuery } from '$lib/features/downloads/queries/ProwlarrQueries.svelte';
	import { deemixRow, slskdRow, usenetRow, type ClientRow } from './downloadClientRows';
	import SettingsDeemix from './SettingsDeemix.svelte';
	import SettingsDownloadClient from './SettingsDownloadClient.svelte';
	import SettingsIndexers from './SettingsIndexers.svelte';
	import SettingsNzbget from './SettingsNzbget.svelte';
	import SettingsOnboardingChecklist from './SettingsOnboardingChecklist.svelte';
	import SettingsPageBar from './SettingsPageBar.svelte';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import SettingsPluginSources from './SettingsPluginSources.svelte';
	import SettingsRow from './SettingsRow.svelte';
	import SettingsSabnzbd from './SettingsSabnzbd.svelte';
	import SettingsSourcePriority from './SettingsSourcePriority.svelte';
	import SettingsValue from './SettingsValue.svelte';
	import { createSettingsPage } from './settingsPage.svelte';
	import { createSetupChecklist } from './setupChecklist.svelte';

	const page = createSettingsPage('sources');
	const checklist = createSetupChecklist();

	// The saved settings first: each row's value comes from them. The live
	// statuses and plugin health, which can take seconds, only add chips.
	const slskdConfig = getDownloadClientConfigQuery();
	const sabConfig = getSabnzbdConfigQuery();
	const nzbgetConfig = getNzbgetConfigQuery();
	const deemixConfig = getDeemixConfigQuery();
	const priorityQuery = getSourcePriorityQuery();
	const indexersQuery = getIndexersQuery();
	const backendQuery = getSearchBackendQuery();
	const prowlarrQuery = getProwlarrConfigQuery();
	const indexer = getUsenetIndexerState();
	const slskdStatus = getDownloadClientStatusQuery();
	const sabStatus = getSabnzbdStatusQuery();
	const nzbgetStatus = getNzbgetStatusQuery();
	const deemixStatus = getDeemixStatusQuery();
	const pluginsQuery = getPluginSourcesQuery();

	const NOT_LOADED = { label: 'Not loaded', tone: 'error' } as const;
	const NEEDS_YOU = { label: 'Needs you', tone: 'warning' } as const;

	const hasIndexer = $derived(indexer.loading ? null : indexer.hasIndexer);
	const slskd = $derived(slskdRow(slskdConfig.data, slskdStatus.data));
	const sab = $derived(usenetRow(sabConfig.data, sabStatus.data, hasIndexer));
	const nzbget = $derived(usenetRow(nzbgetConfig.data, nzbgetStatus.data, hasIndexer));
	const deemix = $derived(deemixRow(deemixConfig.data, deemixStatus.data));

	// Which sources are switched on, for the order's pills.
	const switchedOn = (config: { enabled: boolean; url: string } | undefined) =>
		Boolean(config?.enabled && config.url.trim());
	const on = $derived<Record<string, boolean>>({
		soulseek: switchedOn(slskdConfig.data),
		usenet: switchedOn(sabConfig.data) || switchedOn(nzbgetConfig.data),
		deezer: switchedOn(deemixConfig.data)
	});
	const pluginNames = $derived(
		Object.fromEntries(
			(pluginsQuery.data?.sources ?? []).map((source) => [
				source.key,
				source.display_name || source.key
			])
		)
	);
	const order = $derived.by(() => {
		const saved = priorityQuery.data?.order;
		if (!priorityQuery.data) return undefined;
		const keys = saved ?? ['soulseek', 'usenet', 'deezer'];
		return keys.map((key) => ({
			label:
				key === 'soulseek'
					? 'Soulseek'
					: key === 'usenet'
						? 'Usenet'
						: key === 'deezer'
							? 'Deezer'
							: (pluginNames[key] ?? key),
			on:
				key in on
					? on[key]
					: (pluginsQuery.data?.sources.find((s) => s.key === key)?.configured ?? false)
		}));
	});
	const sickPlugins = $derived(
		(pluginsQuery.data?.sources ?? []).filter(
			(s) => s.health === 'error' || s.health === 'degraded'
		)
	);

	// What Usenet searches go through, from the reads the row's body makes too.
	const search = $derived.by(() => {
		// All three are read before any return: a query first read after its answer
		// has landed is not told about it.
		const backend = backendQuery.data?.backend;
		const list = indexersQuery.data;
		const prowlarr = prowlarrQuery.data;
		if (!backend) return null;
		if (backend === 'prowlarr') {
			if (!prowlarr) return null;
			return {
				text: 'Prowlarr',
				quiet: !prowlarr.url.trim() ? 'not set up' : prowlarr.enabled ? prowlarr.url : 'off'
			};
		}
		if (!list) return null;
		const on = list.filter((entry) => entry.enabled).length;
		return {
			text: 'Own list',
			quiet:
				list.length === 0
					? 'no indexers yet'
					: `${on.toLocaleString()} of ${list.length.toLocaleString()} ${list.length === 1 ? 'indexer' : 'indexers'} on`
		};
	});
	const searchFailed = $derived(
		!search && (backendQuery.isError || indexersQuery.isError || prowlarrQuery.isError)
	);

	const clientChip = (row: ClientRow | null, failed: boolean) =>
		row ? row.chip : failed ? NOT_LOADED : null;
</script>

{#snippet client(row: ClientRow | null, failed: boolean)}
	<SettingsValue loading={!row} {failed} text={row?.value} quiet={row?.quiet || undefined} />
{/snippet}

<div class="flex flex-col gap-4">
	<SettingsPaneHeader page="sources" />

	<div class="dn-set-rows">
		<SettingsRow block="source-order" chip={!order && priorityQuery.isError ? NOT_LOADED : null}>
			{#snippet value()}
				<SettingsValue
					loading={!order}
					failed={!order && priorityQuery.isError}
					pills={order}
					between="then"
				/>
			{/snippet}
			<SettingsSourcePriority />
		</SettingsRow>
	</div>

	<div class="dn-set-rows">
		<SettingsRow block="slskd" chip={clientChip(slskd, slskdConfig.isError)}>
			{#snippet value()}{@render client(slskd, slskdConfig.isError)}{/snippet}
			<SettingsDownloadClient />
		</SettingsRow>
		<SettingsRow block="sabnzbd" chip={clientChip(sab, sabConfig.isError)}>
			{#snippet value()}{@render client(sab, sabConfig.isError)}{/snippet}
			<SettingsSabnzbd />
		</SettingsRow>
		<SettingsRow block="nzbget" chip={clientChip(nzbget, nzbgetConfig.isError)}>
			{#snippet value()}{@render client(nzbget, nzbgetConfig.isError)}{/snippet}
			<SettingsNzbget />
		</SettingsRow>
		<SettingsRow block="deemix" chip={clientChip(deemix, deemixConfig.isError)}>
			{#snippet value()}{@render client(deemix, deemixConfig.isError)}{/snippet}
			<SettingsDeemix />
		</SettingsRow>
	</div>

	<div class="dn-set-rows">
		<SettingsRow block="usenet-search" chip={searchFailed ? NOT_LOADED : null}>
			{#snippet value()}
				<SettingsValue
					loading={!search && !searchFailed}
					failed={searchFailed}
					text={search?.text}
					quiet={search?.quiet}
				/>
			{/snippet}
			<SettingsIndexers />
		</SettingsRow>
		<SettingsRow
			block="plugin-sources"
			chip={sickPlugins.length > 0
				? NEEDS_YOU
				: !pluginsQuery.data && pluginsQuery.isError
					? NOT_LOADED
					: null}
		>
			{#snippet value()}
				{@const sources = pluginsQuery.data?.sources ?? []}
				<SettingsValue
					loading={!pluginsQuery.data}
					failed={!pluginsQuery.data && pluginsQuery.isError}
					text={sickPlugins.length > 0
						? `${sickPlugins.map((s) => s.display_name || s.key).join(', ')} not working`
						: sources.length === 0
							? 'None installed'
							: sources.map((s) => s.display_name || s.key).join(', ')}
				/>
			{/snippet}
			<SettingsPluginSources />
		</SettingsRow>
	</div>

	<div class="dn-set-rows">
		<SettingsRow
			block="setup-checklist"
			chip={checklist.ready && checklist.next ? NEEDS_YOU : null}
		>
			{#snippet value()}
				<SettingsValue
					loading={!checklist.ready}
					text={checklist.next ? checklist.next.label : 'Done'}
					quiet={`${checklist.doneCount} of ${checklist.items.length}`}
				/>
			{/snippet}
			<SettingsOnboardingChecklist {checklist} />
		</SettingsRow>
	</div>

	<SettingsPageBar {page} />
</div>
