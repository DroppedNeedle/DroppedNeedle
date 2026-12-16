<!--
	The Prowlarr connection, setup first: its address and key, Test, then the
	switch that turns it on. Shown in the Usenet search row when Prowlarr is
	chosen. Prowlarr only finds releases; SABnzbd or NZBGet still downloads
	them.
-->
<script lang="ts">
	import {
		getProwlarrConfigQuery,
		createSaveProwlarrConfigMutation,
		createTestProwlarrMutation
	} from '$lib/features/downloads/queries/ProwlarrQueries.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
	import { fillConnection, useSuggestion } from './setup/suggest.svelte';

	const test = createTestProwlarrMutation();

	// An address the setup guide found, filled in while none is set.
	let { suggested }: { suggested?: string } = $props();

	const section = createSettingsSection(
		getProwlarrConfigQuery(),
		createSaveProwlarrConfigMutation(),
		{
			test: async (draft) => {
				const result = await test.mutateAsync(draft);
				return { passed: result.valid, message: result.message };
			},
			blocked: (draft) =>
				draft.url.trim() ? null : { field: 'url', reason: 'Add the Prowlarr URL.' }
		}
	);
	useSuggestion(
		section,
		() => suggested,
		(draft, url) => fillConnection(draft, url, true)
	);
</script>

<QueryBoundary query={section} what="the Prowlarr connection">
	{#snippet children(draft)}
		<div class="flex flex-col gap-4">
			<TextField
				label="Prowlarr URL"
				mono
				placeholder="http://prowlarr:9696"
				bind:value={draft.url}
				error={section.fieldError('url', 'Prowlarr URL')}
			/>
			<SecretField
				label="Prowlarr API key"
				mask={SECRET_MASK}
				placeholder="Prowlarr, Settings, General, API Key"
				bind:value={draft.api_key}
				error={section.fieldError('api_key', 'Prowlarr API key')}
			/>
			<p class="text-sm text-muted">Prowlarr finds releases; SABnzbd or NZBGet downloads them.</p>
			{#if section.bar.joined}
				<SaveBar {...section.bar} testLabel="Test connection" />
				<ToggleRow label="Use Prowlarr" bind:checked={draft.enabled} />
			{:else}
				<ToggleRow label="Use Prowlarr" bind:checked={draft.enabled} />
				<SaveBar {...section.bar} testLabel="Test connection" />
			{/if}
		</div>
	{/snippet}
</QueryBoundary>
