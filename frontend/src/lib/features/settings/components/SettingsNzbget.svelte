<script lang="ts">
	import { TriangleAlert } from 'lucide-svelte';

	import {
		getNzbgetConfigQuery,
		getNzbgetStatusQuery,
		getSabnzbdConfigQuery,
		createSaveNzbgetConfigMutation,
		createTestNzbgetMutation,
		type NzbgetConnectionSettings,
		type UsenetClientTestResult
	} from '$lib/features/downloads/queries/DownloadClientsQueries.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import { SECRET_MASK } from '$lib/ui/secretMask';

	import UsenetClientCard from './UsenetClientCard.svelte';

	// An address the setup guide found, filled in while none is set.
	let { suggested }: { suggested?: string } = $props();

	const configQuery = getNzbgetConfigQuery();
	const statusQuery = getNzbgetStatusQuery();
	const saveMutation = createSaveNzbgetConfigMutation();
	const testMutation = createTestNzbgetMutation();
	const sabnzbdQuery = getSabnzbdConfigQuery();

	// New jobs go to SABnzbd when both are on; each client finishes the jobs it took.
	const sabnzbdOn = $derived(
		sabnzbdQuery.data?.enabled === true && Boolean(sabnzbdQuery.data?.url)
	);

	const normalize = (draft: NzbgetConnectionSettings): NzbgetConnectionSettings => ({
		...draft,
		downloads_mount: draft.downloads_mount || '/nzbget-downloads'
	});

	function categoryOptions(category: string, testResult: UsenetClientTestResult | null) {
		const names = testResult?.categories?.length
			? testResult.categories
			: [category].filter(Boolean);
		return [
			{ value: '', label: 'None' },
			...[...new Set(names)].map((name) => ({ value: name, label: name }))
		];
	}
</script>

<UsenetClientCard
	block="nzbget"
	name="NZBGet"
	{suggested}
	{configQuery}
	{saveMutation}
	{statusQuery}
	{testMutation}
	{normalize}
	urlPlaceholder="http://nzbget:6789"
	categoryHelp="Run Test to load NZBGet's categories. A dedicated category gives predictable folders, but none works."
	{categoryOptions}
	mountInputId="nzbget-mount"
	mountPlaceholder="/nzbget-downloads"
	mountCodeTerm="DestDir"
	mountTestTerm="DestDir"
>
	{#snippet extraWarning(draft)}
		{#if draft.enabled && sabnzbdOn}
			<div class="alert alert-warning items-start text-sm">
				<TriangleAlert class="size-5 shrink-0" aria-hidden="true" />
				<p>
					<span class="font-semibold">SABnzbd is also on.</span> New downloads go to SABnzbd. NZBGet finishes
					the ones it already has.
				</p>
			</div>
		{/if}
	{/snippet}

	{#snippet credentials(draft, section)}
		<TextField
			label="Username"
			bind:value={draft.username}
			placeholder="nzbget"
			error={section.fieldError('username', 'Username')}
		/>
		<SecretField
			label="Password"
			mask={SECRET_MASK}
			bind:value={draft.password}
			placeholder="NZBGet control password"
			error={section.fieldError('password', 'Password')}
		/>
	{/snippet}

	{#snippet credentialsHelp()}
		Use NZBGet's control username and password (Settings → Security), the same sign-in as its web
		UI.
	{/snippet}
</UsenetClientCard>
