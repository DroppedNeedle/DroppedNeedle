<!--
	The import folder's path. Its state (Watching, Folder not found) shows on
	the row of Settings > Library, and in the setup guide's suggestion.
-->
<script lang="ts">
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
	import { useSuggestion } from './setup/suggest.svelte';
	import {
		createSaveImportFolderSettingsMutation,
		getImportFolderSettingsQuery
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';

	interface Props {
		// A folder the setup guide found, filled in while none is set.
		suggested?: string;
	}
	let { suggested }: Props = $props();

	const section = createSettingsSection(
		getImportFolderSettingsQuery(),
		createSaveImportFolderSettingsMutation()
	);
	useSuggestion(
		section,
		() => suggested,
		(draft, path) => {
			if (!draft.path.trim()) draft.path = path;
		}
	);
</script>

<QueryBoundary query={section} what="the import folder">
	{#snippet children(draft)}
		<div class="flex flex-col gap-3">
			<TextField
				label="Folder"
				placeholder="/data/import"
				mono
				help="Albums copied here are filed into your library, then removed from this folder."
				bind:value={draft.path}
				error={section.fieldError('path', 'Folder')}
			/>
			<SaveBar {...section.bar} />
		</div>
	{/snippet}
</QueryBoundary>
