<script
	lang="ts"
	generics="T extends { enabled: boolean; url: string; category: string; downloads_mount: string }"
>
	import { untrack, type Snippet } from 'svelte';
	import { FolderTree, Rss, TriangleAlert } from 'lucide-svelte';

	import type { UsenetClientTestResult } from '$lib/features/downloads/queries/DownloadClientsQueries.svelte';
	import { getUsenetIndexerState } from '$lib/features/settings/queries/usenetIndexer.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Card from '$lib/ui/Card.svelte';
	import Input from '$lib/ui/Input.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
	import { fillConnection, useSuggestion } from './setup/suggest.svelte';

	import { settingsHref, type SettingsBlockId } from '../state/settingsPages';
	import DownloadClientCard from './DownloadClientCard.svelte';

	type Section = ReturnType<typeof createSettingsSection<T>>;

	interface Props {
		block: SettingsBlockId;
		name: string;
		suggested?: string;
		configQuery: Parameters<typeof createSettingsSection<T>>[0];
		saveMutation: Parameters<typeof createSettingsSection<T>>[1];
		statusQuery: { data: { valid: boolean; version?: string | null; message: string } | undefined };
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
		block,
		name,
		suggested,
		configQuery,
		saveMutation,
		statusQuery,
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

	function statusText(enabled: boolean, url: string): string {
		const live = testResult ?? statusQuery.data;
		if (live?.valid === true) return `Connected${live.version ? ` · v${live.version}` : ''}`;
		if (!testResult && statusQuery.data) return statusQuery.data.message;
		if (!enabled) return 'Disabled';
		return url ? 'Run Test to check the connection' : 'Not configured';
	}

	// The enable switch sits in the collapsed header, so it saves at once rather
	// than waiting for Save. It is switched back if the save fails.
	async function onToggle(draft: T) {
		await section.save();
		if (section.status?.tone === 'success') {
			toastStore.show({
				message: `${name} ${draft.enabled ? 'enabled' : 'disabled'}`,
				type: 'success'
			});
		} else {
			draft.enabled = !draft.enabled;
			toastStore.show({ message: `Could not update ${name}`, type: 'error' });
		}
	}
</script>

<QueryBoundary query={section} what="the {name} settings">
	{#snippet loading()}
		<div class="skeleton h-28 w-full rounded-box"></div>
	{/snippet}
	{#snippet children(draft)}
		<DownloadClientCard
			{block}
			open={suggested !== undefined}
			title={name}
			sourceLabel="Usenet"
			icon={Rss}
			connected={(testResult ?? statusQuery.data)?.valid === true}
			statusText={statusText(draft.enabled, draft.url)}
			bind:enabled={draft.enabled}
			onToggle={() => void onToggle(draft)}
			enableAriaLabel="Enable {name} download client"
		>
			{@render extraWarning?.(draft)}
			{#if draft.enabled && !indexer.loading && !indexer.hasIndexer}
				<div class="alert alert-warning items-start text-sm">
					<TriangleAlert class="size-5 shrink-0" aria-hidden="true" />
					<div class="space-y-1">
						<p>
							<span class="font-semibold">No indexers configured.</span>
							{name} downloads the NZBs your indexers find - with none set up, Usenet search returns nothing
							and this client stays idle.
						</p>
						<a class="link link-warning font-medium" href={settingsHref('usenet-search')}>
							Add an indexer →
						</a>
					</div>
				</div>
			{/if}

			<section class="space-y-3">
				<TextField
					label="{name} URL"
					mono
					bind:value={draft.url}
					placeholder={urlPlaceholder}
					error={section.fieldError('url', `${name} URL`)}
				/>
				{@render credentials(draft, section)}
			</section>

			<p class="text-xs leading-relaxed text-muted">
				{@render credentialsHelp()}
			</p>

			<SelectField
				label="Category"
				bind:value={draft.category}
				options={categoryOptions(draft.category, testResult)}
				help={categoryHelp}
				error={section.fieldError('category', 'Category')}
			/>

			<section class="space-y-2">
				<div class="flex items-center gap-2 text-sm font-semibold">
					<FolderTree class="size-4 text-muted" aria-hidden="true" /> Downloads mount
				</div>
				<Card variant="bordered" padding="sm">
					<div class="space-y-1.5">
						<label class="text-sm font-medium" for={mountInputId}>Downloads mount</label>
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
							<p class="text-xs leading-relaxed text-warning">{testResult.mount_message}</p>
						{/if}
					</div>
				</Card>
			</section>

			<SaveBar {...section.bar} testLabel="Test connection" />
		</DownloadClientCard>
	{/snippet}
</QueryBoundary>
