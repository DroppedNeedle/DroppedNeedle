<!--
	The library form: the local library switch and folders, the naming
	script, the import switches and the AcoustID keys. Settings > Library
	shows one `part` in each of its rows and saves through the page; without
	`part` (the setup guide) it is one card with its own save and question.
-->
<script lang="ts">
	import { untrack } from 'svelte';
	import { TriangleAlert } from 'lucide-svelte';
	import LibraryRootPolicyEditor from '$lib/features/library-management/components/LibraryRootPolicyEditor.svelte';
	import type ScriptWorkbenchType from '$lib/features/library-management/components/ScriptWorkbench.svelte';
	import Button from '$lib/ui/Button.svelte';
	import {
		decideImport,
		importSwitchesLine
	} from '$lib/features/library-management/components/importDecider';
	import {
		getLibraryManagementActivationHealthQuery,
		getLibraryManagementSettingsQuery
	} from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import type { TypedLibrarySettings } from '$lib/features/library-management/queries/LibraryOperationsTypes';
	import Card from '$lib/ui/Card.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { createUuid } from '$lib/utils/uuid';
	import { createLibraryCard, type LibraryCard } from './libraryCard.svelte';
	import LibrarySaveConfirm from './LibrarySaveConfirm.svelte';
	import { useSuggestion } from './setup/suggest.svelte';

	type Part = 'folders' | 'naming' | 'on-import' | 'acoustid';

	interface Props {
		/** The form the page around the card also reads; the card makes its own without one. */
		card?: LibraryCard;
		/** The one part to show, in a row of Settings > Library. */
		part?: Part;
		/** A folder the setup guide found, added as the library folder while none is set. */
		suggested?: string;
	}

	let { card, part, suggested }: Props = $props();

	const library = untrack(() => card) ?? createLibraryCard();
	const { section } = library;
	const shows = (wanted: Part) => !part || part === wanted;

	useSuggestion(section, () => suggested, addFolder);

	const warnings = $derived(library.currentSettings?.warnings ?? []);
	const rulesQuery = getLibraryManagementSettingsQuery(
		() => authStore.user?.id,
		() => authStore.isAdmin && shows('on-import')
	);
	const healthQuery = getLibraryManagementActivationHealthQuery(
		() => authStore.user?.id,
		() => authStore.isAdmin && shows('on-import')
	);
	const deciders = $derived.by(() => {
		const rules = rulesQuery.data;
		const roots = section.saved?.library_roots ?? [];
		if (!rules || !healthQuery.data) return [];
		return roots.map((root) => ({
			id: root.id,
			...importSwitchesLine(root.label, decideImport(root, rules, healthQuery.data.stale_root_ids))
		}));
	});

	let checkError = $state<string | null>(null);
	let ScriptWorkbenchComp = $state.raw<typeof ScriptWorkbenchType | null>(null);
	let workbenchFailed = $state(false);
	let workbenchAttempt = $state(0);

	const needsNaming = $derived(shows('naming'));
	$effect(() => {
		void workbenchAttempt;
		if (!needsNaming || ScriptWorkbenchComp) return;
		let cancelled = false;
		workbenchFailed = false;
		void import('$lib/features/library-management/components/ScriptWorkbench.svelte')
			.then((mod) => {
				if (!cancelled) ScriptWorkbenchComp = mod.default;
			})
			.catch(() => {
				if (!cancelled) workbenchFailed = true;
			});
		return () => {
			cancelled = true;
		};
	});

	function addFolder(draft: TypedLibrarySettings, path: string): void {
		if (draft.library_roots.length > 0) return;
		const name = path.split('/').filter(Boolean).at(-1) ?? path;
		draft.library_roots = [
			{
				id: createUuid(),
				path,
				label: name.charAt(0).toUpperCase() + name.slice(1),
				policy: 'automatic',
				rules: []
			}
		];
	}

	// The card's own save, outside a Settings page.
	async function checkAndSave(): Promise<void> {
		checkError = null;
		try {
			if (await library.check()) await section.save();
		} catch (error) {
			checkError = error instanceof Error ? error.message : 'Could not save. Try again.';
		}
	}
</script>

