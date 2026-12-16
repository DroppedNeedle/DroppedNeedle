<!--
	Settings > Download Client as folded rows with one save for the page:
	the source order, each client, plugin sources, the download policy across
	four rows, failed requests, and the setup checklist. Each row's value
	comes from a read the page makes anyway; its body is drawn when it first
	opens. Enable switches and the order wait for Save like any other edit.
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
		getSourcePriorityQuery,
		getWantedSettingsQuery
	} from '$lib/features/downloads/queries/DownloadClientsQueries.svelte';
	import { getPluginSourcesQuery } from '$lib/features/settings/queries/plugins/PluginSourceQueries.svelte';
	import { getUsenetIndexerState } from '$lib/features/settings/queries/usenetIndexer.svelte';
	import { PRESETS, PRESET_KEYS, SEARCH_REVIEW_OPTIONS } from './acquisition/qualityRecipeModel';
	import { presetMatches, recipeEntrySummary } from './acquisition/qualityRecipeModel';
	import { createDownloadPolicy } from './downloadPolicy.svelte';
	import { deemixRow, slskdRow, usenetRow, type ClientRow } from './downloadClientRows';
	import { QUALITY_TIERS } from './qualityTiers';
	import SettingsDeemix from './SettingsDeemix.svelte';
	import SettingsDownloadClient from './SettingsDownloadClient.svelte';
	import SettingsDownloadPolicy from './SettingsDownloadPolicy.svelte';
	import SettingsNzbget from './SettingsNzbget.svelte';
	import SettingsOnboardingChecklist from './SettingsOnboardingChecklist.svelte';
	import SettingsPageBar from './SettingsPageBar.svelte';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import SettingsPluginSources from './SettingsPluginSources.svelte';
	import SettingsRow from './SettingsRow.svelte';
	import SettingsSabnzbd from './SettingsSabnzbd.svelte';
	import SettingsSourcePriority from './SettingsSourcePriority.svelte';
	import SettingsValue from './SettingsValue.svelte';
	import SettingsWanted from './SettingsWanted.svelte';
	import { createSettingsPage } from './settingsPage.svelte';
	import { createSetupChecklist } from './setupChecklist.svelte';

	const page = createSettingsPage('download-client');
	const policy = createDownloadPolicy();
	const checklist = createSetupChecklist();

	const slskdConfig = getDownloadClientConfigQuery();
	const slskdStatus = getDownloadClientStatusQuery();
	const sabConfig = getSabnzbdConfigQuery();
	const sabStatus = getSabnzbdStatusQuery();
	const nzbgetConfig = getNzbgetConfigQuery();
	const nzbgetStatus = getNzbgetStatusQuery();
	const deemixConfig = getDeemixConfigQuery();
	const deemixStatus = getDeemixStatusQuery();
	const priorityQuery = getSourcePriorityQuery();
	const pluginsQuery = getPluginSourcesQuery();
	const wantedQuery = getWantedSettingsQuery();
	const indexer = getUsenetIndexerState();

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

	const saved = $derived(policy.saved);
	const preset = $derived(
		saved ? PRESET_KEYS.find((key) => presetMatches(saved.recipe, PRESETS[key])) : undefined
	);
	const firstStep = $derived(saved?.recipe[0]);
	const tier = (key: string) => QUALITY_TIERS.find((t) => t.key === key)?.label ?? key;
	const plural = (count: number, one: string, many = `${one}s`) =>
		`${count.toLocaleString()} ${count === 1 ? one : many}`;
	const policyFailed = $derived(!saved && policy.isError);

	const clientChip = (row: ClientRow | null, failed: boolean) =>
		row ? row.chip : failed ? NOT_LOADED : null;
</script>

{#snippet client(row: ClientRow | null, failed: boolean)}
	<SettingsValue loading={!row} {failed} text={row?.value} quiet={row?.quiet || undefined} />
{/snippet}

<div class="flex flex-col gap-4">
	<SettingsPaneHeader
		title="Download Client"
		description="What DroppedNeedle downloads from, and what it accepts."
	/>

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
		<SettingsRow block="quality" chip={policyFailed ? NOT_LOADED : null}>
			{#snippet value()}
				<SettingsValue
					loading={!saved}
					failed={policyFailed}
					text={preset
						? PRESETS[preset].label
						: firstStep
							? `${recipeEntrySummary(firstStep)} first`
							: 'No order'}
					quiet={saved ? plural(saved.recipe.length, 'step') : undefined}
				/>
			{/snippet}
			<SettingsDownloadPolicy {policy} part="quality" />
		</SettingsRow>
		<SettingsRow block="upgrades" chip={policyFailed ? NOT_LOADED : null}>
			{#snippet value()}
				{#if saved && !saved.upgrade_allowed}
					<SettingsValue text="Off" />
				{:else}
					<SettingsValue
						loading={!saved}
						failed={policyFailed}
						pills={saved && [
							{
								label: saved.background_upgrade_scan_enabled
									? `Every ${plural(saved.background_upgrade_scan_interval_hours, 'hour')}`
									: 'When you ask',
								on: true
							},
							{ label: `Until ${tier(saved.quality_cutoff)}`, on: true }
						]}
					/>
				{/if}
			{/snippet}
			<SettingsDownloadPolicy {policy} part="upgrades" />
		</SettingsRow>
		<SettingsRow block="picking-a-copy" chip={policyFailed ? NOT_LOADED : null}>
			{#snippet value()}
				<SettingsValue
					loading={!saved}
					failed={policyFailed}
					text={SEARCH_REVIEW_OPTIONS.find((o) => o.value === saved?.search_review)?.label}
				/>
			{/snippet}
			<SettingsDownloadPolicy {policy} part="picking" />
		</SettingsRow>
		<SettingsRow
			block="failed-requests"
			chip={!wantedQuery.data && wantedQuery.isError ? NOT_LOADED : null}
		>
			{#snippet value()}
				{@const wanted = wantedQuery.data}
				<SettingsValue
					loading={!wanted}
					failed={!wanted && wantedQuery.isError}
					text={wanted?.enabled ? 'Watching' : 'Off'}
					quiet={wanted?.enabled
						? wanted.auto_download_on_find
							? 'downloads a verified copy when one appears'
							: 'lists new copies to review'
						: undefined}
				/>
			{/snippet}
			<SettingsWanted />
		</SettingsRow>
		<SettingsRow block="download-behaviour" chip={policyFailed ? NOT_LOADED : null}>
			{#snippet value()}
				<SettingsValue
					loading={!saved}
					failed={policyFailed}
					text={saved ? `${saved.max_concurrent_downloads} at a time` : ''}
					quiet={saved
						? saved.auto_retry_enabled
							? `retries ${plural(saved.auto_retry_max_attempts, 'time')}`
							: 'no automatic retry'
						: undefined}
				/>
			{/snippet}
			<SettingsDownloadPolicy {policy} part="behaviour" />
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
