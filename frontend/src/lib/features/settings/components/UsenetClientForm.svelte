<!--
	A Usenet client's connection, setup first: address and sign-in, category,
	where its downloads land, Test, then the switch that turns it on. Shared
	by SABnzbd and NZBGet. On Settings > Download Client it is the client's
	row body and saves with the page; in the setup guide it has its own Save.
-->
<script
	lang="ts"
	generics="T extends { enabled: boolean; url: string; category: string; downloads_mount: string }"
>
	import { untrack, type Snippet } from 'svelte';
	import { FolderTree, TriangleAlert } from 'lucide-svelte';

	import type { UsenetClientTestResult } from '$lib/features/downloads/queries/DownloadClientsQueries.svelte';
	import { getUsenetIndexerState } from '$lib/features/settings/queries/usenetIndexer.svelte';
	import Card from '$lib/ui/Card.svelte';
	import Input from '$lib/ui/Input.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
	import { fillConnection, useSuggestion } from './setup/suggest.svelte';

	import { settingsHref } from '../state/settingsPages';

	type Section = ReturnType<typeof createSettingsSection<T>>;

	interface Props {
		name: string;
		suggested?: string;
		configQuery: Parameters<typeof createSettingsSection<T>>[0];
		saveMutation: Parameters<typeof createSettingsSection<T>>[1];
		testMutation: { mutateAsync: (draft: T) => Promise<UsenetClientTestResult> };
		normalize: (draft: T) => T;
		urlPlaceholder: string;
		categoryHelp: string;
		categoryOptions: (
			category: string,
			testResult: UsenetClientTestResult | null
		) => Array<{ value: string; label: string }>;
		mountInputId: string;
		mountPlaceholder: string;
		mountCodeTerm: string;
		mountCodeSuffix?: string;
		mountTestTerm: string;
		extraWarning?: Snippet<[T]>;
		credentials: Snippet<[T, Section]>;
		credentialsHelp: Snippet;
	}

	let {
		name,
		suggested,
		configQuery,
		saveMutation,
		testMutation,
		normalize,
		urlPlaceholder,
		categoryHelp,
		categoryOptions,
		mountInputId,
		mountPlaceholder,
		mountCodeTerm,
		mountCodeSuffix = '',
		mountTestTerm,
		extraWarning,
		credentials,
		credentialsHelp
	}: Props = $props();

	const indexer = getUsenetIndexerState();
	let testResult = $state<UsenetClientTestResult | null>(null);

	const init = untrack(() => ({ configQuery, saveMutation, normalize }));
	const section = createSettingsSection(init.configQuery, init.saveMutation, {
		normalize: init.normalize,
		test: async (draft) => {
			testResult = null;
			if (!draft.url.trim()) return { passed: false, message: 'Add the URL first.' };
			testResult = await testMutation.mutateAsync(draft);
			return {
				passed: testResult.valid,
				message: testResult.valid
					? `Connected${testResult.version ? ` · v${testResult.version}` : ''}`
					: testResult.message
			};
		}
	});
	useSuggestion(
		section,
		() => suggested,
		(draft, url) => fillConnection(draft, url, true)
	);
</script>

<QueryBoundary query={section} what="the {name} settings">
	{#snippet loading()}
		<div class="skeleton h-28 w-full rounded-box"></div>
	{/snippet}
	{#snippet children(draft)}
		<div class="flex flex-col gap-4">
			{@render extraWarning?.(draft)}
			{#if draft.enabled && !indexer.loading && !indexer.hasIndexer}
				<Card variant="note" tone="warning" padding="sm">
					<p class="flex items-start gap-2 text-sm">
						<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
						<span>
							<span class="font-semibold">No indexers yet.</span>
							{name} downloads what your indexers find, so with none it stays idle.
							<a class="link" href={settingsHref('usenet-search')}>Add an indexer</a>
						</span>
					</p>
				</Card>
			{/if}

			<TextField
				label="{name} URL"
				mono
				bind:value={draft.url}
				placeholder={urlPlaceholder}
				error={section.fieldError('url', `${name} URL`)}
			/>
			{@render credentials(draft, section)}

			<p class="text-sm text-muted">
				{@render credentialsHelp()}
			</p>

			<SelectField
				label="Category"
				bind:value={draft.category}
				options={categoryOptions(draft.category, testResult)}
				help={categoryHelp}
				error={section.fieldError('category', 'Category')}
			/>

			<Card variant="bordered" padding="md" as="section">
				<div class="flex flex-col gap-2">
					<h4 class="dn-set-kicker">
						<FolderTree class="size-4 text-muted" aria-hidden="true" />
						<label for={mountInputId}>Downloads mount</label>
					</h4>
					<p class="text-xs text-muted">
						Where DroppedNeedle sees {name}'s completed folder (its
						<code>{mountCodeTerm}</code>{mountCodeSuffix}), mounted read-write into this container
						on the same disk as your library.
						{#if testResult?.complete_dir}
							{name}'s {mountTestTerm} is
							<code class="text-muted">{testResult.complete_dir}</code>.
						{/if}
					</p>
					<Input
						id={mountInputId}
						label="Downloads mount"
						size="sm"
						mono
						class="w-full"
						bind:value={draft.downloads_mount}
						placeholder={mountPlaceholder}
					/>
					{#if testResult?.mount_message}
						<p class="flex items-start gap-2 text-xs">
							<TriangleAlert class="size-4 shrink-0 text-warning" aria-hidden="true" />
							{testResult.mount_message}
						</p>
					{/if}
				</div>
			</Card>

			{#if section.bar.joined}
				<SaveBar {...section.bar} testLabel="Test connection" />
				<ToggleRow label="Use {name}" bind:checked={draft.enabled} />
			{:else}
				<ToggleRow label="Use {name}" bind:checked={draft.enabled} />
				<SaveBar {...section.bar} testLabel="Test connection" />
			{/if}
		</div>
	{/snippet}
</QueryBoundary>
