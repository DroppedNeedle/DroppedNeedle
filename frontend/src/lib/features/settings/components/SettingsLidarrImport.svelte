<!--
	Lidarr import: the Lidarr import row on Settings > Services. Its address
	and key, Test, then artist sync, which copies Lidarr's monitored artists
	into your follows once the connection is saved. Lidarr itself is only
	read.
-->
<script lang="ts">
	import { getLidarrImportConfigQuery } from '$lib/features/settings/queries/lidarr-import.svelte';
	import {
		createSaveLidarrConfigMutation,
		createTestLidarrMutation
	} from '$lib/features/settings/queries/lidarr-import.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
	import { fillConnection, useSuggestion } from './setup/suggest.svelte';
	import LidarrImportSyncCard from './LidarrImportSyncCard.svelte';

	const test = createTestLidarrMutation();

	// An address the setup guide found, filled in while none is set.
	let { suggested }: { suggested?: string } = $props();

	const section = createSettingsSection(
		getLidarrImportConfigQuery(),
		createSaveLidarrConfigMutation(),
		{
			test: async (draft) => {
				const result = await test.mutateAsync(draft);
				return { passed: result.valid, message: result.message };
			},
			blocked: (draft) =>
				draft.url.trim() ? null : { field: 'url', reason: 'Add the Lidarr URL.' }
		}
	);
	useSuggestion(
		section,
		() => suggested,
		(draft, url) => fillConnection(draft, url, false)
	);

	// Locked until a connection is saved. The masked config returns an empty
	// api_key when nothing is stored, so a non-empty pair means configured.
	const unlocked = $derived(
		(section.saved?.url ?? '').trim() !== '' && (section.saved?.api_key ?? '') !== ''
	);
</script>

<QueryBoundary query={section} what="the Lidarr connection">
	{#snippet children(draft)}
		<div class="flex flex-col gap-4">
			<div class="grid gap-4 md:grid-cols-2">
				<TextField
					label="Lidarr URL"
					mono
					placeholder="http://lidarr:8686"
					bind:value={draft.url}
					error={section.fieldError('url', 'Lidarr URL')}
				/>
				<SecretField
					label="Lidarr API key"
					mask={SECRET_MASK}
					placeholder="Lidarr, Settings, General, API Key"
					bind:value={draft.api_key}
					error={section.fieldError('api_key', 'Lidarr API key')}
				/>
			</div>
			<SaveBar {...section.bar} testLabel="Test connection" />
			<LidarrImportSyncCard {unlocked} />
		</div>
	{/snippet}
</QueryBoundary>