{#snippet parts(draft: TypedLibrarySettings)}
	{#if shows('folders')}
		<ToggleRow
			label="Local library"
			description="Off pauses scanning, identification and organizing. Your folders, catalog and playback stay."
			bind:checked={draft.enabled}
		/>
		<LibraryRootPolicyEditor
			roots={draft.library_roots}
			onchange={(value) => (draft.library_roots = value)}
		/>
		{#if warnings.length > 0}
			<Card variant="note" tone="warning" padding="sm">
				<div class="flex items-start gap-2 text-sm">
					<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
					<div class="min-w-0 space-y-1">
						{#each warnings as warning, index (`${index}:${warning}`)}
							<p>{warning}</p>
						{/each}
					</div>
				</div>
			</Card>
		{/if}
	{/if}
	{#if shows('naming')}
		{#if ScriptWorkbenchComp}
			<ScriptWorkbenchComp
				kind="import_naming"
				label="Import naming script"
				help="Where new downloads and dropped files land, unless a folder's Rules place them."
				bind:value={draft.naming_script}
				error={section.fieldError('naming_script', 'Import naming script')}
			/>
		{:else if workbenchFailed}
			<p class="flex flex-wrap items-center gap-2 text-sm" role="alert">
				Couldn't load the naming script editor.
				<Button variant="caps-link" size="xs" onclick={() => (workbenchAttempt += 1)}>
					Try again
				</Button>
			</p>
		{:else}
			<div class="skeleton h-32 w-full rounded-box" aria-busy="true"></div>
		{/if}
	{/if}
	{#if shows('on-import')}
		<div class="flex flex-col gap-3">
			{#if deciders.length > 0}
				<div class="space-y-1.5 rounded-field bg-base-300 px-3.5 py-3 text-sm">
					{#each deciders as line (line.id)}
						<p><strong>{line.lead}</strong> {line.detail}</p>
					{/each}
					<a class="link link-primary" href={withBasePath('/library/management?tab=rules')}>
						Open Rules
					</a>
				</div>
			{/if}
			<ToggleRow label="Write tags" bind:checked={draft.import_write_tags} />
			<ToggleRow label="Embed cover art" bind:checked={draft.import_embed_artwork} />
			<ToggleRow
				label="Save a cover image beside tracks"
				bind:checked={draft.import_external_cover}
			/>
			<ToggleRow
				label="Move sidecar files"
				description="Lyrics, booklets and cue files."
				bind:checked={draft.import_move_sidecars}
			/>
		</div>
	{/if}
	{#if shows('acoustid')}
		<SecretField
			label="AcoustID application key"
			mask={SECRET_MASK}
			placeholder="Enter AcoustID application key"
			help="From acoustid.org/new-application. Identifies music with no tags by its sound, and checks downloads."
			bind:value={draft.acoustid_api_key}
			error={section.fieldError('acoustid_api_key', 'AcoustID application key')}
		/>
		<SecretField
			label="AcoustID user key"
			mask={SECRET_MASK}
			placeholder="Enter your AcoustID user key"
			help="Your own key, from acoustid.org/api-key. Needed from 1 January 2027."
			bind:value={draft.acoustid_user_key}
			error={section.fieldError('acoustid_user_key', 'AcoustID user key')}
		/>
	{/if}
{/snippet}

{#if part}
	<QueryBoundary query={section} what="the library settings">
		{#snippet children(draft)}
			{@render parts(draft)}
		{/snippet}
	</QueryBoundary>
{:else}
	<Card as="section" variant="bordered">
		{#if authStore.isAdmin}
			<QueryBoundary query={section} what="the library settings">
				{#snippet loading()}
					<div class="space-y-3">
						<div class="skeleton h-48 rounded-box"></div>
						<div class="skeleton h-28 rounded-box"></div>
					</div>
				{/snippet}
				{#snippet children(draft)}
					<div class="flex flex-col gap-6">
						{@render parts(draft)}
						<div class="space-y-2 border-t border-line pt-5">
							{#if checkError}<p class="text-sm text-error">{checkError}</p>{/if}
							<SaveBar
								{...section.bar}
								onsave={checkAndSave}
								saving={library.impact.isPending || section.saving}
							/>
						</div>
					</div>
				{/snippet}
			</QueryBoundary>
		{:else}
			<p class="text-sm text-warning">Sign in as an administrator to change library settings.</p>
		{/if}
	</Card>
	<LibrarySaveConfirm card={library} />
{/if}
