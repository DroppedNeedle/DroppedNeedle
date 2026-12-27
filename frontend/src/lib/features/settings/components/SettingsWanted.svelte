<!--
	The Failed requests row: the watcher that keeps looking for requests that
	failed. They show under Requests, Wanted.
-->
<script lang="ts">
	import {
		getWantedSettingsQuery,
		createSaveWantedSettingsMutation
	} from '$lib/features/downloads/queries/DownloadClientsQueries.svelte';
	import NumberField from '$lib/ui/NumberField.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';

	const section = createSettingsSection(
		getWantedSettingsQuery(),
		createSaveWantedSettingsMutation()
	);
</script>

<QueryBoundary query={section} what="the wanted watcher settings">
	{#snippet children(draft)}
		<div class="flex flex-col gap-4">
			<ToggleRow
				label="Watch failed requests"
				description="Off pauses checking. The watchlist is kept."
				bind:checked={draft.enabled}
			/>
			{#if draft.enabled}
				<div class="flex flex-col gap-4 border-t border-line pt-4">
					<ToggleRow
						label="Download when a verified copy appears"
						description="Off lists new copies as candidates to review."
						bind:checked={draft.auto_download_on_find}
					/>
					<ToggleRow
						label="Also watch albums with missing tracks"
						bind:checked={draft.watch_partial_albums}
					/>
					<div class="grid gap-4 sm:grid-cols-2">
						<NumberField
							label="Albums checked per sweep"
							size="sm"
							min={1}
							max={20}
							bind:value={draft.max_checks_per_sweep}
							error={section.fieldError('max_checks_per_sweep', 'Albums checked per sweep')}
						/>
					</div>
				</div>
			{:else if section.fieldError('max_checks_per_sweep', 'Albums checked per sweep')}
				<p class="text-sm text-error" role="alert">
					{section.fieldError('max_checks_per_sweep', 'Albums checked per sweep')}
				</p>
			{/if}
			<SaveBar {...section.bar} />
		</div>
	{/snippet}
</QueryBoundary>
