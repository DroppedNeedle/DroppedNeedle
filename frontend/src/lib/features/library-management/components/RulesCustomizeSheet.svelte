<!--
	Fine-tuning sheet for a Library Management rule set: Naming (ordered path
	rules with a live preview, default scripts, sidecars, compatibility), Tag
	rules (per-field modes, unmatched policy, tag healing, scrubbing, credits,
	tagging scripts, genres, lyrics, ReplayGain), and Artwork (formats, sizes,
	archive cover, patterns).
-->
<script module lang="ts">
	export type CustomizeTabId = 'naming' | 'tags' | 'artwork';
</script>

<script lang="ts">
	import { goto } from '$app/navigation';
	import { SlidersHorizontal } from 'lucide-svelte';
	import { SvelteMap } from 'svelte/reactivity';

	import { getNamingRulesPreviewQuery } from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import type {
		BuiltinPresetView,
		LibraryManagementProfile,
		ManagedFieldInfo,
		ManagementScriptSettings,
		NamingRulesPreviewRequest
	} from '$lib/features/library-management/queries/types';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import Tabs, { type TabItem } from '$lib/ui/Tabs.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import CustomizeArtworkTab from './CustomizeArtworkTab.svelte';
	import CustomizeMetadataTab from './CustomizeMetadataTab.svelte';
	import CustomizeNamingTab from './CustomizeNamingTab.svelte';
	import type { PathRuleSessions } from './PathRulesEditor.svelte';
	import {
		aliasTargetsText,
		parseAliasTargets,
		validateCustomizeDraft,
		type GenreAliasRow
	} from './managementProfileLists';
	import { faultsNow, firstFaultSentence } from './pathRulePresets';
	import { applyPresetToProfile, findPresetByOrigin, hydrateProfile } from './rulesPresetHelpers';

	interface Props {
		open: boolean;
		initialTab?: CustomizeTabId;
		profile: LibraryManagementProfile;
		namingScripts: ManagementScriptSettings[];
		taggingScripts: ManagementScriptSettings[];
		managedFields: ManagedFieldInfo[];
		presets?: BuiltinPresetView[];
		onapply: (next: {
			profile: LibraryManagementProfile;
			namingScripts: ManagementScriptSettings[];
			taggingScripts: ManagementScriptSettings[];
		}) => void;
	}

	let {
		open = $bindable(false),
		initialTab = 'naming',
		profile,
		namingScripts,
		taggingScripts,
		managedFields,
		presets = [],
		onapply
	}: Props = $props();

	let activeTab = $state<CustomizeTabId>('naming');
	let draftProfile = $state<LibraryManagementProfile | null>(null);
	let draftNamingScripts = $state<ManagementScriptSettings[]>([]);
	let draftTaggingScripts = $state<ManagementScriptSettings[]>([]);
	let initialSnapshot = $state('');
	let discardConfirmOpen = $state(false);
	let pendingNavigateHref = $state<string | null>(null);
	let editingNamingScriptId = $state('');
	let editingTaggingScriptId = $state('');
	let fieldFilter = $state('');
	let pathRuleSessions = $state<PathRuleSessions>({});
	const aliasTargetDrafts = new SvelteMap<number, string>();

	const tabs: TabItem<CustomizeTabId>[] = [
		{ id: 'naming', label: 'Naming' },
		{ id: 'tags', label: 'Tag rules' },
		{ id: 'artwork', label: 'Artwork' }
	];

	const aliasRowIds = new WeakMap<object, number>();
	let nextAliasRowId = 0;
	function aliasRowKey(alias: object): number {
		let id = aliasRowIds.get(alias);
		if (id === undefined) {
			id = nextAliasRowId++;
			aliasRowIds.set(alias, id);
		}
		return id;
	}

	function commitAliasTargetDraft(alias: GenreAliasRow): void {
		const key = aliasRowKey(alias);
		const raw = aliasTargetDrafts.get(key);
		if (raw === undefined) return;
		const parts = parseAliasTargets(raw);
		alias.target = parts[0] ?? '';
		alias.targets = parts.length <= 1 ? [] : parts;
		aliasTargetDrafts.delete(key);
	}

	let wasOpen = false;
	$effect(() => {
		if (open && !wasOpen) {
			wasOpen = true;
			activeTab = initialTab;
			fieldFilter = '';
			const clonedProfile = hydrateProfile(
				structuredClone($state.snapshot(profile) as LibraryManagementProfile)
			);
			const clonedNaming = structuredClone(
				$state.snapshot(namingScripts) as ManagementScriptSettings[]
			);
			const clonedTagging = structuredClone(
				$state.snapshot(taggingScripts) as ManagementScriptSettings[]
			);
			draftProfile = clonedProfile;
			draftNamingScripts = clonedNaming;
			draftTaggingScripts = clonedTagging;
			initialSnapshot = JSON.stringify({
				profile: clonedProfile,
				namingScripts: clonedNaming,
				taggingScripts: clonedTagging
			});
			discardConfirmOpen = false;
			pendingNavigateHref = null;
			aliasTargetDrafts.clear();
			pathRuleSessions = {};
			editingNamingScriptId =
				clonedProfile.organization.naming_script_id || draftNamingScripts[0]?.id || '';
			editingTaggingScriptId =
				clonedProfile.metadata.tagging_script_ids[0] || draftTaggingScripts[0]?.id || '';
		} else if (!open && wasOpen) {
			wasOpen = false;
			discardConfirmOpen = false;
			pendingNavigateHref = null;
			aliasTargetDrafts.clear();
		}
	});

	const aliasDraftsDirty = $derived(
		Boolean(
			draftProfile &&
			aliasTargetDrafts.size > 0 &&
			draftProfile.genres.aliases.some((alias) => {
				const raw = aliasTargetDrafts.get(aliasRowKey(alias));
				return raw !== undefined && raw !== aliasTargetsText(alias);
			})
		)
	);

	const sheetDirty = $derived(
		Boolean(
			draftProfile &&
			initialSnapshot &&
			(aliasDraftsDirty ||
				JSON.stringify({
					profile: $state.snapshot(draftProfile),
					namingScripts: $state.snapshot(draftNamingScripts),
					taggingScripts: $state.snapshot(draftTaggingScripts)
				}) !== initialSnapshot)
		)
	);

	const matchingPreset = $derived(
		draftProfile ? findPresetByOrigin(presets, draftProfile.preset_origin) : null
	);

	const validationError = $derived(
		validateCustomizeDraft(draftProfile, draftNamingScripts, draftTaggingScripts, (alias) =>
			aliasTargetDrafts.get(aliasRowKey(alias))
		)
	);

	const sourceOf = (id: string | null | undefined) =>
		draftNamingScripts.find((script) => script.id === id)?.source ?? '';
	const namingPreview = getNamingRulesPreviewQuery((): NamingRulesPreviewRequest | null => {
		if (!open || !draftProfile) return null;
		const organization = $state.snapshot(draftProfile.organization);
		return {
			naming_source: sourceOf(organization.naming_script_id),
			multi_disc_source: organization.multi_disc_naming_script_id
				? sourceOf(organization.multi_disc_naming_script_id)
				: null,
			path_rules: (organization.path_rules ?? []).map((rule) => ({ ...rule, label: '' })),
			compatibility: organization.compatibility
		};
	});

	const ruleFault = $derived(
		firstFaultSentence(
			faultsNow(
				namingPreview.current?.rule_faults ?? [],
				(draftProfile?.organization.path_rules ?? []).map((rule) => rule.id)
			)
		)
	);
	const blocker = $derived(validationError ?? ruleFault);

	function requestClose(): void {
		pendingNavigateHref = null;
		if (sheetDirty) discardConfirmOpen = true;
		else open = false;
	}

	function handleOpenGenresWorkspace(event: MouseEvent): void {
		const href = withBasePath('/library/management?tab=genres');
		if (sheetDirty) {
			event.preventDefault();
			pendingNavigateHref = href;
			discardConfirmOpen = true;
		} else {
			open = false;
		}
	}

	function confirmDiscard(): void {
		const targetHref = pendingNavigateHref;
		pendingNavigateHref = null;
		discardConfirmOpen = false;
		open = false;
		if (targetHref) void goto(targetHref);
	}

	function resetDefaults(): void {
		if (!draftProfile || !matchingPreset) return;
		aliasTargetDrafts.clear();
		applyPresetToProfile(draftProfile, matchingPreset.profile, draftNamingScripts);
	}

	function handleApply(): void {
		if (!draftProfile || blocker) return;
		for (const alias of draftProfile.genres.aliases) commitAliasTargetDraft(alias);
		onapply({
			profile: structuredClone($state.snapshot(draftProfile) as LibraryManagementProfile),
			namingScripts: structuredClone(
				$state.snapshot(draftNamingScripts) as ManagementScriptSettings[]
			),
			taggingScripts: structuredClone(
				$state.snapshot(draftTaggingScripts) as ManagementScriptSettings[]
			)
		});
		open = false;
	}
