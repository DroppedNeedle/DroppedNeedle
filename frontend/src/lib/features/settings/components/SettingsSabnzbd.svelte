<script lang="ts">
	import {
		getSabnzbdConfigQuery,
		getSabnzbdStatusQuery,
		createSaveSabnzbdConfigMutation,
		createTestSabnzbdMutation,
		type SabnzbdConnectionSettings,
		type UsenetClientTestResult
	} from '$lib/features/downloads/queries/DownloadClientsQueries.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import { SECRET_MASK } from '$lib/ui/secretMask';

	import UsenetClientCard from './UsenetClientCard.svelte';

	// An address the setup guide found, filled in while none is set.
	let { suggested }: { suggested?: string } = $props();

	const configQuery = getSabnzbdConfigQuery();
	const statusQuery = getSabnzbdStatusQuery();
	const saveMutation = createSaveSabnzbdConfigMutation();
	const testMutation = createTestSabnzbdMutation();

	const normalize = (draft: SabnzbdConnectionSettings): SabnzbdConnectionSettings => ({
		...draft,
		category: draft.category || '*',
		downloads_mount: draft.downloads_mount || '/sabnzbd-downloads'
	});

	function categoryOptions(category: string, testResult: UsenetClientTestResult | null) {
		const names = testResult?.categories?.length
			? testResult.categories
			: [...new Set([category, '*'].filter(Boolean))];
		return names.map((name) => ({ value: name, label: name }));
	}
</script>

<UsenetClientCard
	block="sabnzbd"
	name="SABnzbd"
	{suggested}
	{configQuery}
	{saveMutation}
	{statusQuery}
	{testMutation}
	{normalize}
	urlPlaceholder="http://sabnzbd:8080"
	categoryHelp="Run Test to load categories. A dedicated droppedneedle category gives predictable folders, but * works."
	{categoryOptions}
	mountInputId="sab-mount"
	mountPlaceholder="/sabnzbd-downloads"
	mountCodeTerm="complete"
	mountCodeSuffix=" dir"
	mountTestTerm="complete dir"
>
	{#snippet credentials(draft, section)}
		<SecretField
			label="API key (full)"
			mask={SECRET_MASK}
			bind:value={draft.api_key}
			placeholder="SABnzbd full API key"
			error={section.fieldError('api_key', 'API key (full)')}
		/>
	{/snippet}

	{#snippet credentialsHelp()}
		SABnzbd downloads the NZBs your indexers find. Use the <strong>full</strong> API key (Config → General),
		not the NZB key - the NZB key can't manage the queue.
	{/snippet}
</UsenetClientCard>
