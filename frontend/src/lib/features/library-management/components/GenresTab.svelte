<!--
	Library Management > Genres tab. Live audit of every genre tag in the
	library, bulk 1-to-many mapping and blocking, MusicBrainz subgenre rollup,
	casing, starter packs, JSON/YAML import & export, and a live paper test
	slip. Edits stay in the shared management settings draft until saved via
	SaveBar (with Sample Check when saving widens active automatic folders).
-->
<script lang="ts">
	import { browser } from '$app/environment';
	import { Ban, ChevronDown, Disc3, FileCode2, Package, Search, Tags } from 'lucide-svelte';
	import { SvelteURL } from 'svelte/reactivity';
	import { readonlyMap, readonlySet } from '$lib/utils/collections';

	import {
		createClassifyLibraryManagementDriftMutation,
		createPreviewLibraryManagementSettingsImpactMutation,
		createValidateLibraryManagementSettingsMutation
	} from '$lib/features/library-management/queries/LibraryManagementMutations.svelte';
	import {
		getLibraryManagementGenreCatalogQuery,
		getLibraryManagementGenrePreviewQuery
	} from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import type { LibraryRootSettings } from '$lib/features/library-management/queries/LibraryOperationsTypes';
	import type {
		GenreAlias,
		GenreCasing,
		GenreManagementSettings,
		GenreMatchSource,
		GenrePreviewRequest,
		GenreRulesImportResult,
		GenreStarterPack,
		LibraryGenreCatalogItem,
		LibraryManagementProfile,
		LibraryManagementSettings,
		LibraryManagementSettingsResponse
	} from '$lib/features/library-management/queries/types';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import Input from '$lib/ui/Input.svelte';
	import NameTag from '$lib/ui/NameTag.svelte';
	import NumberField from '$lib/ui/NumberField.svelte';
	import PaperPanel from '$lib/ui/PaperPanel.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import SelectionBar from '$lib/ui/SelectionBar.svelte';
	import StatRow, { type Stat } from '$lib/ui/StatRow.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import Tabs from '$lib/ui/Tabs.svelte';
	import TextAreaField from '$lib/ui/TextAreaField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import UnsavedChangesGuard from '$lib/ui/UnsavedChangesGuard.svelte';
	import ActivationSampleSheet from './ActivationSampleSheet.svelte';
	import GenreAlbumQueue from './GenreAlbumQueue.svelte';
	import GenreImportExportModal from './GenreImportExportModal.svelte';
	import GenreMapModal from './GenreMapModal.svelte';
	import GenreStarterModal from './GenreStarterModal.svelte';
	import { lines, toggled } from './managementProfileLists';
	import { runManagementSettingsSave } from './managementSaveFlow';
	import { createManagementSettings } from './managementSettingsDraft.svelte';

	interface Props {
		roots: LibraryRootSettings[];
		policyRevision: string;
	}

	let { roots, policyRevision }: Props = $props();

	const settings = createManagementSettings(() => roots.map((root) => root.id));
	const section = settings.section;

	const validateMutation = createValidateLibraryManagementSettingsMutation();
	const impactMutation = createPreviewLibraryManagementSettingsImpactMutation();
	const classifyDriftMutation = createClassifyLibraryManagementDriftMutation();

	const CATALOG_PAGE_SIZE = 100;

	let selectedProfileId = $state('');
	let selectedRootId = $state('');
	type GenreStatusFilter = 'all' | 'unmapped' | 'mapped' | 'blocked';

	function parseStatusFilter(value: string | null): GenreStatusFilter {
		return value === 'unmapped' || value === 'mapped' || value === 'blocked' ? value : 'all';
	}

	const initialParams = browser ? new SvelteURL(window.location.href).searchParams : null;
	let activeSubtab = $state<'mapping' | 'albums'>(
		initialParams?.get('view') === 'albums' ? 'albums' : 'mapping'
	);
	let searchQuery = $state(initialParams?.get('q') ?? '');
	let statusFilter = $state<GenreStatusFilter>(
		parseStatusFilter(initialParams?.get('status') ?? null)
	);

	function syncUrlParams(patch: Record<string, string | null>): void {
		if (!browser) return;
		const url = new SvelteURL(window.location.href);
		if (url.protocol !== 'http:' && url.protocol !== 'https:') return;
		for (const [key, value] of Object.entries(patch)) {
			if (!value) url.searchParams.delete(key);
			else url.searchParams.set(key, value);
		}
		window.history.replaceState(window.history.state, '', url);
	}

	function selectSubtab(next: 'mapping' | 'albums'): void {
		activeSubtab = next;
		syncUrlParams({ view: next === 'mapping' ? null : next });
	}

	function setSearchQuery(next: string): void {
		searchQuery = next;
		visibleCount = CATALOG_PAGE_SIZE;
		syncUrlParams({ q: next.trim() || null });
	}

	function setStatusFilter(next: GenreStatusFilter): void {
		statusFilter = next;
		visibleCount = CATALOG_PAGE_SIZE;
		syncUrlParams({ status: next === 'all' ? null : next });
	}
	let visibleCount = $state(CATALOG_PAGE_SIZE);
	let selectedSources = $state.raw<string[]>([]);
	let testInput = $state('Pop/Rock, hip hop, indie pop, r&b, seen live');

	let mapModalOpen = $state(false);
	let mapModalSources = $state.raw<string[]>([]);
	let mapModalInitialTargets = $state.raw<string[]>([]);
	let mapModalHasExisting = $state(false);

	let startersOpen = $state(false);
	let importExportOpen = $state(false);

	let sampleSheetOpen = $state(false);
	let sampleSheetSettings = $state.raw<LibraryManagementSettings | null>(null);
	let sampleSheetRootIds = $state.raw<string[]>([]);

	const activeProfile = $derived.by((): LibraryManagementProfile | null => {
		const draft = settings.draft;
		if (!draft) return null;
		return (
			draft.profiles.find((profile) => profile.id === selectedProfileId) ??
			draft.profiles.find((profile) => profile.id === draft.default_profile_id) ??
			draft.profiles[0] ??
			null
		);
	});
	const effectiveProfileId = $derived(activeProfile?.id ?? '');

	const profileOptions = $derived(
		settings.profiles.map((profile) => ({
			value: profile.id,
			label:
				profile.id === settings.draft?.default_profile_id
					? `${profile.name} (Default)`
					: profile.name
		}))
	);

	const rootOptions = $derived([
		{ value: '', label: 'All library folders' },
		...roots.map((root) => ({ value: root.id, label: root.label || root.path }))
	]);

	const casingOptions: Array<{ value: GenreCasing; label: string }> = [
		{ value: 'vocabulary', label: 'MusicBrainz' },
		{ value: 'title_case', label: 'Title Case' },
		{ value: 'preserve_input', label: 'As typed' }
	];

	const statusFilterOptions: Array<{
		value: 'all' | 'unmapped' | 'mapped' | 'blocked';
		label: string;
	}> = [
		{ value: 'all', label: 'All genres' },
		{ value: 'unmapped', label: 'Unmapped' },
		{ value: 'mapped', label: 'Mapped' },
		{ value: 'blocked', label: 'Blocked' }
	];

	const testGenresList = $derived(
		testInput
			.split(/[\n,;]+/)
			.map((entry) => entry.trim())
			.filter((entry) => entry.length > 0)
	);

	const catalogQuery = getLibraryManagementGenreCatalogQuery(
		() => authStore.user?.id,
		() => activeProfile?.id ?? null,
		() => selectedRootId || null,
		() => authStore.isAdmin && Boolean(activeProfile)
	);

	// Lightweight list preview for the PaperPanel Test slip (never scans SQLite catalog).
	const testPreviewRequest = $derived.by((): GenrePreviewRequest | null => {
		if (!activeProfile || testGenresList.length === 0) return null;
		return {
			settings: structuredClone($state.snapshot(activeProfile.genres) as GenreManagementSettings),
			genres: testGenresList,
			include_catalog: false,
			profile_id: activeProfile.id,
			root_id: null
		};
	});

	const testPreviewQuery = getLibraryManagementGenrePreviewQuery(
		() => authStore.user?.id,
		() => testPreviewRequest,
		() => authStore.isAdmin && Boolean(activeProfile)
	);

	// Dirty-draft library catalog re-evaluation (keyed only on rules + profile + root, never testInput).
	const dirtyCatalogRequest = $derived.by((): GenrePreviewRequest | null => {
		if (!activeProfile || !settings.dirty) return null;
		return {
			settings: structuredClone($state.snapshot(activeProfile.genres) as GenreManagementSettings),
			genres: [],
			include_catalog: true,
			profile_id: activeProfile.id,
			root_id: selectedRootId || null
		};
	});

	const dirtyCatalogQuery = getLibraryManagementGenrePreviewQuery(
		() => authStore.user?.id,
		() => dirtyCatalogRequest,
		() => authStore.isAdmin && Boolean(activeProfile) && settings.dirty
	);

	const liveCatalog = $derived(
		settings.dirty && dirtyCatalogQuery.data?.catalog
			? dirtyCatalogQuery.data.catalog
			: (catalogQuery.data ?? null)
	);

	const liveTestPreview = $derived(testPreviewQuery.data?.preview ?? null);

	const stats = $derived.by((): Stat[] => {
		if (!liveCatalog) return [];
		return [
			{ label: 'In library', value: liveCatalog.total_library_genres },
			{ label: 'After rules', value: liveCatalog.resulting_canonical_count, accent: true },
			{ label: 'Unmapped', value: liveCatalog.unmapped_count },
			{ label: 'Blocked', value: liveCatalog.blocked_count }
		];
	});

	const filteredItems = $derived.by((): LibraryGenreCatalogItem[] => {
		const items = liveCatalog?.items ?? [];
		const query = searchQuery.trim().toLowerCase();
		return items.filter((item) => {
			if (statusFilter !== 'all' && item.status !== statusFilter) return false;
			if (!query) return true;
			return (
				item.name.toLowerCase().includes(query) ||
				item.folded_name.includes(query) ||
				item.raw_spellings.some((variant) => variant.toLowerCase().includes(query)) ||
				item.mapped_to.some((target) => target.toLowerCase().includes(query))
			);
		});
	});

	const visibleItems = $derived(filteredItems.slice(0, visibleCount));
	const hasMoreItems = $derived(filteredItems.length > visibleCount);

	const selectedSet = $derived(readonlySet(selectedSources));

	const allVisibleSelected = $derived(
		visibleItems.length > 0 && visibleItems.every((item) => selectedSet.has(item.name))
	);

	const canonicalSuggestions = $derived.by((): string[] => {
		const seen = readonlySet<string>();
		const out: string[] = [];
		const add = (value: string) => {
			const trimmed = value.trim();
			if (!trimmed) return;
			const key = trimmed.toLowerCase();
			if (seen.has(key)) return;
			seen.add(key);
			out.push(trimmed);
		};
		for (const bucket of liveCatalog?.canonical_buckets ?? []) add(bucket.name);
		for (const alias of activeProfile?.genres.aliases ?? []) {
			for (const target of aliasTargets(alias)) add(target);
		}
		for (const allowed of activeProfile?.genres.allowlist ?? []) add(allowed);
		return out;
	});

	function aliasTargets(alias: GenreAlias): string[] {
		if (alias.targets && alias.targets.length > 0) return alias.targets;
		return alias.target.trim() ? [alias.target.trim()] : [];
	}

	function makeAlias(source: string, targets: string[]): GenreAlias {
		const clean = targets.map((t) => t.trim()).filter((t) => t.length > 0);
		if (clean.length <= 1) {
			return { source, target: clean[0] ?? '', targets: [] };
		}
		return { source, target: clean[0], targets: clean };
	}

	const aliasesByFolded = $derived.by(() => {
		const map = readonlyMap<string, GenreAlias>();
		for (const alias of activeProfile?.genres.aliases ?? []) {
			const key = alias.source.trim().toLowerCase();
			if (key && !map.has(key)) map.set(key, alias);
		}
		return map;
	});

	function findExistingAlias(source: string): GenreAlias | undefined {
		return aliasesByFolded.get(source.trim().toLowerCase());
	}

	interface MappingGroup {
		key: string;
		targets: string[];
		sources: string[];
	}

	const savedMappingGroups = $derived.by((): MappingGroup[] => {
		const aliases = activeProfile?.genres.aliases ?? [];
		const map = readonlyMap<string, MappingGroup>();
		for (const alias of aliases) {
			const targets = aliasTargets(alias);
			if (targets.length === 0) continue;
			const key = targets.map((t) => t.toLowerCase()).join(' | ');
			const existing = map.get(key);
			if (existing) {
				existing.sources.push(alias.source);
			} else {
				map.set(key, { key, targets, sources: [alias.source] });
			}
		}
		return [...map.values()].sort((a, b) => a.targets[0].localeCompare(b.targets[0]));
	});

	function matchSourceLabel(source: GenreMatchSource): string {
		switch (source) {
			case 'rule':
				return 'rule';
			case 'built_in_hierarchy':
				return 'rollup';
			case 'canonical':
				return 'vocab';
			case 'loose_match':
				return 'folded';
			case 'allowlist':
				return 'allowlist';
			case 'denylist':
				return 'blocked';
			case 'unchanged':
				return 'as-is';
		}
	}

	function toggleRowSelection(name: string): void {
		if (selectedSet.has(name)) {
			selectedSources = selectedSources.filter((entry) => entry !== name);
		} else {
			selectedSources = [...selectedSources, name];
		}
	}

	function toggleSelectVisible(): void {
		if (allVisibleSelected) {
			const visible = new Set(visibleItems.map((item) => item.name));
			selectedSources = selectedSources.filter((name) => !visible.has(name));
		} else {
			const next = readonlySet(selectedSources);
			for (const item of visibleItems) next.add(item.name);
			selectedSources = [...next];
		}
	}

	function openMapForRow(item: LibraryGenreCatalogItem): void {
		const existing = findExistingAlias(item.name);
		mapModalSources = [item.name];
		mapModalInitialTargets = existing
			? aliasTargets(existing)
			: item.mapped_to.length > 0 && item.status !== 'blocked'
				? [...item.mapped_to]
				: [];
		mapModalHasExisting = Boolean(existing);
		mapModalOpen = true;
	}

	function openMapForSelected(): void {
		if (selectedSources.length === 0) return;
		mapModalSources = [...selectedSources];
		if (selectedSources.length === 1) {
			const existing = findExistingAlias(selectedSources[0]);
			mapModalInitialTargets = existing ? aliasTargets(existing) : [];
			mapModalHasExisting = Boolean(existing);
		} else {
			mapModalInitialTargets = [];
			mapModalHasExisting = false;
		}
		mapModalOpen = true;
	}

	function applyMapping(sources: string[], targets: string[]): void {
		if (!activeProfile || sources.length === 0 || targets.length === 0) return;
		const sourceKeys = new Set(sources.map((s) => s.trim().toLowerCase()));
		const kept = activeProfile.genres.aliases.filter(
			(alias) => !sourceKeys.has(alias.source.trim().toLowerCase())
		);
		const added = sources.map((source) => makeAlias(source, targets));
		activeProfile.genres.aliases = [...kept, ...added];
		// Mapping a previously blocked genre unblocks it so the new mapping takes effect.
		activeProfile.genres.denylist = activeProfile.genres.denylist.filter(
			(entry) => !sourceKeys.has(entry.trim().toLowerCase())
		);
		selectedSources = [];
		settings.error = '';
		settings.saveMessage = '';
	}

	function removeAliasesForSources(sources: string[]): void {
		if (!activeProfile || sources.length === 0) return;
		const sourceKeys = new Set(sources.map((s) => s.trim().toLowerCase()));
		activeProfile.genres.aliases = activeProfile.genres.aliases.filter(
			(alias) => !sourceKeys.has(alias.source.trim().toLowerCase())
		);
		settings.error = '';
		settings.saveMessage = '';
	}

	function blockSelected(): void {
		if (!activeProfile || selectedSources.length === 0) return;
		const existing = readonlySet(
			activeProfile.genres.denylist.map((entry) => entry.trim().toLowerCase())
		);
		const nextDeny = [...activeProfile.genres.denylist];
		for (const source of selectedSources) {
			const key = source.trim().toLowerCase();
			if (!existing.has(key)) {
				existing.add(key);
				nextDeny.push(source);
			}
		}
		activeProfile.genres.denylist = nextDeny;
		removeAliasesForSources(selectedSources);
		selectedSources = [];
	}

	function mergeStringList(current: string[], incoming: string[]): string[] {
		const seen = readonlySet(current.map((item) => item.trim().toLowerCase()));
		const out = [...current];
		for (const item of incoming) {
			const trimmed = item.trim();
			if (!trimmed) continue;
			const key = trimmed.toLowerCase();
			if (!seen.has(key)) {
				seen.add(key);
				out.push(trimmed);
			}
		}
		return out;
	}

	function cloneAliases(incoming: GenreAlias[]): GenreAlias[] {
		return incoming.map((alias) => ({
			source: alias.source,
			target: alias.target,
			targets: Array.isArray(alias.targets) ? [...alias.targets] : []
		}));
	}

	function mergeAliases(current: GenreAlias[], incoming: GenreAlias[]): GenreAlias[] {
		const incomingKeys = new Set(incoming.map((a) => a.source.trim().toLowerCase()));
		const kept = current.filter((a) => !incomingKeys.has(a.source.trim().toLowerCase()));
		return [...kept, ...cloneAliases(incoming)];
	}

	function applyStarterPack(pack: GenreStarterPack, mode: 'replace' | 'merge'): void {
		if (!activeProfile) return;
		activeProfile.genres.collapse_subgenres = pack.collapse_subgenres;
		activeProfile.genres.casing = pack.casing;
		activeProfile.genres.maximum_count = pack.maximum_count;
		if (mode === 'replace') {
			activeProfile.genres.aliases = cloneAliases(pack.aliases);
			activeProfile.genres.denylist = [...pack.denylist];
			activeProfile.genres.allowlist = [...pack.allowlist];
			activeProfile.genres.preferred_casing = [...pack.preferred_casing];
		} else {
			activeProfile.genres.aliases = mergeAliases(activeProfile.genres.aliases, pack.aliases);
			activeProfile.genres.denylist = mergeStringList(activeProfile.genres.denylist, pack.denylist);
			activeProfile.genres.allowlist = mergeStringList(
				activeProfile.genres.allowlist,
				pack.allowlist
			);
			activeProfile.genres.preferred_casing = mergeStringList(
				activeProfile.genres.preferred_casing,
				pack.preferred_casing
			);
		}
		settings.error = '';
		settings.saveMessage = '';
		toastStore.show({
			message:
				mode === 'replace' ? `Applied "${pack.name}" to draft` : `Merged "${pack.name}" into draft`,
			type: 'success'
		});
	}

	function applyImportedRules(parsed: GenreRulesImportResult, mode: 'replace' | 'merge'): void {
		if (!activeProfile) return;
		if (parsed.collapse_subgenres !== null && parsed.collapse_subgenres !== undefined) {
			activeProfile.genres.collapse_subgenres = parsed.collapse_subgenres;
		}
		if (parsed.casing) {
			activeProfile.genres.casing = parsed.casing;
		}
		if (parsed.maximum_count !== null && parsed.maximum_count !== undefined) {
			activeProfile.genres.maximum_count = parsed.maximum_count;
		}
		const incomingDeny = parsed.denylist ?? [];
		const incomingAllow = parsed.allowlist ?? [];
		const incomingCasing = parsed.preferred_casing ?? [];
		if (mode === 'replace') {
			activeProfile.genres.aliases = cloneAliases(parsed.aliases);
			if (parsed.denylist !== null && parsed.denylist !== undefined) {
				activeProfile.genres.denylist = [...incomingDeny];
			}
			if (parsed.allowlist !== null && parsed.allowlist !== undefined) {
				activeProfile.genres.allowlist = [...incomingAllow];
			}
			if (parsed.preferred_casing !== null && parsed.preferred_casing !== undefined) {
				activeProfile.genres.preferred_casing = [...incomingCasing];
			}
		} else {
			activeProfile.genres.aliases = mergeAliases(activeProfile.genres.aliases, parsed.aliases);
			activeProfile.genres.denylist = mergeStringList(activeProfile.genres.denylist, incomingDeny);
			activeProfile.genres.allowlist = mergeStringList(
				activeProfile.genres.allowlist,
				incomingAllow
			);
			activeProfile.genres.preferred_casing = mergeStringList(
				activeProfile.genres.preferred_casing,
				incomingCasing
			);
		}
		settings.error = '';
		settings.saveMessage = '';
		toastStore.show({
			message: `Loaded ${parsed.aliases.length} mappings into draft`,
			type: 'success'
		});
	}

	const unreadable = $derived(settings.query.data?.settings_unreadable ?? false);
	const saving = $derived(
		section.saving ||
			validateMutation.isPending ||
			impactMutation.isPending ||
			classifyDriftMutation.isPending
	);

	const saveBarStatus = $derived.by(() => {
		if (settings.error) return { tone: 'error' as const, message: settings.error };
		if (section.status?.tone === 'error') return section.status;
		if (settings.dirty && settings.requiresActivationCheck) {
			const count = settings.widenedRootIds.length;
			return {
				tone: 'info' as const,
				message: `Automatic rules widened for ${count} ${count === 1 ? 'folder' : 'folders'}. Review 5 sample albums before turning on.`
			};
		}
		if (settings.dirty) {
			return { tone: 'info' as const, message: 'Unsaved genre rule changes.' };
		}
		if (settings.saveMessage) return { tone: 'success' as const, message: settings.saveMessage };
		if (section.status) return section.status;
		return null;
	});

	function openSampleSheetFor(proposed: LibraryManagementSettings, targetRoots: string[]): void {
		sampleSheetSettings = structuredClone(proposed);
		sampleSheetRootIds = [...targetRoots];
		sampleSheetOpen = true;
	}

	async function handleSave(): Promise<void> {
		await runManagementSettingsSave({
			settings,
			section,
			roots,
			unreadable,
			validate: (req) => validateMutation.mutateAsync(req),
			previewImpact: (req) => impactMutation.mutateAsync(req),
			classifyDrift: (req) => classifyDriftMutation.mutateAsync(req),
			onNeedsSampleCheck: openSampleSheetFor,
			failureFallback: 'Could not save genre rule changes. Try again.'
		});
	}

	function handleDiscard(): void {
		section.discard();
		selectedSources = [];
		settings.error = '';
		settings.saveMessage = '';
	}

	async function handleActivationConfirmed(
		saved: LibraryManagementSettingsResponse
	): Promise<boolean> {
		settings.accept(saved);
		return true;
	}

	const modeNote = $derived.by((): string | null => {
		if (!activeProfile) return null;
		if (!activeProfile.genres.enabled) {
			return 'Genre writing is off for this rule set. Turn it on below or in Rules before organizing to apply these mappings to files.';
		}
		if (activeProfile.genres.mode === 'fill_missing') {
			return 'This rule set is in Fill missing mode - existing genre tags on files stay untouched until you switch to Replace.';
		}
		if (activeProfile.genres.mode === 'merge') {
			return 'This rule set is in Merge mode - mapped genres are added alongside existing file tags. Switch to Replace to collapse existing tags.';
		}
		return null;
	});
