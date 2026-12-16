<script lang="ts">
	import { TriangleAlert } from 'lucide-svelte';

	import {
		getNzbgetConfigQuery,
		getSabnzbdConfigQuery,
		createSaveNzbgetConfigMutation,
		createTestNzbgetMutation,
		type NzbgetConnectionSettings,
		type UsenetClientTestResult
	} from '$lib/features/downloads/queries/DownloadClientsQueries.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import { SECRET_MASK } from '$lib/ui/secretMask';

	import UsenetClientForm from './UsenetClientForm.svelte';

	// An address the setup guide found, filled in while none is set.
	let { suggested }: { suggested?: string } = $props();

	const configQuery = getNzbgetConfigQuery();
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

<UsenetClientForm
	name="NZBGet"
	{suggested}
	{configQuery}
	{saveMutation}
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
			<p class="flex items-start gap-2 text-sm">
				<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
				<span>
					<span class="font-semibold">SABnzbd is also on.</span> New downloads go to SABnzbd. NZBGet finishes
					the ones it already has.
				</span>
			</p>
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
</UsenetClientForm>
