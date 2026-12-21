<!--
	Online lyrics settings: the Online lyrics row on Settings > Metadata.
	Controls whether player lookups ask LRCLIB and lets admins point both
	player and Library Management lookups at a self-hosted LRCLIB server.
-->
<script lang="ts">
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import type { SettingsSection } from '$lib/ui/settingsSection.svelte';
	import type { LyricsSettings } from '$lib/features/settings/queries/LyricsSettingsQueries.svelte';

	let { section }: { section: SettingsSection<LyricsSettings> } = $props();
</script>

<QueryBoundary query={section} what="the online lyrics settings">
	{#snippet children(draft)}
		<div class="flex flex-col gap-4">
			<ToggleRow
				label="Look up lyrics online"
				description="Asks LRCLIB when a track has none."
				bind:checked={draft.enabled}
			/>
			<TextField
				label="LRCLIB server address"
				mono
				placeholder="https://lrclib.net"
				help="Leave blank for lrclib.net. Also used when Library Management fetches lyrics."
				bind:value={() => draft.base_url ?? '', (value) => (draft.base_url = value || null)}
				error={section.fieldError('base_url', 'LRCLIB server address')}
			/>
			<SaveBar {...section.bar} testLabel="Test connection" />
		</div>
	{/snippet}
</QueryBoundary>