</script>

<Modal
	bind:open
	size="sheet"
	title="Customize rules"
	description={draftProfile
		? `Fine-tune naming templates, tag rules, and artwork options for "${draftProfile.name}".`
		: 'Fine-tune naming templates, tag rules, and artwork options.'}
	icon={SlidersHorizontal}
	iconTone="action"
	focusTitle
	onrequestclose={requestClose}
>
	{#if draftProfile}
		<div class="h-full space-y-5 overflow-y-auto p-4 sm:p-6">
			<Tabs
				{tabs}
				selected={activeTab}
				onselect={(next) => (activeTab = next)}
				label="Customize rule sections"
				idPrefix="rules-customize"
				look="border"
			>
				{#if activeTab === 'naming'}
					<CustomizeNamingTab
						bind:organization={draftProfile.organization}
						bind:namingScripts={draftNamingScripts}
						bind:pathRuleSessions
						bind:editingNamingScriptId
						{namingPreview}
					/>
				{:else if activeTab === 'tags'}
					<CustomizeMetadataTab
						bind:profile={draftProfile}
						bind:taggingScripts={draftTaggingScripts}
						bind:editingTaggingScriptId
						{managedFields}
						bind:fieldFilter
						{aliasRowKey}
						getAliasTargetDraft={(alias) =>
							aliasTargetDrafts.get(aliasRowKey(alias)) ?? aliasTargetsText(alias)}
						setAliasTargetDraft={(alias, raw) => aliasTargetDrafts.set(aliasRowKey(alias), raw)}
						{commitAliasTargetDraft}
						onRemoveAliasTargetDraft={(alias) => aliasTargetDrafts.delete(aliasRowKey(alias))}
						onOpenGenresWorkspace={handleOpenGenresWorkspace}
					/>
				{:else}
					<CustomizeArtworkTab bind:artwork={draftProfile.artwork} />
				{/if}
			</Tabs>
		</div>
	{/if}

	{#snippet actions()}
		<div class="flex w-full flex-col gap-2">
			{#if blocker}
				<p class="text-xs text-error" role="alert">{blocker}</p>
			{/if}
			<div class="flex flex-wrap items-center justify-end gap-2">
				{#if matchingPreset}
					<Button variant="ghost" size="sm" class="mr-auto" onclick={resetDefaults}>
						Reset to preset
					</Button>
				{/if}
				<Button variant="ghost" size="sm" onclick={requestClose}>Cancel</Button>
				<Button variant="primary" size="sm" disabled={Boolean(blocker)} onclick={handleApply}>
					Done
				</Button>
			</div>
			<p class="text-right text-xs text-muted">Save rules to keep them.</p>
		</div>
	{/snippet}
</Modal>

<ConfirmDialog
	bind:open={discardConfirmOpen}
	title="Discard your rule changes?"
	message="Your unsaved edits to scripts, path rules, and options in this sheet will be lost."
	confirmLabel="Discard changes"
	cancelLabel="Keep editing"
	onconfirm={confirmDiscard}
/>