</script>

<UnsavedChangesGuard />

<QueryBoundary query={section} what="genre rules">
	{#snippet loading()}
		<div class="space-y-4">
			<div class="skeleton h-20 rounded-box"></div>
			<div class="grid gap-6 xl:grid-cols-[minmax(0,1fr)_24rem]">
				<div class="skeleton h-96 rounded-box"></div>
				<div class="skeleton h-96 rounded-box"></div>
			</div>
		</div>
	{/snippet}

	{#snippet children(_draft)}
		{#if activeProfile}
			<div class="space-y-5 pb-20">
				<!-- Scope selectors and summary counts -->
				<div class="flex flex-col gap-4 lg:flex-row lg:items-end lg:justify-between">
					<div class="grid gap-3 sm:grid-cols-2 lg:min-w-[26rem]">
						<SelectField
							label="Rule set"
							size="sm"
							options={profileOptions}
							bind:value={
								() => effectiveProfileId,
								(next) => {
									selectedProfileId = next;
									selectedSources = [];
									visibleCount = CATALOG_PAGE_SIZE;
								}
							}
						/>
						<SelectField
							label="Library folder"
							size="sm"
							options={rootOptions}
							bind:value={
								() => selectedRootId,
								(next) => {
									selectedRootId = next;
									selectedSources = [];
									visibleCount = CATALOG_PAGE_SIZE;
								}
							}
						/>
					</div>
					{#if stats.length > 0}
						<StatRow {stats} label="Library genre counts" phoneRows class="lg:min-w-[28rem]" />
					{/if}
				</div>

				<Tabs
					look="box"
					idPrefix="genres-workspace"
					label="Genre curation views"
					tabs={[
						{ id: 'mapping', label: 'Mapping & catalog', icon: Tags },
						{ id: 'albums', label: 'Album queue', icon: Disc3 }
					]}
					selected={activeSubtab}
					onselect={selectSubtab}
				>
					{#if activeSubtab === 'albums'}
						<GenreAlbumQueue profileId={activeProfile.id} rootId={selectedRootId || null} />
					{:else}
						<div class="space-y-5">
							{#if modeNote}
								<Card variant="note" padding="sm">
									<p class="text-xs text-muted">{modeNote}</p>
								</Card>
							{/if}

							<div class="grid gap-6 xl:grid-cols-[minmax(0,1fr)_24rem]">
								<!-- Left: Library Genre Catalog -->
								<section class="min-w-0 space-y-3" aria-labelledby="genres-catalog-heading">
									<Card variant="bordered" padding="none">
										<div
											class="flex flex-col gap-3 border-b border-line p-4 sm:flex-row sm:items-end sm:justify-between"
										>
											<div class="min-w-0">
												<h2 id="genres-catalog-heading" class="text-sm font-semibold text-title">
													Library genre catalog
												</h2>
												<p class="mt-0.5 text-xs text-muted">
													Every genre tag currently on tracks in your library and what your rules
													produce.
												</p>
											</div>
											<div class="flex flex-wrap items-center gap-2">
												<div class="w-full sm:w-48">
													<Input
														size="sm"
														label="Filter genres"
														placeholder="Filter genres..."
														icon={Search}
														bind:value={() => searchQuery, setSearchQuery}
													/>
												</div>
												<div class="min-w-0 flex-1 sm:w-36 sm:flex-none">
													<SelectField
														bare
														size="sm"
														label="Status"
														options={statusFilterOptions}
														bind:value={() => statusFilter, setStatusFilter}
													/>
												</div>
												<Button
													variant="outline"
													size="sm"
													disabled={visibleItems.length === 0}
													onclick={toggleSelectVisible}
												>
													{allVisibleSelected ? 'Deselect visible' : 'Select visible'}
												</Button>
											</div>
										</div>

										<div class="p-3 sm:p-4">
											<SelectionBar
												count={selectedSources.length}
												label="Selected library genres"
												onclear={() => (selectedSources = [])}
											>
												{#snippet actions()}
													<Button
														variant="outline"
														size="sm"
														icon={Tags}
														onclick={openMapForSelected}
													>
														Map selected...
													</Button>
													<Button variant="outline" size="sm" icon={Ban} onclick={blockSelected}>
														Block
													</Button>
												{/snippet}
											</SelectionBar>

											<QueryBoundary query={catalogQuery} what="library genre catalog">
												{#snippet loading()}
													<div class="space-y-2">
														<div class="skeleton h-12 rounded-field"></div>
														<div class="skeleton h-12 rounded-field"></div>
														<div class="skeleton h-12 rounded-field"></div>
													</div>
												{/snippet}
												{#snippet children(_loadedCatalog)}
													{#if (liveCatalog?.items.length ?? 0) === 0}
														<p class="py-8 text-center text-sm text-muted">
															No genre tags found in this library yet.
														</p>
													{:else if filteredItems.length === 0}
														<p class="py-8 text-center text-sm text-muted">
															No genres match this filter.
														</p>
													{:else}
														<div
															class="max-h-[38rem] overflow-y-auto rounded-field border border-line max-sm:max-h-[26rem]"
														>
															<ul class="divide-y divide-line">
																{#each visibleItems as item (item.folded_name)}
																	{@const checked = selectedSet.has(item.name)}
																	{@const hasExplicitRule = Boolean(findExistingAlias(item.name))}
																	<li
																		class="flex flex-col gap-2 px-3 py-2.5 sm:flex-row sm:items-center sm:justify-between sm:gap-4"
																	>
																		<div
																			class="flex min-w-0 flex-1 items-start gap-2.5 sm:items-center"
																		>
																			<input
																				type="checkbox"
																				class="checkbox checkbox-sm mt-0.5 shrink-0 sm:mt-0"
																				aria-label={`Select ${item.name}`}
																				{checked}
																				onchange={() => toggleRowSelection(item.name)}
																			/>
																			<div class="min-w-0 flex-1 space-y-0.5">
																				<div class="flex min-w-0 flex-wrap items-center gap-1.5">
																					<span
																						class="min-w-0 break-words text-sm font-medium text-title"
																					>
																						{item.name}
																					</span>
																					{#if item.variant_count > 1}
																						<span title={item.raw_spellings.join(', ')}>
																							<StatusChip tone="neutral" size="xs">
																								{item.variant_count} spellings
																							</StatusChip>
																						</span>
																					{/if}
																				</div>
																				<p class="font-mono text-xs text-muted tabular-nums">
																					{item.album_count}
																					{item.album_count === 1 ? 'album' : 'albums'}<span
																						aria-hidden="true"
																					>
																						&nbsp;·&nbsp;
																					</span>{item.track_count}
																					{item.track_count === 1 ? 'track' : 'tracks'}
																				</p>
																			</div>
																		</div>

																		<div
																			class="flex min-w-0 max-w-full flex-wrap items-center justify-between gap-2 pl-7 sm:max-w-[55%] sm:flex-nowrap sm:justify-end sm:pl-0"
																		>
																			<div
																				class="flex min-w-0 flex-wrap items-center gap-1.5 sm:justify-end"
																			>
																				<span
																					class="shrink-0 font-mono text-xs text-muted"
																					aria-hidden="true"
																				>
																					-&gt;
																				</span>
																				{#if item.status === 'blocked'}
																					<StatusChip tone="error" size="xs">Blocked</StatusChip>
																				{:else if item.mapped_to.length === 0}
																					<StatusChip tone="neutral" size="xs">Unmapped</StatusChip>
																				{:else}
																					{#each item.mapped_to as target (target)}
																						<StatusChip
																							tone={item.source === 'rule' ||
																							item.source === 'built_in_hierarchy'
																								? 'info'
																								: 'neutral'}
																							size="xs"
																							wrap
																							class="break-words"
																						>
																							{target}
																						</StatusChip>
																					{/each}
																				{/if}
																				<span class="shrink-0 font-mono text-xs text-muted">
																					{matchSourceLabel(item.source)}
																				</span>
																			</div>
																			<Button
																				variant="ghost"
																				size="xs"
																				class="shrink-0"
																				onclick={() => openMapForRow(item)}
																			>
																				{hasExplicitRule ? 'Edit' : 'Map'}
																			</Button>
																		</div>
																	</li>
																{/each}
															</ul>
															{#if hasMoreItems}
																<div class="border-t border-line p-2.5 text-center">
																	<Button
																		variant="outline"
																		size="xs"
																		onclick={() => (visibleCount += CATALOG_PAGE_SIZE)}
																	>
																		Show more ({visibleItems.length} / {filteredItems.length})
																	</Button>
																</div>
															{/if}
														</div>
													{/if}
												{/snippet}
											</QueryBoundary>
										</div>
									</Card>
								</section>

								<!-- Right: Genre Rules + Live Paper Test Slip -->
								<aside class="space-y-4 xl:sticky xl:top-20 xl:self-start" aria-label="Genre rules">
									<Card as="section" variant="bordered" padding="md">
										<div class="space-y-4">
											<div>
												<h2 class="text-sm font-semibold text-title">Genre rules</h2>
												<p class="mt-0.5 text-xs text-muted">
													Shape how genres collapse, case, and filter for "{activeProfile.name}".
												</p>
											</div>

											<div class="space-y-3">
												<ToggleRow
													label="Write genres"
													bind:checked={activeProfile.genres.enabled}
												/>

												{#if activeProfile.genres.enabled}
													<SelectField
														label="Write mode"
														size="sm"
														options={[
															{ value: 'fill_missing', label: 'Fill missing' },
															{ value: 'merge', label: 'Merge' },
															{ value: 'replace', label: 'Replace' }
														]}
														bind:value={activeProfile.genres.mode}
													/>
												{/if}

												<ToggleRow
													label="Collapse subgenres"
													description="Roll MusicBrainz subgenres up to their broad parent genre."
													bind:checked={
														() => Boolean(activeProfile.genres.collapse_subgenres),
														(on) => {
															activeProfile.genres.collapse_subgenres = on;
														}
													}
												/>

												<div class="grid gap-3 sm:grid-cols-2">
													<SelectField
														label="Casing"
														size="sm"
														options={casingOptions}
														bind:value={
															() => activeProfile.genres.casing ?? 'vocabulary',
															(next) => {
																activeProfile.genres.casing = next;
															}
														}
													/>
													<NumberField
														label="Max / track"
														size="sm"
														min={1}
														max={50}
														bind:value={activeProfile.genres.maximum_count}
													/>
												</div>
											</div>

											<div class="flex flex-wrap items-center gap-2 border-t border-line pt-3">
												<Button
													variant="outline"
													size="sm"
													icon={Package}
													onclick={() => (startersOpen = true)}
												>
													Starter packs...
												</Button>
												<Button
													variant="outline"
													size="sm"
													icon={FileCode2}
													onclick={() => (importExportOpen = true)}
												>
													Import / Export...
												</Button>
											</div>

											<details class="border-t border-line pt-3">
												<summary
													class="flex cursor-pointer list-none items-center justify-between text-xs font-semibold text-title"
												>
													<span>Saved mapping groups ({activeProfile.genres.aliases.length})</span>
													<ChevronDown class="size-4 text-muted" aria-hidden="true" />
												</summary>
												<div class="mt-3 space-y-2.5">
													{#if savedMappingGroups.length === 0}
														<p class="text-xs text-muted">
															No mapping rules yet. Map genres from the catalog or load a starter
															pack.
														</p>
													{:else}
														{#each savedMappingGroups as group (group.key)}
															<div
																class="space-y-1.5 rounded-field border border-line bg-base-200 p-2.5"
															>
																<p class="font-mono text-xs font-semibold text-title">
																	{group.targets.join(', ')}
																</p>
																<div class="flex flex-wrap gap-1.5">
																	{#each group.sources as source (source)}
																		<NameTag
																			name={source}
																			surface="base"
																			onremove={() => removeAliasesForSources([source])}
																		/>
																	{/each}
																</div>
															</div>
														{/each}
													{/if}
												</div>
											</details>

											<details class="border-t border-line pt-3">
												<summary
													class="flex cursor-pointer list-none items-center justify-between text-xs font-semibold text-title"
												>
													<span>Lists and local tags</span>
													<ChevronDown class="size-4 text-muted" aria-hidden="true" />
												</summary>
												<div class="mt-3 space-y-3">
													<ToggleRow
														label="Canonicalize genre names"
														bind:checked={activeProfile.genres.canonicalize}
													/>
													<ToggleRow
														label="Use existing local tags"
														description="Include file tags so unmatched albums can normalize their genres."
														bind:checked={
															() => activeProfile.genres.sources.includes('existing_local'),
															(on) => {
																activeProfile.genres.sources = toggled(
																	activeProfile.genres.sources,
																	'existing_local',
																	on
																);
															}
														}
													/>
													<TextAreaField
														label="Blocked genres (one per line)"
														rows={2}
														value={activeProfile.genres.denylist.join('\n')}
														oninput={(text) => {
															activeProfile.genres.denylist = lines(text);
														}}
													/>
													<TextAreaField
														label="Always allow (one per line)"
														rows={2}
														value={activeProfile.genres.allowlist.join('\n')}
														oninput={(text) => {
															activeProfile.genres.allowlist = lines(text);
														}}
													/>
													<TextAreaField
														label="Preferred casing (one per line)"
														rows={2}
														value={activeProfile.genres.preferred_casing.join('\n')}
														oninput={(text) => {
															activeProfile.genres.preferred_casing = lines(text);
														}}
													/>
												</div>
											</details>
										</div>
									</Card>

									<PaperPanel>
										{#snippet head()}
											<div class="flex items-center justify-between gap-2 px-4 py-2.5">
												<h3 class="font-mono text-xs font-semibold tracking-wider uppercase">
													Test a genre list
												</h3>
												<span class="font-mono text-xs text-muted tabular-nums">
													max {activeProfile.genres.maximum_count}
												</span>
											</div>
										{/snippet}

										<div class="space-y-3 p-4">
											<TextAreaField
												label="Genres to test"
												rows={2}
												placeholder="Pop/Rock, hip hop, indie pop, r&b, seen live"
												value={testInput}
												oninput={(text) => (testInput = text)}
											/>

											<div class="space-y-1.5">
												<p class="font-mono text-xs tracking-wider text-muted uppercase">Result</p>
												{#if testGenresList.length === 0}
													<p class="text-xs text-muted">
														Type comma-separated genres above to preview your rules.
													</p>
												{:else if testPreviewQuery.isError}
													<div class="flex flex-wrap items-center justify-between gap-2">
														<p class="text-xs text-error" role="alert">
															Could not preview these genres.
														</p>
														<Button
															variant="paper"
															size="xs"
															onclick={() => void testPreviewQuery.refetch()}
														>
															Retry
														</Button>
													</div>
												{:else if liveTestPreview}
													{#if liveTestPreview.output_genres.length === 0}
														<p class="text-xs text-muted">All input genres were filtered out.</p>
													{:else}
														<ol class="flex flex-wrap gap-1.5">
															{#each liveTestPreview.output_genres as genre, index (genre)}
																<li class="min-w-0 max-w-full">
																	<StatusChip tone="neutral" size="xs" wrap class="break-words">
																		{index + 1}. {genre}
																	</StatusChip>
																</li>
															{/each}
														</ol>
													{/if}
													{#if liveTestPreview.excluded_by_limit.length > 0}
														<p class="text-xs text-paper-warning">
															Excluded by limit: {liveTestPreview.excluded_by_limit.join(', ')}
														</p>
													{/if}
												{:else if testPreviewQuery.isPending}
													<div class="skeleton h-6 w-40 rounded-field"></div>
												{/if}
											</div>
										</div>

										{#snippet foot()}
											<p class="px-4 py-2.5 text-xs text-muted">
												Nothing is written to files here. Save rules, then run Organize.
											</p>
										{/snippet}
									</PaperPanel>
								</aside>
							</div>
						</div>
					{/if}
				</Tabs>
			</div>

			<SaveBar
				dirty={settings.dirty}
				{saving}
				tone={settings.requiresActivationCheck ? 'warning' : 'primary'}
				saveLabel={settings.requiresActivationCheck ? 'Review and turn on' : 'Save'}
				status={saveBarStatus}
				onsave={handleSave}
				ondiscard={handleDiscard}
			/>

			<GenreMapModal
				bind:open={mapModalOpen}
				sources={mapModalSources}
				initialTargets={mapModalInitialTargets}
				suggestions={canonicalSuggestions}
				hasExistingRule={mapModalHasExisting}
				onapply={(targets) => applyMapping(mapModalSources, targets)}
				onclear={() => removeAliasesForSources(mapModalSources)}
			/>

			<GenreStarterModal bind:open={startersOpen} onapply={applyStarterPack} />

			<GenreImportExportModal
				bind:open={importExportOpen}
				draftGenres={activeProfile.genres}
				profileId={activeProfile.id}
				rootId={selectedRootId || null}
				onimport={applyImportedRules}
			/>

			<ActivationSampleSheet
				bind:open={sampleSheetOpen}
				proposedSettings={sampleSheetSettings}
				widenedRootIds={sampleSheetRootIds}
				{roots}
				expectedSettingsRevision={settings.revision}
				expectedPolicyRevision={policyRevision}
				onconfirmed={handleActivationConfirmed}
			/>
		{/if}
	{/snippet}
</QueryBoundary>
