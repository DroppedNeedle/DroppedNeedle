<!--
	Library Management > Rules tab. Folders first: whether DroppedNeedle may
	organize each one, and automatic organizing with its triggers. Then what
	gets changed: presets over the per-aspect switches beside a live receipt
	of a real album, and the best-guess switch kept in Edition preferences.
	Then upkeep: media server refresh and history retention. A save that
	widens automatic writes goes through the 5-album Sample Check.
-->
<script lang="ts">
	import { TriangleAlert } from 'lucide-svelte';
	import { tick } from 'svelte';

	import {
		createClassifyLibraryManagementDriftMutation,
		createDeleteLibraryManagementProfileMutation,
		createPreviewLibraryManagementSettingsImpactMutation,
		createValidateLibraryManagementSettingsMutation
	} from '$lib/features/library-management/queries/LibraryManagementMutations.svelte';
	import {
		getLibraryManagementActivationHealthQuery,
		getLibraryManagementOverviewQuery,
		getLibraryManagementPresetDiffQuery
	} from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import type { LibraryRootSettings } from '$lib/features/library-management/queries/LibraryOperationsTypes';
	import type {
		LibraryManagementProfile,
		LibraryManagementProfileImportResponse,
		LibraryManagementSettings,
		LibraryManagementSettingsResponse,
		ManagementSampleReceiptResponse,
		ManagementScriptSettings
	} from '$lib/features/library-management/queries/types';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import UnsavedChangesGuard from '$lib/ui/UnsavedChangesGuard.svelte';
	import RulesChangesSection from './RulesChangesSection.svelte';
	import RulesFoldersSection from './RulesFoldersSection.svelte';
	import RulesProfileModals, {
		initialRulesModalState,
		type RulesModalState
	} from './RulesProfileModals.svelte';
	import RulesUpkeepSection from './RulesUpkeepSection.svelte';
	import { runManagementSettingsSave } from './managementSaveFlow';
	import { createManagementSettings } from './managementSettingsDraft.svelte';
	import {
		PRESET_GROUPS,
		applyPresetSelection,
		applyPresetToProfile,
		applyProfilePresetUpdates,
		buildProfileMenuItems,
		computeRulesSaveBarStatus,
		describePresetMatch,
		findPresetByOrigin,
		groupDiffers,
		hydrateProfile,
		isPresetGroupKey,
		isPresetUpdateAvailable,
		resetProfilePresetSection,
		resolveRecommendedPreset,
		type PresetGroupKey
	} from './rulesPresetHelpers';

	interface Props {
		roots: LibraryRootSettings[];
		policyRevision: string;
	}

	let { roots, policyRevision }: Props = $props();

	const settings = createManagementSettings(() => roots.map((root) => root.id));
	const section = settings.section;
	const isAdmin = () => authStore.isAdmin;
	const userId = () => authStore.user?.id;
	const overviewQuery = getLibraryManagementOverviewQuery(userId, isAdmin);
	const activationHealthQuery = getLibraryManagementActivationHealthQuery(userId, isAdmin);
	const validateMutation = createValidateLibraryManagementSettingsMutation();
	const impactMutation = createPreviewLibraryManagementSettingsImpactMutation();
	const classifyDriftMutation = createClassifyLibraryManagementDriftMutation();
	const deleteProfileMutation = createDeleteLibraryManagementProfileMutation();

	let selectedProfileId = $state('');
	let selectedSampleAlbumId = $state<string | null>(null);
	let liveReceipt = $state.raw<ManagementSampleReceiptResponse | null>(null);
	let sampleSheetSettings = $state.raw<LibraryManagementSettings | null>(null);
	let sampleSheetRootIds = $state.raw<string[]>([]);
	let modals = $state<RulesModalState>(initialRulesModalState());

	const activeProfile = $derived(
		settings.draft
			? (settings.draft.profiles.find((p) => p.id === selectedProfileId) ??
					settings.draft.profiles.find((p) => p.id === settings.draft?.default_profile_id) ??
					settings.draft.profiles[0] ??
					null)
			: null
	);
	const effectiveProfileId = $derived(activeProfile?.id ?? '');
	const presetMatch = $derived(
		activeProfile
			? describePresetMatch(activeProfile, settings.presets, settings.draft?.naming_scripts ?? [])
			: null
	);
	const persistedBuiltInProfileId = $derived(
		activeProfile?.preset_origin &&
			settings.persisted?.profiles.some(
				(p) => p.id === activeProfile.id && Boolean(p.preset_origin)
			)
			? activeProfile.id
			: null
	);
	const presetDiffQuery = getLibraryManagementPresetDiffQuery(
		userId,
		() => persistedBuiltInProfileId
	);
	const serverPresetProfile = $derived(
		presetDiffQuery.data?.preset_profile
			? hydrateProfile(presetDiffQuery.data.preset_profile)
			: null
	);
	const presetDiffGroups = $derived.by((): PresetGroupKey[] => {
		if (!activeProfile || !serverPresetProfile) return [];
		const snapshot = $state.snapshot(activeProfile) as LibraryManagementProfile;
		return PRESET_GROUPS.filter((group) => groupDiffers(snapshot, serverPresetProfile, group));
	});
	const presetUpgradeGroups = $derived(
		(presetDiffQuery.data?.version_upgrade_groups ?? []).filter(isPresetGroupKey)
	);
	const presetUpdateAvailable = $derived(
		isPresetUpdateAvailable(activeProfile, serverPresetProfile, presetUpgradeGroups)
	);

	const unreadable = $derived(settings.query.data?.settings_unreadable ?? false);
	const recycleBinWarning = $derived(settings.query.data?.recycle_bin_warning ?? null);
	const managedFields = $derived(settings.query.data?.managed_fields ?? []);
	const health = $derived(activationHealthQuery.isLoading ? null : activationHealthQuery.data);
	const staleRootIds = $derived(health?.stale_root_ids ?? []);
	const blockedRootIds = $derived(health?.blocked_root_ids ?? []);
	const blockedReason = $derived(health?.blocked_reason ?? null);
	const saving = $derived(
		section.saving ||
			settings.savingEdition ||
			validateMutation.isPending ||
			impactMutation.isPending ||
			classifyDriftMutation.isPending
	);
	const saveBarStatus = $derived(
		computeRulesSaveBarStatus({
			error: settings.error,
			sectionStatus: section.status,
			combinedDirty: settings.combinedDirty,
			requiresActivationCheck: settings.requiresActivationCheck,
			widenedCount: settings.widenedRootIds.length,
			saveMessage: settings.saveMessage
		})
	);

	function clearMessages(): void {
		settings.error = '';
		settings.saveMessage = '';
	}
	const rootLabel = (rootId: string): string =>
		roots.find((root) => root.id === rootId)?.label || 'Library folder';
	const openSampleSheetFor = (proposed: LibraryManagementSettings, targetRoots: string[]): void => {
		sampleSheetSettings = structuredClone(proposed);
		sampleSheetRootIds = [...targetRoots];
		modals.sampleSheetOpen = true;
	};

	function selectPreset(origin: string): void {
		const draft = settings.draft;
		if (!draft || !activeProfile) return;
		clearMessages();
		const switchedId = applyPresetSelection(draft, activeProfile, settings.presets, origin);
		if (switchedId) selectedProfileId = switchedId;
	}

	function resetToBasePreset(): void {
		const draft = settings.draft;
		if (!draft || !activeProfile || !presetMatch) return;
		const basePreset = findPresetByOrigin(settings.presets, presetMatch.baseOrigin);
		if (!basePreset) return;
		applyPresetToProfile(activeProfile, basePreset.profile, draft.naming_scripts);
		if (activeProfile.preset_origin && serverPresetProfile?.preset_version != null) {
			activeProfile.preset_version = serverPresetProfile.preset_version;
		}
	}

	function resetPresetSection(group: PresetGroupKey): void {
		if (!activeProfile || !serverPresetProfile) return;
		resetProfilePresetSection(
			activeProfile,
			serverPresetProfile,
			group,
			presetUpgradeGroups,
			(p) => $state.snapshot(p) as LibraryManagementProfile
		);
		clearMessages();
	}

	function applyAllPresetUpdates(): void {
		if (!activeProfile || !serverPresetProfile) return;
		applyProfilePresetUpdates(
			activeProfile,
			serverPresetProfile,
			presetUpgradeGroups,
			presetDiffGroups
		);
		clearMessages();
		modals.presetUpdateModalOpen = false;
	}

	function applyCustomizedProfile(next: {
		profile: LibraryManagementProfile;
		namingScripts: ManagementScriptSettings[];
		taggingScripts: ManagementScriptSettings[];
	}): void {
		const draft = settings.draft;
		if (!draft) return;
		draft.profiles = draft.profiles.map((item) =>
			item.id === next.profile.id ? next.profile : item
		);
		draft.naming_scripts = next.namingScripts;
		draft.tagging_scripts = next.taggingScripts;
		clearMessages();
	}

	function submitCreateProfile(name: string): void {
		const draft = settings.draft;
		if (!draft || !activeProfile || !name.trim()) return;
		const recommendedPreset = resolveRecommendedPreset(settings.presets);
		const recommendedProfile = recommendedPreset
			? draft.profiles.find((p) => p.preset_origin === recommendedPreset.origin)
			: undefined;
		const baseSource =
			modals.createModalMode === 'new' ? (recommendedProfile ?? activeProfile) : activeProfile;
		const created = settings.createCustomProfile(baseSource, name);
		if (!created) return;
		if (modals.createModalMode === 'new' && recommendedPreset) {
			applyPresetToProfile(created, recommendedPreset.profile, draft.naming_scripts);
		}
		selectedProfileId = created.id;
		modals.createModalOpen = false;
	}

	function submitRenameProfile(name: string, description: string): void {
		if (!activeProfile || !name.trim()) return;
		activeProfile.name = name.trim();
		activeProfile.description = description.trim();
		modals.renameModalOpen = false;
	}
	function handleImportedProfile(result: LibraryManagementProfileImportResponse): void {
		settings.acceptImport(result);
		selectedProfileId = result.profile.id;
	}
	function startStaleReconfirm(): void {
		if (!settings.persisted || settings.dirty || staleRootIds.length === 0) return;
		openSampleSheetFor($state.snapshot(settings.persisted), staleRootIds);
	}

	async function confirmDeleteProfile(): Promise<void> {
		const draft = settings.draft;
		if (!draft || !activeProfile) return;
		const target = activeProfile;
		const isPersisted = Boolean(settings.persisted?.profiles.some((p) => p.id === target.id));
		try {
			if (isPersisted) {
				const saved = await deleteProfileMutation.mutateAsync({
					profileId: target.id,
					request: { expected_settings_revision: settings.revision }
				});
				settings.acceptDelete(saved, target.id);
			} else {
				draft.profiles = draft.profiles.filter((profile) => profile.id !== target.id);
			}
			selectedProfileId = draft.default_profile_id || draft.profiles[0]?.id || '';
			modals.deleteConfirmOpen = false;
			toastStore.show({ message: `Deleted "${target.name}"`, type: 'success' });
		} catch (error) {
			settings.error =
				error instanceof Error && error.message ? error.message : 'Could not delete rule set.';
		}
	}

	const profileMenuItems = $derived(
		activeProfile && settings.draft
			? buildProfileMenuItems({
					profile: activeProfile,
					isDefault: activeProfile.id === settings.draft.default_profile_id,
					dirty: settings.dirty,
					deleteBlocker: settings.deleteBlocker(activeProfile, roots),
					onNew: () => ((modals.createModalMode = 'new'), (modals.createModalOpen = true)),
					onDuplicate: () => (
						(modals.createModalMode = 'duplicate'),
						(modals.createModalOpen = true)
					),
					onRename: () => (modals.renameModalOpen = true),
					onSetDefault: () => settings.setDefaultProfile(activeProfile.id),
					onExport: () => (modals.shareTarget = activeProfile),
					onImport: () => (modals.importOpen = true),
					onDelete: () => (modals.deleteConfirmOpen = true)
				})
			: []
	);

	const JUMP_TARGETS = ['rules-folders', 'rules-automatic'];
	let scrolledToHash = false;
	$effect(() => {
		if (scrolledToHash || !settings.draft) return;
		const target = window.location.hash.slice(1);
		if (!JUMP_TARGETS.includes(target)) return;
		scrolledToHash = true;
		void tick().then(() => document.getElementById(target)?.scrollIntoView({ block: 'start' }));
	});

	async function handleSave(): Promise<void> {
		await runManagementSettingsSave({
			settings,
			section,
			roots,
			unreadable,
			validate: (req) => validateMutation.mutateAsync(req),
			previewImpact: (req) => impactMutation.mutateAsync(req),
			classifyDrift: (req) => classifyDriftMutation.mutateAsync(req),
			onNeedsSampleCheck: openSampleSheetFor
		});
	}

	async function handleActivationConfirmed(
		saved: LibraryManagementSettingsResponse
	): Promise<boolean> {
		settings.accept(saved);
		const editionOk = settings.editionDirty ? await settings.saveEditionPreference() : true;
		void activationHealthQuery.refetch();
		void overviewQuery.refetch();
		return editionOk;
	}
