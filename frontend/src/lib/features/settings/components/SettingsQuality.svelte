<!--
	Settings > Quality and upgrades as folded rows with one save for the page:
	the download policy across four rows (quality, upgrades, picking a copy,
	download behaviour) and failed requests. The policy's storage cap is on
	Library and its default limits on Users; a save here sends those as last
	read.
-->
<script lang="ts">
	import { getWantedSettingsQuery } from '$lib/features/downloads/queries/DownloadClientsQueries.svelte';
	import { PRESETS, PRESET_KEYS, SEARCH_REVIEW_OPTIONS } from './acquisition/qualityRecipeModel';
	import { presetMatches, recipeEntrySummary } from './acquisition/qualityRecipeModel';
	import { createDownloadPolicy } from './downloadPolicy.svelte';
	import { QUALITY_TIERS } from './qualityTiers';
	import SettingsDownloadPolicy from './SettingsDownloadPolicy.svelte';
	import SettingsPageBar from './SettingsPageBar.svelte';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import SettingsRow from './SettingsRow.svelte';
	import SettingsValue from './SettingsValue.svelte';
	import SettingsWanted from './SettingsWanted.svelte';
	import { createSettingsPage } from './settingsPage.svelte';

	const page = createSettingsPage('quality');
	const policy = createDownloadPolicy();
	const wantedQuery = getWantedSettingsQuery();

	const NOT_LOADED = { label: 'Not loaded', tone: 'error' } as const;

	const saved = $derived(policy.saved);
	const preset = $derived(
		saved ? PRESET_KEYS.find((key) => presetMatches(saved.recipe, PRESETS[key])) : undefined
	);
	const firstStep = $derived(saved?.recipe[0]);
	const tier = (key: string) => QUALITY_TIERS.find((t) => t.key === key)?.label ?? key;
	const plural = (count: number, one: string, many = `${one}s`) =>
		`${count.toLocaleString()} ${count === 1 ? one : many}`;
	const policyFailed = $derived(!saved && policy.isError);
	const activeVerificationCount = $derived.by(() => {
		if (!saved) return 0;
		return [
			saved.lossless_transcode_check,
			saved.flac_md5_check,
			saved.protect_dynamic_range
		].filter((mode) => mode !== 'off').length;
	});
</script>

<div class="flex flex-col gap-4">
	<SettingsPaneHeader page="quality" />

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
		<SettingsRow block="audio-verification" chip={policyFailed ? NOT_LOADED : null}>
			{#snippet value()}
				<SettingsValue
					loading={!saved}
					failed={policyFailed}
					text={activeVerificationCount === 0 ? 'All off' : `${activeVerificationCount} active`}
					quiet={saved && saved.protect_dynamic_range !== 'off'
						? `max -${saved.dynamic_range_drop_threshold} DR`
						: undefined}
				/>
			{/snippet}
			<SettingsDownloadPolicy {policy} part="verification" />
		</SettingsRow>
	</div>

	<div class="dn-set-rows">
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

	<SettingsPageBar {page} />
</div>
