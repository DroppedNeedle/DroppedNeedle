<script lang="ts">
	import { getPluginSourcesQuery } from '$lib/features/settings/queries/plugins/PluginSourceQueries.svelte';
	import NumberField from '$lib/ui/NumberField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';

	interface Props {
		autoAccept: number;
		manualMin: number;
		maxConcurrent: number;
		maxFailover: number;
		preferredQualityWait: number;
		autoRetryEnabled: boolean;
		autoRetryMax: number;
		fieldError: (field: string, label: string) => string | null;
	}

	let {
		autoAccept = $bindable(),
		manualMin = $bindable(),
		maxConcurrent = $bindable(),
		maxFailover = $bindable(),
		preferredQualityWait = $bindable(),
		autoRetryEnabled = $bindable(),
		autoRetryMax = $bindable(),
		fieldError
	}: Props = $props();

	const pluginSourcesQuery = getPluginSourcesQuery();
	const hasPluginSources = $derived((pluginSourcesQuery.data?.sources.length ?? 0) > 0);

	const refused = $derived({
		autoAccept: fieldError('preflight_score_auto_accept', 'Auto-accept score'),
		manualMin: fieldError('preflight_score_manual_min', 'Manual-review score'),
		wait: fieldError('preferred_quality_wait_minutes', 'Preferred-quality queue wait'),
		concurrent: fieldError('max_concurrent_downloads', 'Max concurrent downloads'),
		failover: fieldError('max_failover_attempts', 'Max failover attempts'),
		retries: fieldError('auto_retry_max_attempts', 'Auto-retry attempts')
	});
	const showPluginScores = $derived(
		hasPluginSources ||
			pluginSourcesQuery.isError ||
			Math.abs(autoAccept - 0.7) > 1e-6 ||
			Math.abs(manualMin - 0.5) > 1e-6 ||
			Boolean(refused.autoAccept) ||
			Boolean(refused.manualMin)
	);
</script>

<div class="flex flex-col gap-4">
	<div class="grid gap-4 sm:grid-cols-2">
		{#if showPluginScores}
			<NumberField
				label="Auto-accept score (≥)"
				help="Plugin download sources only."
				size="sm"
				step={0.05}
				min={0}
				max={1}
				bind:value={autoAccept}
				error={refused.autoAccept}
			/>
			<NumberField
				label="Manual-review score (≥)"
				help="Plugin download sources only."
				size="sm"
				step={0.05}
				min={0}
				max={1}
				bind:value={manualMin}
				error={refused.manualMin}
			/>
		{/if}
		<NumberField
			label="Preferred-quality queue wait (min)"
			help="After this long in a Soulseek peer's queue with nothing downloaded, try the next copy."
			size="sm"
			min={1}
			max={1440}
			bind:value={preferredQualityWait}
			error={refused.wait}
		/>
		<NumberField
			label="Max concurrent downloads"
			size="sm"
			min={1}
			max={10}
			bind:value={maxConcurrent}
			error={refused.concurrent}
		/>
		<NumberField
			label="Max failover attempts"
			size="sm"
			min={1}
			max={10}
			bind:value={maxFailover}
			error={refused.failover}
		/>
	</div>

	<ToggleRow label="Auto-retry failed downloads" bind:checked={autoRetryEnabled} reserveControl>
		{#snippet control()}
			{#if autoRetryEnabled}
				<span class="text-xs text-muted">Auto-retry attempts</span>
				<div class="w-24 shrink-0">
					<NumberField
						bare
						size="sm"
						label="Auto-retry attempts"
						min={0}
						max={20}
						bind:value={autoRetryMax}
						error={refused.retries}
					/>
				</div>
			{/if}
			{#if refused.retries}
				<p class="w-full text-sm text-error" role="alert">{refused.retries}</p>
			{/if}
		{/snippet}
	</ToggleRow>
</div>