</script>

<UnsavedChangesGuard />

<div class="space-y-8">
	<QueryBoundary query={section} what="your organization rules">
		{#snippet loading()}
			<div class="space-y-4">
				<div class="skeleton h-32 w-full rounded-box"></div>
				<div class="skeleton h-64 w-full rounded-box"></div>
			</div>
		{/snippet}
		{#snippet children(draft)}
			{#if unreadable}
				<div class="alert alert-warning text-sm" role="status">
					<TriangleAlert class="size-5 shrink-0" aria-hidden="true" />
					<div>
						<strong>Stored Library Management rules could not be read</strong>
						<p class="mt-0.5 text-xs">
							Automatic work is paused and default rules are shown below. Save to replace the
							unreadable settings.
						</p>
					</div>
				</div>
			{/if}

			{#if staleRootIds.length > 0 && !settings.dirty}
				<div
					class="flex flex-wrap items-center justify-between gap-3 rounded-box border border-warning/45 bg-warning/10 px-4 py-3 text-sm"
					role="status"
				>
					<div class="flex min-w-0 items-start gap-2.5">
						<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
						<div class="min-w-0">
							<p class="font-medium text-title">Automatic rules need a quick sample check</p>
							<p class="text-xs text-muted">
								Paused for {staleRootIds.map(rootLabel).join(', ')} until the updated rules are confirmed.
							</p>
						</div>
					</div>
					<Button variant="warning" size="xs" onclick={startStaleReconfirm}>
						Review and resume
					</Button>
				</div>
			{/if}

			{#if blockedRootIds.length > 0}
				<div
					class="flex items-start gap-2.5 rounded-box border border-error/45 bg-error/10 px-4 py-3 text-sm"
					role="alert"
				>
					<TriangleAlert class="mt-0.5 size-4 shrink-0 text-error" aria-hidden="true" />
					<div class="min-w-0">
						<p class="font-medium text-title">
							Automatic management is blocked for {blockedRootIds.map(rootLabel).join(', ')}
						</p>
						{#if blockedReason}
							<p class="mt-0.5 text-xs text-muted">{blockedReason}</p>
						{/if}
					</div>
				</div>
			{/if}

			<RulesFoldersSection
				{roots}
				{draft}
				saved={section.saved}
				activeProfileId={effectiveProfileId}
				defaultProfileName={settings.defaultProfile?.name ?? 'Default'}
				overviewRoots={overviewQuery.data?.roots ?? []}
				{staleRootIds}
				activationHealthLoading={activationHealthQuery.isLoading}
				assignmentFor={settings.assignmentFor}
				onSetRootManaged={(id, on) => (clearMessages(), settings.setRootManaged(id, on))}
				onSetRootAutomatic={(id, on) => (clearMessages(), settings.setRootAutomatic(id, on))}
				onSetAutomaticForRoots={(ids, on) => (
					clearMessages(),
					settings.setAutomaticForRoots(ids, on)
				)}
				onUpdateAssignment={settings.updateAssignment}
				onUpdateOverrides={settings.updateOverrides}
				onSetUnmatchedAlbums={(id, m) =>
					settings.editProfile(id, (p) => (p.identity.unmatched_albums = m))}
				onClearMessages={clearMessages}
			/>

			{#if activeProfile}
				<RulesChangesSection
					{draft}
					{activeProfile}
					{effectiveProfileId}
					presets={settings.presets}
					{presetMatch}
					{presetUpdateAvailable}
					{profileMenuItems}
					{liveReceipt}
					bind:selectedSampleAlbumId
					bind:manageUnconfirmed={settings.manageUnconfirmed}
					editionPrefsPending={settings.editionPrefsQuery.isPending}
					onSelectProfile={(id) => (selectedProfileId = id)}
					onSelectPreset={selectPreset}
					onResetPreset={resetToBasePreset}
					onOpenPresetUpdate={() => (modals.presetUpdateModalOpen = true)}
					onOpenCustomize={(tab) => ((modals.customizeTab = tab), (modals.customizeOpen = true))}
					onOpenMobileReceipt={() => (modals.mobileReceiptOpen = true)}
					onReceipt={(next) => (liveReceipt = next)}
					onEditProfile={(fn) => settings.editProfile(activeProfile.id, fn)}
				/>
			{/if}

			<RulesUpkeepSection
				{draft}
				persisted={settings.persisted}
				{activeProfile}
				{recycleBinWarning}
				onPatchDraft={settings.patchDraft}
				onPatchExternalRefresh={settings.patchExternalRefresh}
				onSetProfileRefresh={(on) =>
					activeProfile &&
					settings.editProfile(
						activeProfile.id,
						(p) => (p.notification.refresh_external_servers = on)
					)}
			/>

			<SaveBar
				sticky={true}
				dirty={settings.combinedDirty}
				{saving}
				tone={settings.requiresActivationCheck ? 'warning' : 'primary'}
				saveLabel={settings.requiresActivationCheck ? 'Review and turn on' : 'Save rules'}
				status={saveBarStatus}
				ondiscard={() => settings.discardAll()}
				onsave={handleSave}
			/>
		{/snippet}
	</QueryBoundary>
</div>

<RulesProfileModals
	{roots}
	{policyRevision}
	draft={settings.draft}
	{activeProfile}
	presets={settings.presets}
	{managedFields}
	settingsRevision={settings.revision}
	{serverPresetProfile}
	{presetDiffGroups}
	{presetUpgradeGroups}
	bind:selectedSampleAlbumId
	{sampleSheetSettings}
	{sampleSheetRootIds}
	bind:modals
	deletePending={deleteProfileMutation.isPending}
	onReceipt={(next) => (liveReceipt = next)}
	onApplyCustomized={applyCustomizedProfile}
	onResetPresetSection={resetPresetSection}
	onApplyAllPresetUpdates={applyAllPresetUpdates}
	onActivationConfirmed={handleActivationConfirmed}
	onImportedProfile={handleImportedProfile}
	onCreateProfile={submitCreateProfile}
	onRenameProfile={submitRenameProfile}
	onConfirmDelete={confirmDeleteProfile}
/>
