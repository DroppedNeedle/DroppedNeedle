<!--
	The Deemix connection, setup first: its address, where its downloads
	land, Test, then the switch that turns it on. On Settings > Download
	Client it is the Deemix row's body and saves with the page; in the setup
	guide it has its own Save. What to change in Deemix shows on the row too.
-->
<script lang="ts">
	import { FolderTree, TriangleAlert } from 'lucide-svelte';

	import {
		getDeemixConfigQuery,
		getDeemixStatusQuery,
		createSaveDeemixConfigMutation,
		createTestDeemixMutation
	} from '$lib/features/downloads/queries/DownloadClientsQueries.svelte';
	import type { DeemixStatus } from '$lib/features/downloads/queries/DownloadClientsQueries.svelte';
	import Card from '$lib/ui/Card.svelte';
	import Input from '$lib/ui/Input.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
	import { fillConnection, useSuggestion } from './setup/suggest.svelte';

	import { deemixSummary, deemixWarning } from './downloadClientRows';

	const configQuery = getDeemixConfigQuery();
	const statusQuery = getDeemixStatusQuery();
	const test = createTestDeemixMutation();

	let testResult = $state<DeemixStatus | null>(null);

	// An address the setup guide found, filled in while none is set.
	let { suggested }: { suggested?: string } = $props();

	const section = createSettingsSection(configQuery, createSaveDeemixConfigMutation(), {
		normalize: (draft) => ({
			...draft,
			downloads_mount: draft.downloads_mount || '/deemix-downloads'
		}),
		test: async (draft) => {
			testResult = null;
			if (!draft.url.trim()) return { passed: false, message: 'Add the URL first.' };
			const result = await test.mutateAsync(draft);
			testResult = result;
			if (!result.reachable) return { passed: false, message: result.message };
			// Another address is read on a new session, which shows no account until saved.
			const unsaved = draft.url !== configQuery.data?.url;
			const ready = result.signed_in || result.sign_in_offered || unsaved;
			const problem = deemixWarning(result);
			return {
				passed: result.deezer_reachable && ready && problem === null,
				message: problem ?? deemixSummary(result)
			};
		}
	});
	useSuggestion(
		section,
		() => suggested,
		(draft, url) => fillConnection(draft, url, true)
	);

	// A Test result shows until the status reads again, as it does after a save.
	$effect(() => {
		void statusQuery.dataUpdatedAt;
		testResult = null;
	});

	const live = $derived(testResult ?? statusQuery.data);
	const warning = $derived(deemixWarning(live));
</script>

<QueryBoundary query={section} what="the Deemix settings">
	{#snippet loading()}
		<div class="skeleton h-28 w-full rounded-box"></div>
	{/snippet}
	{#snippet children(draft)}
		<div class="flex flex-col gap-4">
			{#if warning}
				<Card variant="note" tone="warning" padding="sm">
					<p class="flex items-start gap-2 text-sm">
						<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
						<span>{warning}</span>
					</p>
				</Card>
			{/if}

			<TextField
				label="Deemix URL"
				mono
				bind:value={draft.url}
				placeholder="http://deemix:6595"
				error={section.fieldError('url', 'Deemix URL')}
			/>

			<p class="text-sm text-muted">
				DroppedNeedle uses the Deezer sign-in saved in Deemix. Sign in on Deemix's own page.
			</p>

			<Card variant="bordered" padding="md" as="section">
				<div class="flex flex-col gap-2">
					<h4 class="dn-set-kicker">
						<FolderTree class="size-4 text-muted" aria-hidden="true" />
						<label for="deemix-mount">Downloads folder</label>
					</h4>
					<p class="text-xs text-muted">
						Where DroppedNeedle sees Deemix's downloads folder, mounted read-write into this
						container on the same disk as your library.
					</p>
					<Input
						id="deemix-mount"
						label="Downloads folder"
						size="sm"
						mono
						class="w-full"
						bind:value={draft.downloads_mount}
						placeholder="/deemix-downloads"
					/>
				</div>
			</Card>

			{#if section.bar.joined}
				<SaveBar {...section.bar} testLabel="Test connection" />
				<ToggleRow label="Use Deemix" bind:checked={draft.enabled} />
			{:else}
				<ToggleRow label="Use Deemix" bind:checked={draft.enabled} />
				<SaveBar {...section.bar} testLabel="Test connection" />
			{/if}
		</div>
	{/snippet}
</QueryBoundary>
