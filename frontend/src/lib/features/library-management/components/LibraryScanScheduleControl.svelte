<script lang="ts">
	import Button from '$lib/ui/Button.svelte';
	import Field from '$lib/ui/Field.svelte';
	import Input from '$lib/ui/Input.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import { getLibraryScanScheduleQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
	import { createSaveLibraryScanScheduleMutation } from '$lib/features/library/queries/LibraryMutations.svelte';
	import { SCAN_FREQUENCY_OPTIONS } from '$lib/features/library-management/components/scanFrequency';
	import type { components } from '$lib/api/v3/openapi';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';

	type LibraryScanSchedule = components['schemas']['LibraryScanSchedule'];

	const scheduleQuery = getLibraryScanScheduleQuery();
	const section = createSettingsSection<LibraryScanSchedule>(
		scheduleQuery,
		createSaveLibraryScanScheduleMutation(),
		{
			// the read also carries the timezone and the last scan, which are not saved
			normalize: ({ scan_frequency, daily_scan_time }) => ({ scan_frequency, daily_scan_time }),
			savedMessage: 'Scan schedule saved.'
		}
	);

	const timezone = $derived(scheduleQuery.data?.server_timezone ?? '');
	const lastScan = $derived(scheduleQuery.data?.last_scan_at ?? null);
	const tones = { success: 'text-success', error: 'text-error', info: 'text-muted' };

	function formatLastScan(ts: number | null): string {
		if (!ts) return 'Never';
		return new Date(ts * 1000).toLocaleString();
	}
</script>

<QueryBoundary query={section} what="the scan schedule">
	{#snippet children(draft)}
		<div class="space-y-3">
			<div class="flex flex-wrap items-end gap-3">
				<SelectField
					label="Scheduled scan frequency"
					bind:value={draft.scan_frequency}
					options={SCAN_FREQUENCY_OPTIONS}
				/>
				{#if draft.scan_frequency === 'daily'}
					<Field label="Time of day">
						{#snippet children(control)}
							<Input
								{...control}
								type="time"
								label="Time of day"
								bind:value={draft.daily_scan_time}
							/>
						{/snippet}
					</Field>
				{/if}
				<Button
					variant="primary"
					loading={section.saving}
					disabled={!section.dirty}
					onclick={section.save}
				>
					Save
				</Button>
			</div>
			{#if section.status}
				<p class="text-xs {tones[section.status.tone]}" role="status">
					{section.status.message}
				</p>
			{/if}
			{#if draft.scan_frequency === 'daily'}
				<p class="text-xs text-muted">
					Scans every day at {draft.daily_scan_time}{timezone ? ` (${timezone})` : ''}. If the app
					is offline at that time, it scans the next time it starts.
				</p>
			{/if}
			{#if lastScan != null}
				<p class="text-xs text-muted">Last scan: {formatLastScan(lastScan)}</p>
			{/if}
		</div>
	{/snippet}
</QueryBoundary>
