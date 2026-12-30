<script lang="ts">
	import NumberField from '$lib/ui/NumberField.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { QUALITY_TIERS, tierIndex } from '../qualityTiers';

	interface Props {
		upgradeAllowed: boolean;
		backgroundScan: boolean;
		scanIntervalHours: number;
		maxPerRun: number;
		qualityCutoff: string;
		minTier: string;
		maxTier: string;
		fieldError: (field: string, label: string) => string | null;
	}

	let {
		upgradeAllowed = $bindable(),
		backgroundScan = $bindable(),
		scanIntervalHours = $bindable(),
		maxPerRun = $bindable(),
		qualityCutoff = $bindable(),
		minTier,
		maxTier,
		fieldError
	}: Props = $props();

	// The cutoff lives inside the accepted band (mirrors the backend clamp):
	// when the band moves past it, follow the nearest edge instead of holding an
	// unsubmittable value.
	function onBandChange() {
		const minIdx = tierIndex(minTier);
		const maxIdx = tierIndex(maxTier);
		if (tierIndex(qualityCutoff) < minIdx) qualityCutoff = minTier;
		else if (tierIndex(qualityCutoff) > maxIdx) qualityCutoff = maxTier;
	}

	$effect(() => {
		void minTier;
		void maxTier;
		onBandChange();
	});

	const cutoffOptions = $derived(
		QUALITY_TIERS.map((t) => ({
			value: t.key,
			label: t.full,
			disabled: tierIndex(t.key) < tierIndex(minTier) || tierIndex(t.key) > tierIndex(maxTier)
		}))
	);
</script>

<div class="flex flex-col gap-3">
	<ToggleRow
		label="Allow automatic upgrades"
		description="When on, DroppedNeedle looks for better-quality copies of anything below your cutoff. It never downgrades anything."
		bind:checked={upgradeAllowed}
	/>
	{#if upgradeAllowed}
		<div class="flex flex-col gap-4 border-t border-line pt-4">
			<ToggleRow
				label="Scan for upgrades in the background"
				description="A periodic sweep that queues a batch of upgrades at a time. When off, upgrades run only when you trigger them."
				bind:checked={backgroundScan}
			/>
			{#if backgroundScan}
				<div class="grid gap-4 sm:grid-cols-2">
					<NumberField
						label="Scan every (hours)"
						size="sm"
						min={1}
						max={720}
						bind:value={scanIntervalHours}
						error={fieldError('background_upgrade_scan_interval_hours', 'Scan every (hours)')}
					/>
					<NumberField
						label="Albums per scan"
						size="sm"
						min={1}
						max={100}
						bind:value={maxPerRun}
						error={fieldError('background_upgrade_max_per_run', 'Albums per scan')}
					/>
				</div>
			{:else if fieldError('background_upgrade_scan_interval_hours', 'Scan every (hours)') || fieldError('background_upgrade_max_per_run', 'Albums per scan')}
				<p class="text-sm text-error" role="alert">
					{fieldError('background_upgrade_scan_interval_hours', 'Scan every (hours)') ??
						fieldError('background_upgrade_max_per_run', 'Albums per scan')}
				</p>
			{/if}
			<div class="max-w-xs">
				<SelectField
					label="Upgrade until quality reaches"
					bind:value={qualityCutoff}
					options={cutoffOptions}
				/>
			</div>
		</div>
	{:else if fieldError('background_upgrade_scan_interval_hours', 'Scan every (hours)') || fieldError('background_upgrade_max_per_run', 'Albums per scan')}
		<p class="text-sm text-error" role="alert">
			{fieldError('background_upgrade_scan_interval_hours', 'Scan every (hours)') ??
				fieldError('background_upgrade_max_per_run', 'Albums per scan')}
		</p>
	{/if}
</div>
