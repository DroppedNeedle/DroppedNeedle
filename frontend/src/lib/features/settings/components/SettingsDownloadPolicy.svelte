<!--
	One row's part of the download policy form (downloadPolicy.svelte.ts):
	the quality order, upgrades, picking a copy, or download behaviour. The
	page makes the form once and saves it through its bar.
-->
<script lang="ts">
	import NumberField from '$lib/ui/NumberField.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import AdvancedBehaviorSection from './acquisition/AdvancedBehaviorSection.svelte';
	import AudioVerificationSection from './acquisition/AudioVerificationSection.svelte';
	import QualityOrderSection from './acquisition/QualityOrderSection.svelte';
	import {
		legacyRangeFromRecipe,
		recipeFingerprint,
		recipeFromPolicy
	} from './acquisition/qualityRecipeModel';
	import SearchReviewSection from './acquisition/SearchReviewSection.svelte';
	import UpgradesSection from './acquisition/UpgradesSection.svelte';
	import type { DownloadPolicy } from './downloadPolicy.svelte';

	interface Props {
		policy: DownloadPolicy;
		part: 'quality' | 'upgrades' | 'verification' | 'picking' | 'behaviour';
	}

	let { policy, part }: Props = $props();

	const migration = $derived(policy.saved ? recipeFromPolicy(policy.saved) : null);
	const baselineRecipe = $derived(policy.saved?.recipe ?? []);
</script>

<QueryBoundary query={policy} what="the download policy">
	{#snippet children(draft)}
		{#if part === 'quality'}
			<QualityOrderSection
				bind:qualityRecipe={draft.recipe}
				baseline={recipeFingerprint(baselineRecipe)}
				{baselineRecipe}
				migrationStatus={migration?.status ?? null}
				migrationMessage={migration?.message || null}
				saving={policy.saving}
				refused={policy.fieldError('quality_recipe', 'Quality order')}
			/>
		{:else if part === 'upgrades'}
			{@const range = legacyRangeFromRecipe(draft.recipe)}
			<UpgradesSection
				bind:upgradeAllowed={draft.upgrade_allowed}
				bind:backgroundScan={draft.background_upgrade_scan_enabled}
				bind:scanIntervalHours={draft.background_upgrade_scan_interval_hours}
				bind:maxPerRun={draft.background_upgrade_max_per_run}
				bind:qualityCutoff={draft.quality_cutoff}
				minTier={range?.quality_min ?? 'mp3_320'}
				maxTier={range?.quality_max ?? 'lossless'}
				fieldError={policy.fieldError}
			/>
		{:else if part === 'verification'}
			<AudioVerificationSection
				bind:transcodeCheck={draft.lossless_transcode_check}
				bind:flacMd5Check={draft.flac_md5_check}
				bind:protectDynamicRange={draft.protect_dynamic_range}
				bind:dynamicRangeDropThreshold={draft.dynamic_range_drop_threshold}
				fieldError={policy.fieldError}
			/>
		{:else if part === 'picking'}
			<SearchReviewSection bind:searchReview={draft.search_review} />
			{#if policy.fieldError('search_review', 'Picking a copy')}
				<p class="text-sm text-error" role="alert">
					{policy.fieldError('search_review', 'Picking a copy')}
				</p>
			{/if}
		{:else}
			<AdvancedBehaviorSection
				bind:autoAccept={draft.preflight_score_auto_accept}
				bind:manualMin={draft.preflight_score_manual_min}
				bind:maxConcurrent={draft.max_concurrent_downloads}
				bind:maxFailover={draft.max_failover_attempts}
				bind:preferredQualityWait={draft.preferred_quality_wait_minutes}
				bind:autoRetryEnabled={draft.auto_retry_enabled}
				bind:autoRetryMax={draft.auto_retry_max_attempts}
				fieldError={policy.fieldError}
			/>
			<div class="max-w-xs">
				<NumberField
					label="Usenet retention (days)"
					help="Skips Usenet releases older than this. 0 turns it off."
					size="sm"
					bind:value={draft.usenet_retention_days}
					min={0}
					max={100000}
					error={policy.fieldError('usenet_retention_days', 'Usenet retention')}
				/>
			</div>
		{/if}
	{/snippet}
</QueryBoundary>
