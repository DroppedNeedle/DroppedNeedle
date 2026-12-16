<!--
	The Scanning row of Settings > Library: when scans run, the folder
	watcher, and Scan for changes, which starts one now.
-->
<script lang="ts">
	import LibraryScanScheduleControl from '$lib/features/library-management/components/LibraryScanScheduleControl.svelte';
	import { createRequestLibraryRunMutation } from '$lib/features/library-management/queries/LibraryOperationMutations.svelte';
	import {
		createSaveLibraryWatcherSettingsMutation,
		getLibraryWatcherSettingsQuery
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import Button from '$lib/ui/Button.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
	import type { LibraryCard } from './libraryCard.svelte';

	let { library }: { library: LibraryCard } = $props();

	// Only the switch is shown; the poll and batch intervals keep their values.
	const watcher = createSettingsSection(
		getLibraryWatcherSettingsQuery(),
		createSaveLibraryWatcherSettingsMutation()
	);
	const requestRun = createRequestLibraryRunMutation();

	const saved = $derived(library.currentSettings);
	const libraryOn = $derived(saved?.enabled ?? true);

	async function scanForChanges(): Promise<void> {
		const revision = saved?.policy_revision;
		if (!revision) return;
		await requestRun.mutateAsync({
			kind: 'incremental',
			scope_ids: [],
			expected_policy_revision: revision
		});
	}
</script>

<LibraryScanScheduleControl />
<QueryBoundary query={watcher} what="the folder watcher">
	{#snippet children(draft)}
		<ToggleRow
			label="Watch folders for changes"
			description="Picks up new and changed files between scans."
			bind:checked={draft.enabled}
		/>
		<SaveBar {...watcher.bar} />
	{/snippet}
</QueryBoundary>
<div class="flex flex-wrap items-center gap-3">
	<Button
		variant="outline"
		size="sm"
		loading={requestRun.isPending}
		disabled={!saved || saved.library_roots.length === 0 || !libraryOn}
		onclick={() => void scanForChanges()}
	>
		Scan for changes
	</Button>
	{#if !libraryOn}
		<p class="text-sm text-muted">The local library is off. Turn it on under Folders to scan.</p>
	{/if}
</div>
