<!--
	Sound analysis on Settings > Library, for admins: the switch, what it
	costs, how far it has come and why it waits, and Pause. The switch waits
	for Save; Pause acts at once on what is saved, so it never carries an
	unsaved switch with it, and keeps what is analysed serving.
-->
<script lang="ts">
	import { Pause, Play, Clock } from 'lucide-svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import StatRow from '$lib/ui/StatRow.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
	import {
		createSaveSoundAnalysisSettingsMutation,
		getSoundAnalysisSettingsQuery,
		getSoundAnalysisStatusQuery,
		type SoundAnalysisStatus
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import { duration, notAnalysedReason, waitingLine } from './soundAnalysisStatus';

	const store = createSaveSoundAnalysisSettingsMutation();
	const section = createSettingsSection(getSoundAnalysisSettingsQuery(), store);
	const statusQuery = getSoundAnalysisStatusQuery();

	const running = $derived(section.saved?.sound_analysis_enabled ?? false);
	const paused = $derived(section.saved?.sound_analysis_paused ?? false);
	const cost = $derived(
		statusQuery.data && statusQuery.data.tracks > 0
			? ` About ${duration(statusQuery.data.library_seconds)} for this library, in the background.`
			: ' It works in the background.'
	);
	let pauseError = $state<string | null>(null);

	function percent(status: SoundAnalysisStatus): number {
		const done = status.analysed + status.not_analysed;
		return status.tracks > 0 ? Math.round((done / status.tracks) * 100) : 0;
	}

	function figures(status: SoundAnalysisStatus) {
		const shown = [
			{ label: 'Analysed', value: status.analysed.toLocaleString() },
			{ label: 'To go', value: status.to_go.toLocaleString() },
			{ label: 'Not read', value: status.not_analysed.toLocaleString() }
		];
		// Time left only while there is something left.
		return status.to_go > 0
			? [...shown, { label: 'Left', value: `~${duration(status.seconds_left, true)}` }]
			: shown;
	}

	function setEnabled(on: boolean) {
		if (!section.draft) return;
		section.draft.sound_analysis_enabled = on;
		if (!on) section.draft.sound_analysis_paused = false;
	}

	async function togglePause() {
		const saved = section.saved;
		if (!saved) return;
		pauseError = null;
		const next = !saved.sound_analysis_paused;
		try {
			await store.mutateAsync({ ...saved, sound_analysis_paused: next });
		} catch {
			pauseError = next ? 'Could not pause. Try again.' : 'Could not resume. Try again.';
			return;
		}
		if (section.draft) section.draft.sound_analysis_paused = next;
	}
</script>

<QueryBoundary query={section} what="the sound analysis setting">
	{#snippet children(draft)}
		<div class="flex flex-col gap-4">
			<ToggleRow
				label="Analyse how tracks sound"
				description={`Finds songs that sound alike.${cost}`}
				bind:checked={() => draft.sound_analysis_enabled, setEnabled}
			/>
			{#if running}
				<QueryBoundary query={statusQuery} what="how far sound analysis has come">
					{#snippet children(status)}
						<div class="flex flex-col gap-3 rounded-box border border-line bg-base-100 p-4">
							<div class="flex flex-wrap items-center justify-between gap-3">
								<StatRow label="Sound analysis progress" phoneRows stats={figures(status)} />
								<AsyncButton variant="outline" icon={paused ? Play : Pause} onclick={togglePause}>
									{paused ? 'Resume' : 'Pause'}
								</AsyncButton>
							</div>
							<progress
								class="progress progress-primary w-full"
								value={percent(status)}
								max="100"
								aria-label={`Tracks analysed: ${percent(status)}%`}
							></progress>
							{#if pauseError}<p class="text-sm text-error" role="alert">{pauseError}</p>{/if}
							{#if waitingLine(status)}
								<p class="flex items-center gap-2 text-sm">
									<Clock class="size-4 shrink-0 text-warning" aria-hidden="true" />
									<span>{waitingLine(status)}</span>
								</p>
							{/if}
							{#if status.last_not_analysed}
								<div class="flex flex-col gap-1 border-t border-line pt-3">
									<span
										class="font-mono text-xs font-semibold tracking-widest text-muted uppercase"
									>
										Last one not read
									</span>
									<span class="text-sm break-all">
										{status.last_not_analysed.relative_path}
									</span>
									<span class="text-xs text-muted">
										{notAnalysedReason(status.last_not_analysed.outcome)}
									</span>
								</div>
							{/if}
							<p class="font-mono text-xs tracking-widest text-muted uppercase">
								Model {status.model} - analysis version {status.analysis_version}
							</p>
						</div>
					{/snippet}
				</QueryBoundary>
			{/if}
			<SaveBar {...section.bar} />
		</div>
	{/snippet}
</QueryBoundary>
