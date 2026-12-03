<!--
	Library Management > Rules tab: presets on top of 9 granular per-aspect
	controls, sticky live real-album 9-aspect Receipt, per-folder automation
	modes (Hands off / When I ask / Automatic), coordinated EditionPreferences
	best-guess toggle, and 5-album Sample Check for widening edits.
-->
<script lang="ts">
	import {
		ChevronDown,
		Copy,
		FileBraces,
		FileUp,
		Pencil,
		Plus,
		ReceiptText,
		RotateCcw,
		SlidersHorizontal,
		Star,
		Trash2,
		TriangleAlert
	} from 'lucide-svelte';

	import { ApiError } from '$lib/api/errors';
	import {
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
		LibraryManagementRootOverrides,
		LibraryManagementSettings,
		LibraryManagementSettingsResponse,
		ManagementSampleReceiptResponse,
		ManagementScriptSettings
	} from '$lib/features/library-management/queries/types';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import ContextMenu, { type MenuItem } from '$lib/ui/ContextMenu.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import NumberField from '$lib/ui/NumberField.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import RadioCards from '$lib/ui/RadioCards.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import UnsavedChangesGuard from '$lib/ui/UnsavedChangesGuard.svelte';
	import { same } from '$lib/ui/settingsSection.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import ActivationSampleSheet from './ActivationSampleSheet.svelte';
	import LibraryManagementRootPlacement from './LibraryManagementRootPlacement.svelte';
	import RecycleBinFolderAccept from './RecycleBinFolderAccept.svelte';
	import RulesCustomizeSheet, { type CustomizeTabId } from './RulesCustomizeSheet.svelte';
	import RulesProfileSharingModal from './RulesProfileSharingModal.svelte';
	import RulesReceiptPanel from './RulesReceiptPanel.svelte';
	import {
		RULE_PRESETS,
		activeAutomaticTriggerCount,
		applyPresetToProfile,
		applyRootAutomationMode,
		createManagementSettings,
		describePresetMatch,
		emptyOverrides,
		hydrateProfile,
		profileAcoustIdEnabled,
		profileTagWriteMode,
		rootAutomationMode,
		setProfileAcoustIdEnabled,
		setProfileMetadataEnabled,
		setProfileTagWriteMode,
		writesAutomatically,
		type RootAutomationMode,
		type RulePresetId
	} from './managementSettingsDraft.svelte';

	interface Props {
		roots: LibraryRootSettings[];
		policyRevision: string;
	}

	let { roots, policyRevision }: Props = $props();

	const settings = createManagementSettings();
	const section = settings.section;

	const overviewQuery = getLibraryManagementOverviewQuery(
		() => authStore.user?.id,
		() => authStore.isAdmin
	);
	const activationHealthQuery = getLibraryManagementActivationHealthQuery(
		() => authStore.user?.id,
		() => authStore.isAdmin
	);
	const validateMutation = createValidateLibraryManagementSettingsMutation();
	const impactMutation = createPreviewLibraryManagementSettingsImpactMutation();
	const deleteProfileMutation = createDeleteLibraryManagementProfileMutation();

	let selectedProfileId = $state<string>('');
	let selectedSampleAlbumId = $state<string | null>(null);
	let liveReceipt = $state<ManagementSampleReceiptResponse | null>(null);

	let mobileReceiptOpen = $state(false);
	let customizeOpen = $state(false);
	let customizeTab = $state<CustomizeTabId>('naming');
	let presetUpdateModalOpen = $state(false);

	let sampleSheetOpen = $state(false);
	let sampleSheetSettings = $state<LibraryManagementSettings | null>(null);
	let sampleSheetRootIds = $state<string[]>([]);

	let shareTarget = $state<LibraryManagementProfile | null>(null);
	let importOpen = $state(false);

	let createModalOpen = $state(false);
	let createModalMode = $state<'new' | 'duplicate'>('new');
	let newProfileName = $state('');
	let renameModalOpen = $state(false);
	let renameProfileName = $state('');
	let renameProfileDesc = $state('');
	let deleteConfirmOpen = $state(false);

	$effect(() => {
		const draft = settings.draft;
		if (!draft) return;
		const exists = draft.profiles.some((profile) => profile.id === selectedProfileId);
		if (!exists) {
			selectedProfileId = draft.default_profile_id || draft.profiles[0]?.id || '';
		}
	});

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

	const presetMatch = $derived(
		activeProfile ? describePresetMatch(activeProfile, settings.draft?.naming_scripts ?? []) : null
	);

	type PresetGroupKey =
		'metadata' | 'genres' | 'artwork' | 'organization' | 'enrichment' | 'identity' | 'notification';

	const PRESET_GROUPS: readonly PresetGroupKey[] = [
		'metadata',
		'genres',
		'artwork',
		'organization',
		'enrichment',
		'identity',
		'notification'
	];

	const PRESET_GROUP_COPY: Record<PresetGroupKey, { label: string; description: string }> = {
		metadata: {
			label: 'Tags',
			description: 'Tag write mode, field list, tag format and normalization.'
		},
		genres: {
			label: 'Genres',
			description: 'Genre sources, separator and maximum count.'
		},
		artwork: {
			label: 'Cover art',
			description: 'Embedded artwork and folder cover filename, format and size.'
		},
		organization: {
			label: 'Names & folders',
			description: 'Rename files, move into folders, naming script, sidecars and empty folders.'
		},
		enrichment: {
			label: 'Extra metadata',
			description: 'Lyrics and loudness analysis settings.'
		},
		identity: {
			label: 'Identification',
			description: 'Confidence threshold, unmatched album handling and AcoustID matching.'
		},
		notification: {
			label: 'Media server refresh',
			description: 'Whether this rule set triggers a refresh signal after writing.'
		}
	};

	const persistedBuiltInProfileId = $derived.by((): string | null => {
		if (!activeProfile?.preset_origin) return null;
		const persisted = settings.persisted;
		if (!persisted) return null;
		return persisted.profiles.some(
			(profile) => profile.id === activeProfile.id && Boolean(profile.preset_origin)
		)
			? activeProfile.id
			: null;
	});

	const presetDiffQuery = getLibraryManagementPresetDiffQuery(
		() => authStore.user?.id,
		() => persistedBuiltInProfileId
	);

	const serverPresetProfile = $derived.by((): LibraryManagementProfile | null => {
		const raw = presetDiffQuery.data?.preset_profile;
		return raw ? hydrateProfile(raw) : null;
	});

	function isPresetGroupKey(value: string): value is PresetGroupKey {
		return (PRESET_GROUPS as readonly string[]).includes(value);
	}

	function groupDiffers(
		current: LibraryManagementProfile,
		preset: LibraryManagementProfile,
		group: PresetGroupKey
	): boolean {
		return !same($state.snapshot(current[group]), preset[group]);
	}

	const presetDiffGroups = $derived.by((): PresetGroupKey[] => {
		if (!activeProfile || !serverPresetProfile) return [];
		return PRESET_GROUPS.filter((group) => groupDiffers(activeProfile, serverPresetProfile, group));
	});

	const presetUpgradeGroups = $derived.by((): PresetGroupKey[] => {
		const raw = presetDiffQuery.data?.version_upgrade_groups ?? [];
		return raw.filter(isPresetGroupKey);
	});

	const presetUpdateAvailable = $derived.by((): boolean => {
		if (!activeProfile?.preset_origin || !serverPresetProfile) return false;
		const targetVersion = serverPresetProfile.preset_version;
		const currentVersion = activeProfile.preset_version;
		if (targetVersion != null && currentVersion != null) {
			return currentVersion < targetVersion;
		}
		return presetUpgradeGroups.length > 0;
	});

	function copyPresetGroup(
		target: LibraryManagementProfile,
		source: LibraryManagementProfile,
		group: PresetGroupKey
	): void {
		switch (group) {
			case 'metadata':
				target.metadata = structuredClone(source.metadata);
				break;
			case 'genres':
				target.genres = structuredClone(source.genres);
				break;
			case 'artwork':
				target.artwork = structuredClone(source.artwork);
				break;
			case 'organization':
				target.organization = structuredClone(source.organization);
				break;
			case 'enrichment':
				target.enrichment = structuredClone(source.enrichment);
				break;
			case 'identity':
				target.identity = structuredClone(source.identity);
				break;
			case 'notification':
				target.notification = structuredClone(source.notification);
				break;
		}
	}

	function resetPresetSection(group: PresetGroupKey): void {
		if (!activeProfile || !serverPresetProfile) return;
		copyPresetGroup(activeProfile, serverPresetProfile, group);
		if (
			serverPresetProfile.preset_version != null &&
			presetUpgradeGroups.every(
				(upgradeGroup) => !groupDiffers(activeProfile, serverPresetProfile, upgradeGroup)
			)
		) {
			activeProfile.preset_version = serverPresetProfile.preset_version;
		}
		settings.error = '';
		settings.saveMessage = '';
	}

	function applyAllPresetUpdates(): void {
		if (!activeProfile || !serverPresetProfile) return;
		const groupsToReset = presetUpgradeGroups.length > 0 ? presetUpgradeGroups : presetDiffGroups;
		for (const group of groupsToReset) {
			copyPresetGroup(activeProfile, serverPresetProfile, group);
		}
		if (serverPresetProfile.preset_version != null) {
			activeProfile.preset_version = serverPresetProfile.preset_version;
		}
		settings.error = '';
		settings.saveMessage = '';
		presetUpdateModalOpen = false;
	}

	const presetRadioOptions = RULE_PRESETS.map((preset) => ({
		value: preset.id,
		label: preset.recommended ? `${preset.label} (Recommended)` : preset.label,
		description: preset.description
	}));

	const unreadable = $derived(settings.query.data?.settings_unreadable ?? false);
	const recycleBinWarning = $derived(settings.query.data?.recycle_bin_warning ?? null);
	const managedFields = $derived(settings.query.data?.managed_fields ?? []);

	const staleRootIds = $derived(
		activationHealthQuery.isLoading ? [] : (activationHealthQuery.data?.stale_root_ids ?? [])
	);
	const blockedRootIds = $derived(
		activationHealthQuery.isLoading ? [] : (activationHealthQuery.data?.blocked_root_ids ?? [])
	);
	const blockedReason = $derived(
		activationHealthQuery.isLoading ? null : (activationHealthQuery.data?.blocked_reason ?? null)
	);

	const saving = $derived(
		section.saving ||
			settings.savingEdition ||
			validateMutation.isPending ||
			impactMutation.isPending
	);

	const saveBarStatus = $derived.by(() => {
		if (settings.error) return { tone: 'error' as const, message: settings.error };
		if (section.status?.tone === 'error') return section.status;
		if (settings.combinedDirty && settings.requiresActivationCheck) {
			const count = settings.widenedRootIds.length;
			return {
				tone: 'info' as const,
				message: `Automatic rules widened for ${count} ${count === 1 ? 'folder' : 'folders'}. Review 5 sample albums before turning on.`
			};
		}
		if (settings.combinedDirty) {
			return { tone: 'info' as const, message: 'Unsaved rule changes.' };
		}
		if (settings.saveMessage) return { tone: 'success' as const, message: settings.saveMessage };
		if (section.status) return section.status;
		return null;
	});

	const mobileSummaryText = $derived.by(() => {
		if (!liveReceipt) return 'Loading sample album...';
		const pathSample =
			liveReceipt.naming_and_paths.samples.find((item) => item.changed) ??
			liveReceipt.naming_and_paths.samples[0];
		if (
			(liveReceipt.naming_and_paths.rename_enabled || liveReceipt.naming_and_paths.move_enabled) &&
			pathSample
		) {
			return pathSample.after_relative_path;
		}
		const activeParts: string[] = [];
		if (liveReceipt.tags.enabled) activeParts.push('tags');
		if (liveReceipt.genres.enabled) activeParts.push('genres');
		if (liveReceipt.embedded_artwork.enabled || liveReceipt.external_cover.enabled) {
			activeParts.push('artwork');
		}
		return activeParts.length > 0 ? `Updates ${activeParts.join(', ')}` : 'No file changes';
	});

	function rootLabel(rootId: string): string {
		return roots.find((root) => root.id === rootId)?.label || 'Library folder';
	}

	function selectPreset(presetId: RulePresetId): void {
		const draft = settings.draft;
		if (!draft || !activeProfile) return;
		settings.error = '';
		settings.saveMessage = '';

		// If viewing a built-in preset and another built-in profile matches this preset,
		// switch cleanly without mutating preset_origin (keeps backend provenance valid).
		if (activeProfile.preset_origin !== null) {
			const matchingBuiltIn = draft.profiles.find((profile) => profile.preset_origin === presetId);
			if (matchingBuiltIn) {
				const wasDefault = activeProfile.id === draft.default_profile_id;
				if (describePresetMatch(matchingBuiltIn, draft.naming_scripts).changeCount > 0) {
					applyPresetToProfile(matchingBuiltIn, presetId, draft.naming_scripts);
				}
				selectedProfileId = matchingBuiltIn.id;
				if (wasDefault) draft.default_profile_id = matchingBuiltIn.id;
				return;
			}
		}
		applyPresetToProfile(activeProfile, presetId, draft.naming_scripts);
	}

	function resetToBasePreset(): void {
		const draft = settings.draft;
		if (!draft || !activeProfile || !presetMatch) return;
		applyPresetToProfile(activeProfile, presetMatch.baseOrigin, draft.naming_scripts);
		if (activeProfile.preset_origin && serverPresetProfile?.preset_version != null) {
			activeProfile.preset_version = serverPresetProfile.preset_version;
		}
	}

	function openCustomize(tab: CustomizeTabId): void {
		customizeTab = tab;
		customizeOpen = true;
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
		settings.error = '';
		settings.saveMessage = '';
	}

	function openCreateModal(mode: 'new' | 'duplicate', prefill = ''): void {
		createModalMode = mode;
		newProfileName = prefill;
		createModalOpen = true;
	}

	function submitCreateProfile(): void {
		const draft = settings.draft;
		if (!draft || !activeProfile || !newProfileName.trim()) return;
		const recommendedProfile = draft.profiles.find(
			(profile) => profile.preset_origin === 'names_folders_and_missing_tags'
		);
		const baseSource =
			createModalMode === 'new' ? (recommendedProfile ?? activeProfile) : activeProfile;
		const created = settings.createCustomProfile(baseSource, newProfileName);
		if (created) {
			if (createModalMode === 'new') {
				applyPresetToProfile(created, 'names_folders_and_missing_tags', draft.naming_scripts);
			}
			selectedProfileId = created.id;
			createModalOpen = false;
			newProfileName = '';
		}
	}

	function openRenameModal(): void {
		if (!activeProfile) return;
		renameProfileName = activeProfile.name;
		renameProfileDesc = activeProfile.description;
		renameModalOpen = true;
	}

	function submitRenameProfile(): void {
		if (!activeProfile || !renameProfileName.trim()) return;
		activeProfile.name = renameProfileName.trim();
		activeProfile.description = renameProfileDesc.trim();
		renameModalOpen = false;
	}

	async function confirmDeleteProfile(): Promise<void> {
		const draft = settings.draft;
		if (!draft || !activeProfile) return;
		const target = activeProfile;
		const isPersisted = Boolean(
			settings.persisted?.profiles.some((profile) => profile.id === target.id)
		);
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
			deleteConfirmOpen = false;
			toastStore.show({ message: `Deleted "${target.name}"`, type: 'success' });
		} catch (error) {
			settings.error =
				error instanceof Error && error.message ? error.message : 'Could not delete rule set.';
		}
	}

	function handleImportedProfile(result: LibraryManagementProfileImportResponse): void {
		settings.acceptImport(result);
		selectedProfileId = result.profile.id;
	}

	const profileMenuItems = $derived.by((): MenuItem[] => {
		const profile = activeProfile;
		const draft = settings.draft;
		if (!profile || !draft) return [];
		const isDefault = profile.id === draft.default_profile_id;
		const deleteBlocker = settings.deleteBlocker(profile, roots);
		const canDelete = !profile.preset_origin && deleteBlocker === null;
		const items: MenuItem[] = [
			{
				label: 'New rule set',
				icon: Plus,
				onclick: () => openCreateModal('new', '')
			},
			{
				label: 'Duplicate',
				icon: Copy,
				onclick: () => openCreateModal('duplicate', `${profile.name} copy`)
			},
			{
				label: 'Rename',
				icon: Pencil,
				disabled: Boolean(profile.preset_origin),
				onclick: openRenameModal
			},
			{
				label: isDefault ? 'Library default' : 'Set as default',
				icon: Star,
				disabled: isDefault,
				onclick: () => settings.setDefaultProfile(profile.id)
			},
			{
				label: 'Export JSON / code',
				icon: FileBraces,
				disabled: settings.dirty,
				onclick: () => (shareTarget = profile)
			},
			{
				label: 'Import rule set',
				icon: FileUp,
				onclick: () => (importOpen = true)
			}
		];
		if (!profile.preset_origin) {
			items.push({
				label: deleteBlocker ? `Delete (${deleteBlocker})` : 'Delete rule set',
				icon: Trash2,
				disabled: !canDelete,
				className: canDelete ? 'text-error' : '',
				onclick: () => (deleteConfirmOpen = true)
			});
		}
		return items;
	});

	function handleFolderModeChange(rootId: string, mode: RootAutomationMode): void {
		settings.error = '';
		settings.saveMessage = '';
		settings.updateAssignment(rootId, (assignment) => applyRootAutomationMode(assignment, mode));
	}

	function openSampleSheetFor(proposed: LibraryManagementSettings, targetRoots: string[]): void {
		sampleSheetSettings = structuredClone(proposed);
		sampleSheetRootIds = [...targetRoots];
		sampleSheetOpen = true;
	}

	function isActivationRefusal(error: unknown): boolean {
		return error instanceof ApiError && error.code === 'ACTIVATION_CONFIRMATION_REQUIRED';
	}

	function checkFailure(error: unknown): string {
		if (error instanceof ApiError && error.status >= 400 && error.status < 500) {
			return error.message;
		}
		return 'Could not save rule changes. Try again.';
	}

	function mergeRootIds(first: string[], second: string[]): string[] {
		const merged: string[] = [];
		for (const id of [...first, ...second]) {
			if (!merged.includes(id)) merged.push(id);
		}
		return merged;
	}

	async function handleSave(): Promise<void> {
		settings.error = '';
		settings.saveMessage = '';

		// Case 1: Only `manage_unconfirmed` (EditionPreferences) changed.
		if (!settings.dirty && settings.editionDirty) {
			const ok = await settings.saveEditionPreference();
			if (ok) settings.saveMessage = 'Saved.';
			return;
		}

		const proposed = settings.snapshot();
		if (!proposed) return;

		// Unreadable settings repair save bypasses impact checks.
		if (unreadable) {
			await section.save();
			if (section.status?.tone === 'error') return;
			if (settings.editionDirty) {
				await settings.saveEditionPreference();
			}
			return;
		}

		// Always validate and check backend impact so widening or stale active roots are never missed.
		let impactAffectedActive: string[];
		let backendRequiresPreview: boolean;
		try {
			await validateMutation.mutateAsync({
				settings: proposed,
				expected_settings_revision: settings.revision
			});
			const impact = await impactMutation.mutateAsync({
				settings: proposed,
				expected_settings_revision: settings.revision
			});
			if (impact.stale) {
				settings.error = 'These settings changed elsewhere. Discard to load the latest.';
				return;
			}
			backendRequiresPreview = impact.preview_required;
			impactAffectedActive = impact.affected_root_ids.filter((rootId) => {
				const assignment = proposed.root_assignments.find((item) => item.root_id === rootId);
				return Boolean(assignment && writesAutomatically(assignment));
			});
		} catch (error) {
			settings.error = checkFailure(error);
			return;
		}

		// Case 2: Frontend or backend detected widening / unconfirmed automatic folders.
		const sampleRoots = mergeRootIds(
			settings.widenedRootIds,
			backendRequiresPreview ? impactAffectedActive : []
		);
		if (sampleRoots.length > 0) {
			openSampleSheetFor(proposed, sampleRoots);
			return;
		}

		// Case 3: Harmless or narrowing management save (with backend code fallback on save).
		await section.save();
		if (section.status?.tone === 'error') {
			if (isActivationRefusal(section.lastError)) {
				const activeRoots = proposed.root_assignments
					.filter(writesAutomatically)
					.map((item) => item.root_id);
				if (activeRoots.length > 0) {
					settings.error = '';
					openSampleSheetFor(proposed, activeRoots);
				}
			}
			return;
		}
		if (settings.editionDirty) {
			const ok = await settings.saveEditionPreference();
			if (!ok) return;
		}
		settings.saveMessage = 'Saved.';
	}

	async function handleActivationConfirmed(
		saved: LibraryManagementSettingsResponse
	): Promise<boolean> {
		settings.accept(saved);
		let editionOk = true;
		if (settings.editionDirty) {
			editionOk = await settings.saveEditionPreference();
		}
		void activationHealthQuery.refetch();
		void overviewQuery.refetch();
		return editionOk;
	}

	function startStaleReconfirm(): void {
		if (!settings.persisted || settings.dirty || staleRootIds.length === 0) return;
		openSampleSheetFor($state.snapshot(settings.persisted), staleRootIds);
	}

	type BooleanOverrideKey =
		| 'metadata_enabled'
		| 'genres_enabled'
		| 'embedded_artwork_enabled'
		| 'external_artwork_enabled'
		| 'rename_enabled'
		| 'move_enabled'
		| 'move_sidecars';

	const booleanOverrides: Array<{ key: BooleanOverrideKey; label: string }> = [
		{ key: 'metadata_enabled', label: 'Write tags' },
		{ key: 'genres_enabled', label: 'Genres' },
		{ key: 'embedded_artwork_enabled', label: 'Embed cover art' },
		{ key: 'external_artwork_enabled', label: 'Folder cover' },
		{ key: 'rename_enabled', label: 'Rename files' },
		{ key: 'move_enabled', label: 'Move into folders' },
		{ key: 'move_sidecars', label: 'Move sidecars' }
	];

	const overrideChoices: Array<{ value: '' | 'true' | 'false'; label: string }> = [
		{ value: '', label: 'Inherit rule set' },
		{ value: 'true', label: 'On' },
		{ value: 'false', label: 'Off' }
	];

	function nullableBoolean(value: string): boolean | null {
		return value === '' ? null : value === 'true';
	}

	function setRootMultiDiscMode(
		rootId: string,
		mode: LibraryManagementRootOverrides['multi_disc_naming_mode']
	): void {
		const scripts = settings.draft?.naming_scripts ?? [];
		const current = settings.assignmentFor(rootId).overrides;
		settings.updateOverrides(rootId, {
			multi_disc_naming_mode: mode,
			multi_disc_naming_script_id:
				mode === 'script' ? (current?.multi_disc_naming_script_id ?? scripts[0]?.id ?? null) : null
		});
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

			<!-- SECTION 1: WHAT CHANGES -->
			{#if activeProfile}
				{@const creditsEnabled =
					activeProfile.metadata.relationships.enabled || profileAcoustIdEnabled(activeProfile)}
				{@const enrichmentEnabled =
					activeProfile.enrichment.lyrics.enabled || activeProfile.enrichment.replaygain.enabled}
				<section class="space-y-4" aria-labelledby="rules-what-changes-heading">
					<h2
						id="rules-what-changes-heading"
						class="font-mono text-xs font-semibold tracking-wider text-muted uppercase"
					>
						What changes
					</h2>

					<div class="grid gap-6 xl:grid-cols-[minmax(0,1fr)_23rem] xl:items-start">
						<div class="min-w-0 space-y-4">
							<!-- Compact Live Receipt bar below 1280px -->
							<div
								class="flex items-center justify-between gap-3 rounded-box border border-line bg-base-200/70 px-3.5 py-2.5 xl:hidden"
							>
								<div class="min-w-0 flex-1">
									<p class="truncate text-xs font-semibold text-title">
										Live receipt · {liveReceipt?.album_title ?? 'Sample album'}
									</p>
									<p class="truncate font-mono text-[11px] text-muted">{mobileSummaryText}</p>
								</div>
								<Button
									variant="outline"
									size="xs"
									icon={ReceiptText}
									onclick={() => (mobileReceiptOpen = true)}
								>
									Receipt
								</Button>
							</div>

							<!-- Compact Profile Switcher + Context Menu -->
							<div class="flex flex-wrap items-center justify-between gap-2">
								<div class="flex min-w-0 flex-wrap items-center gap-2">
									{#if draft.profiles.length > 1}
										<span class="text-xs font-medium text-muted">Rule set:</span>
										<SelectField
											bare
											size="sm"
											label="Active rule set"
											options={draft.profiles.map((profile) => ({
												value: profile.id,
												label:
													profile.id === draft.default_profile_id
														? `${profile.name} (Default)`
														: profile.name
											}))}
											bind:value={selectedProfileId}
										/>
									{:else}
										<span class="text-sm font-semibold text-title">{activeProfile.name}</span>
										<StatusChip size="xs">Default</StatusChip>
									{/if}
								</div>
								<ContextMenu
									trigger="button"
									size="sm"
									label="Rule set actions"
									items={profileMenuItems}
									position="end"
								/>
							</div>

							<!-- 2x2 Preset RadioCards -->
							<RadioCards
								label="Rule presets"
								class="sm:grid-cols-2"
								options={presetRadioOptions}
								value={presetMatch?.selectedPreset ?? ('' as RulePresetId)}
								onchange={selectPreset}
							/>

							<!-- Always-reserved preset status line (fixed height, zero layout shift) -->
							<div
								class="flex h-9 flex-nowrap items-center justify-between gap-2 rounded-field border border-line bg-base-200/40 px-3 text-xs"
								role="status"
								aria-live="polite"
							>
								<div class="flex min-w-0 flex-1 items-center gap-2">
									{#if presetMatch && presetMatch.changeCount > 0}
										<StatusChip size="xs" tone="info" class="shrink-0">Custom</StatusChip>
										<span class="min-w-0 truncate text-muted">
											Based on <strong class="font-medium text-title">
												{presetMatch.baseLabel}
											</strong>
											· {presetMatch.changeCount}
											{presetMatch.changeCount === 1 ? 'change' : 'changes'}
										</span>
									{:else if presetMatch}
										<StatusChip size="xs" class="shrink-0">Preset</StatusChip>
										<span class="min-w-0 truncate text-muted">{presetMatch.baseLabel}</span>
									{/if}
								</div>
								<div class="flex shrink-0 items-center gap-1.5">
									{#if presetUpdateAvailable}
										<Button
											variant="outline"
											size="xs"
											onclick={() => (presetUpdateModalOpen = true)}
										>
											Updated preset available
										</Button>
									{/if}
									<div
										class={presetMatch && presetMatch.changeCount > 0
											? 'shrink-0'
											: 'pointer-events-none invisible shrink-0'}
										aria-hidden={!(presetMatch && presetMatch.changeCount > 0)}
									>
										<Button
											variant="ghost"
											size="xs"
											icon={RotateCcw}
											tabindex={presetMatch && presetMatch.changeCount > 0 ? 0 : -1}
											onclick={resetToBasePreset}
										>
											Reset
										</Button>
									</div>
								</div>
							</div>

							<!-- Group 1: Where files live -->
							<Card as="section" variant="bordered" padding="none">
								<div
									class="flex items-center justify-between gap-2 border-b border-base-content/10 px-4 py-2.5"
								>
									<h3 class="font-mono text-xs font-semibold tracking-wider text-muted uppercase">
										Where files live
									</h3>
									<Button variant="ghost" size="xs" onclick={() => openCustomize('naming')}>
										Customize naming...
									</Button>
								</div>
								<div class="divide-y divide-base-content/10">
									<div class="px-4 py-3">
										<ToggleRow
											label="Rename files"
											description="Format track filenames using your naming rules."
											bind:checked={activeProfile.organization.rename_enabled}
										/>
									</div>
									<div class="px-4 py-3">
										<ToggleRow
											label="Move into folders"
											description="Organize albums into folders inside their library folder."
											bind:checked={activeProfile.organization.move_enabled}
										/>
									</div>
									<div class="px-4 py-3">
										<ToggleRow
											label="Move sidecars"
											description="cover, booklet, cue, log, lrc, ttml"
											bind:checked={activeProfile.organization.move_sidecars}
										/>
									</div>
								</div>
							</Card>

							<!-- Group 2: What is inside files -->
							<Card as="section" variant="bordered" padding="none">
								<div
									class="flex items-center justify-between gap-2 border-b border-base-content/10 px-4 py-2.5"
								>
									<h3 class="font-mono text-xs font-semibold tracking-wider text-muted uppercase">
										What is inside files
									</h3>
									<Button variant="ghost" size="xs" onclick={() => openCustomize('tags')}>
										Customize tags...
									</Button>
								</div>
								<div class="divide-y divide-base-content/10">
									<div class="px-4 py-3">
										<ToggleRow
											label="Write tags"
											description="Write MusicBrainz metadata tags into your audio files."
											reserveControl
											bind:checked={
												() => activeProfile.metadata.enabled,
												(on) => setProfileMetadataEnabled(activeProfile, on)
											}
										>
											{#snippet control()}
												{#if activeProfile.metadata.enabled}
													<div
														class="flex flex-col items-start gap-2 sm:flex-row sm:items-center sm:gap-3"
													>
														<SelectField
															bare
															size="sm"
															label="Metadata tag write mode"
															options={[
																{ value: 'fill_missing', label: 'Fill missing' },
																{ value: 'replace', label: 'Replace' }
															]}
															bind:value={
																() => profileTagWriteMode(activeProfile),
																(mode) => setProfileTagWriteMode(activeProfile, mode)
															}
														/>
														<ToggleRow
															leading
															label="Normalize / heal tags"
															bind:checked={activeProfile.metadata.normalize_tags}
														/>
													</div>
												{/if}
											{/snippet}
										</ToggleRow>
									</div>

									<div class="px-4 py-3">
										<ToggleRow
											label="Genres"
											description="Write genre tags from MusicBrainz or ListenBrainz."
											reserveControl
											bind:checked={activeProfile.genres.enabled}
										>
											{#snippet control()}
												{#if activeProfile.genres.enabled}
													<SelectField
														bare
														size="sm"
														label="Genre write mode"
														options={[
															{ value: 'fill_missing', label: 'Fill missing' },
															{ value: 'merge', label: 'Merge' },
															{ value: 'replace', label: 'Replace' }
														]}
														bind:value={activeProfile.genres.mode}
													/>
												{/if}
											{/snippet}
										</ToggleRow>
									</div>

									<div class="px-4 py-3">
										<ToggleRow
											label="Credits & AcoustID"
											description="Composer, performer, producer credits and audio fingerprints."
											disabled={!activeProfile.metadata.enabled}
											reserveControl
											bind:checked={
												() => activeProfile.metadata.enabled && creditsEnabled,
												(on) => {
													activeProfile.metadata.relationships.enabled = on;
													setProfileAcoustIdEnabled(activeProfile, on);
												}
											}
										>
											{#snippet control()}
												{#if activeProfile.metadata.enabled && creditsEnabled}
													<div
														class="flex flex-col items-start gap-2 sm:flex-row sm:items-center sm:gap-3"
													>
														<ToggleRow
															leading
															label="Relationship credits"
															bind:checked={activeProfile.metadata.relationships.enabled}
														/>
														<ToggleRow
															leading
															label="AcoustID"
															bind:checked={
																() => profileAcoustIdEnabled(activeProfile),
																(on) => setProfileAcoustIdEnabled(activeProfile, on)
															}
														/>
													</div>
												{/if}
											{/snippet}
										</ToggleRow>
									</div>

									<div class="px-4 py-3">
										<ToggleRow
											label="Lyrics & ReplayGain"
											description="Optional lyrics and volume leveling tags."
											bind:checked={
												() => enrichmentEnabled,
												(on) => {
													activeProfile.enrichment.lyrics.enabled = on;
													activeProfile.enrichment.replaygain.enabled = on;
													if (on && activeProfile.enrichment.replaygain.mode === 'preserve') {
														activeProfile.enrichment.replaygain.mode = 'fill_missing';
													}
												}
											}
										>
											{#snippet control()}
												{#if enrichmentEnabled}
													<div
														class="flex flex-col items-start gap-2 sm:flex-row sm:items-center sm:gap-3"
													>
														<ToggleRow
															leading
															label="Lyrics"
															bind:checked={activeProfile.enrichment.lyrics.enabled}
														/>
														<ToggleRow
															leading
															label="ReplayGain"
															bind:checked={activeProfile.enrichment.replaygain.enabled}
														/>
														{#if activeProfile.enrichment.replaygain.enabled}
															<SelectField
																bare
																size="sm"
																label="ReplayGain policy"
																options={[
																	{ value: 'fill_missing', label: 'Fill missing' },
																	{ value: 'preserve', label: 'Preserve' },
																	{ value: 'replace', label: 'Replace' }
																]}
																bind:value={activeProfile.enrichment.replaygain.mode}
															/>
														{/if}
													</div>
												{/if}
											{/snippet}
										</ToggleRow>
									</div>
								</div>
							</Card>

							<!-- Group 3: Artwork -->
							<Card as="section" variant="bordered" padding="none">
								<div
									class="flex items-center justify-between gap-2 border-b border-base-content/10 px-4 py-2.5"
								>
									<h3 class="font-mono text-xs font-semibold tracking-wider text-muted uppercase">
										Artwork
									</h3>
									<Button variant="ghost" size="xs" onclick={() => openCustomize('artwork')}>
										Customize artwork...
									</Button>
								</div>
								<div class="divide-y divide-base-content/10">
									<div class="px-4 py-3">
										<ToggleRow
											label="Embed cover art"
											description="Write front cover art into each audio file."
											bind:checked={activeProfile.artwork.embedded_enabled}
										/>
									</div>
									<div class="px-4 py-3">
										<ToggleRow
											label="Save cover image beside tracks"
											description="Write cover.jpg in the album folder when missing."
											bind:checked={activeProfile.artwork.external_enabled}
										/>
									</div>
									<div class="px-4 py-3">
										<ToggleRow
											label="Use edition's archive cover"
											description="Use Cover Art Archive's front cover for the accepted edition. Replaced folder covers go to the recycle bin."
											disabled={!activeProfile.artwork.embedded_enabled &&
												!activeProfile.artwork.external_enabled}
											bind:checked={
												() => activeProfile.artwork.use_edition_cover ?? false,
												(on) => (activeProfile.artwork.use_edition_cover = on)
											}
										/>
									</div>
								</div>
							</Card>
						</div>

						<!-- Desktop Sticky Right Column: PaperPanel Live Receipt -->
						<aside
							class="hidden xl:sticky xl:top-4 xl:block"
							aria-label="Live album preview receipt"
						>
							<RulesReceiptPanel
								profile={activeProfile}
								namingScripts={draft.naming_scripts}
								taggingScripts={draft.tagging_scripts}
								bind:selectedAlbumId={selectedSampleAlbumId}
								bind:receipt={liveReceipt}
								sticky
							/>
						</aside>
					</div>
				</section>
			{/if}

			<!-- SECTION 2: WHEN IT RUNS -->
			<section class="space-y-4" aria-labelledby="rules-when-runs-heading">
				<h2
					id="rules-when-runs-heading"
					class="font-mono text-xs font-semibold tracking-wider text-muted uppercase"
				>
					When it runs
				</h2>

				<!-- Top safety card -->
				<Card as="section" variant="bordered" padding="none">
					<div class="divide-y divide-base-content/10">
						<div class="px-4 py-3">
							<ToggleRow
								label="Also organize best-guess matches"
								description="Include matches DroppedNeedle is less sure of instead of holding them in Organize to check first."
								disabled={settings.editionPrefsQuery.isPending}
								bind:checked={settings.manageUnconfirmed}
							/>
						</div>
						{#if activeProfile}
							<div class="px-4 py-3">
								<ToggleRow
									label="Also organize unmatched albums from local tags"
									description="Move and rename albums with no MusicBrainz match using their existing file tags only."
									bind:checked={
										() => activeProfile.identity.unmatched_albums === 'local_tags',
										(on) => (activeProfile.identity.unmatched_albums = on ? 'local_tags' : 'skip')
									}
								/>
							</div>
						{/if}
					</div>
					<div class="border-t border-base-content/10 px-4 py-2.5 text-xs text-muted">
						New downloads and drops land using your Import naming script in
						<a class="link link-primary" href={withBasePath('/settings?tab=library')}>
							Settings &gt; Library
						</a>.
					</div>
				</Card>

				<!-- One card per library folder -->
				{#if roots.length === 0}
					<Card variant="bordered" padding="md">
						<p class="text-sm text-muted">
							No library folders configured yet. Add folders in
							<a class="link link-primary" href={withBasePath('/settings?tab=library')}>
								Settings &gt; Library
							</a>.
						</p>
					</Card>
				{:else}
					<div class="space-y-3">
						{#each roots as root (root.id)}
							{@const assignment = settings.assignmentFor(root.id)}
							{@const mode = rootAutomationMode(assignment)}
							{@const triggerCount = activeAutomaticTriggerCount(assignment)}
							{@const rootSummary = overviewQuery.data?.roots.find(
								(item) => item.root_id === root.id
							)}
							<Card as="article" variant="bordered" padding="md">
								<div
									class="flex flex-col items-stretch gap-3 sm:flex-row sm:items-center sm:justify-between"
								>
									<div class="min-w-0 flex-1">
										<div class="flex flex-wrap items-baseline gap-x-2 gap-y-0.5">
											<h3 class="font-semibold text-title">{root.label}</h3>
											<span class="min-w-0 max-w-full truncate font-mono text-xs text-muted">
												{root.path}
											</span>
										</div>
										<p class="mt-0.5 text-xs text-muted">
											{#if rootSummary}
												{rootSummary.organized_albums.toLocaleString()} up to date ·
												{rootSummary.waiting_clean_albums.toLocaleString()} to go ·
											{/if}
											<a class="link" href={withBasePath('/settings?tab=library')}>
												Folders are set in Settings
											</a>
										</p>
									</div>
									<div class="shrink-0">
										<SegmentedChoice
											label={`Automation mode for ${root.label}`}
											options={[
												{ value: 'hands_off', label: 'Hands off' },
												{ value: 'manual', label: 'When I ask' },
												{ value: 'automatic', label: 'Automatic' }
											]}
											value={mode}
											onchange={(next) => handleFolderModeChange(root.id, next)}
										/>
									</div>
								</div>

								{#if mode === 'automatic'}
									<div class="mt-4 space-y-3 border-t border-base-content/10 pt-3">
										<div class="flex flex-wrap items-center justify-between gap-2">
											<p
												class="font-mono text-[11px] font-semibold tracking-wider text-muted uppercase"
											>
												Run automatically on
											</p>
											{#if triggerCount <= 1}
												<span class="text-xs text-muted">
													Keep at least one trigger on, or switch to When I ask.
												</span>
											{/if}
										</div>
										<div class="divide-y divide-base-content/10 rounded-field border border-line">
											<div class="px-3.5 py-2.5">
												<ToggleRow
													label="New downloads"
													disabled={assignment.automatic_acquisitions && triggerCount <= 1}
													bind:checked={
														() => assignment.automatic_acquisitions,
														(on) => {
															if (!on && triggerCount <= 1) return;
															settings.updateAssignment(root.id, (value) => ({
																...value,
																automatic_acquisitions: on
															}));
														}
													}
												/>
											</div>
											<div class="px-3.5 py-2.5">
												<ToggleRow
													label="Import folder & uploads"
													disabled={assignment.automatic_drop_imports && triggerCount <= 1}
													bind:checked={
														() => assignment.automatic_drop_imports,
														(on) => {
															if (!on && triggerCount <= 1) return;
															settings.updateAssignment(root.id, (value) => ({
																...value,
																automatic_drop_imports: on
															}));
														}
													}
												/>
											</div>
											<div class="px-3.5 py-2.5">
												<ToggleRow
													label="New scanned albums"
													description="Organizes newly discovered folders automatically after each scan."
													disabled={assignment.automatic_scan_discovered && triggerCount <= 1}
													bind:checked={
														() => assignment.automatic_scan_discovered,
														(on) => {
															if (!on && triggerCount <= 1) return;
															settings.updateAssignment(root.id, (value) => ({
																...value,
																automatic_scan_discovered: on,
																automatic_custom_editions: on
																	? value.automatic_custom_editions
																	: false
															}));
														}
													}
												/>
												{#if assignment.automatic_scan_discovered}
													<div
														class="mt-3 rounded-field border border-line bg-base-200/40 px-3 py-2"
													>
														<ToggleRow
															label="Include custom editions"
															description="Also run on scanned folders with hand-edited edition overrides."
															bind:checked={
																() => assignment.automatic_custom_editions,
																(on) =>
																	settings.updateAssignment(root.id, (value) => ({
																		...value,
																		automatic_custom_editions: on
																	}))
															}
														/>
													</div>
												{/if}
											</div>
										</div>
									</div>
								{/if}

								{#if mode !== 'hands_off'}
									<div class="mt-3">
										<LibraryManagementRootPlacement rootId={root.id} rootLabel={root.label} />
									</div>
								{/if}

								<details class="group mt-3 rounded-field border border-line">
									<summary
										class="flex cursor-pointer list-none items-center justify-between px-3.5 py-2 text-xs font-medium text-muted"
									>
										<span>
											Folder overrides
											<span class="font-normal">
												- Use a different rule set or naming override for {root.label}
											</span>
										</span>
										<ChevronDown
											class="size-3.5 shrink-0 transition-transform group-open:rotate-180"
											aria-hidden="true"
										/>
									</summary>
									<div class="space-y-3 border-t border-line p-3.5">
										<SelectField
											label={`Rule set for ${root.label}`}
											options={[
												{
													value: '',
													label: `Use default (${settings.defaultProfile?.name ?? 'Default'})`
												},
												...draft.profiles.map((profile) => ({
													value: profile.id,
													label: profile.name
												}))
											]}
											bind:value={
												() => assignment.profile_id ?? '',
												(id) =>
													settings.updateAssignment(root.id, (value) => ({
														...value,
														profile_id: id || null
													}))
											}
										/>

										<ToggleRow
											label="Override rule set options for this folder"
											description="Untouched controls continue inheriting the folder's rule set."
											bind:checked={
												() => assignment.overrides !== null,
												(on) =>
													settings.updateAssignment(root.id, (value) => ({
														...value,
														overrides: on ? emptyOverrides() : null
													}))
											}
										/>

										{#if assignment.overrides}
											{@const overrides = assignment.overrides}
											<div class="grid gap-3 pt-1 sm:grid-cols-2 lg:grid-cols-3">
												{#each booleanOverrides as control (control.key)}
													<SelectField
														label={control.label}
														options={overrideChoices}
														bind:value={
															() =>
																overrides[control.key] === null
																	? ''
																	: (String(overrides[control.key]) as 'true' | 'false'),
															(choice) =>
																settings.updateOverrides(root.id, {
																	[control.key]: nullableBoolean(choice)
																})
														}
													/>
												{/each}
												<SelectField
													label="Naming script override"
													options={[
														{ value: '', label: 'Inherit rule set' },
														...draft.naming_scripts.map((script) => ({
															value: script.id,
															label: script.name
														}))
													]}
													bind:value={
														() => overrides.naming_script_id ?? '',
														(id) =>
															settings.updateOverrides(root.id, {
																naming_script_id: id || null
															})
													}
												/>
												<SelectField
													label="Multi-disc naming"
													options={[
														{ value: 'inherit', label: 'Inherit rule set' },
														{ value: 'standard', label: 'Use single-disc script' },
														{ value: 'script', label: 'Use selected script' }
													]}
													bind:value={
														() => overrides.multi_disc_naming_mode,
														(next) => setRootMultiDiscMode(root.id, next)
													}
												/>
												{#if overrides.multi_disc_naming_mode === 'script'}
													<SelectField
														label="Multi-disc script override"
														options={draft.naming_scripts.map((script) => ({
															value: script.id,
															label: script.name
														}))}
														bind:value={
															() => overrides.multi_disc_naming_script_id ?? '',
															(id) =>
																settings.updateOverrides(root.id, {
																	multi_disc_naming_script_id: id || null
																})
														}
													/>
												{/if}
											</div>
										{/if}
									</div>
								</details>
							</Card>
						{/each}
					</div>
				{/if}

				<!-- Media server refresh after organizing -->
				<Card as="section" variant="bordered" padding="md">
					<ToggleRow
						label="Refresh media servers after organizing"
						description="Ask connected media servers to rescan once organizing finishes."
						bind:checked={draft.external_refresh.enabled}
					/>
					{#if draft.external_refresh.enabled}
						<div class="mt-3 space-y-3 border-t border-base-content/10 pt-3">
							<div class="grid gap-2 sm:grid-cols-3">
								<div class="rounded-field border border-line px-3 py-2">
									<ToggleRow label="Plex" bind:checked={draft.external_refresh.plex_enabled} />
								</div>
								<div class="rounded-field border border-line px-3 py-2">
									<ToggleRow
										label="Jellyfin"
										bind:checked={draft.external_refresh.jellyfin_enabled}
									/>
								</div>
								<div class="rounded-field border border-line px-3 py-2">
									<ToggleRow
										label="Navidrome"
										bind:checked={draft.external_refresh.navidrome_enabled}
									/>
								</div>
							</div>
							{#if activeProfile}
								<div class="rounded-field border border-line bg-base-200/40 px-3 py-2">
									<ToggleRow
										label={`Refresh when using ${activeProfile.name}`}
										description="Each rule set opts in or out of sending refresh signals to the servers above."
										bind:checked={activeProfile.notification.refresh_external_servers}
									/>
								</div>
							{/if}
						</div>
					{/if}
				</Card>

				<!-- Undo, Preview & Recycle retention footer card -->
				<Card as="section" variant="bordered" padding="md">
					<div class="flex flex-wrap items-center justify-between gap-2">
						<h3 class="text-sm font-semibold text-title">History and recycle bin</h3>
						<a class="link link-primary text-xs" href={withBasePath('/library/recycle-bin')}>
							Manage in Recycle Bin
						</a>
					</div>
					<div class="mt-3 grid gap-4 sm:grid-cols-2 lg:grid-cols-4">
						<NumberField
							label="Keep undo history (days)"
							min={1}
							max={3650}
							bind:value={draft.undo_retention_days}
						/>
						<NumberField
							label="Keep previews (hours)"
							min={1}
							max={168}
							bind:value={draft.preview_retention_hours}
						/>
						<NumberField
							label="Keep recycle bin files (days)"
							min={1}
							max={3650}
							bind:value={draft.recycle_retention_days}
						/>
						<TextField
							label="Recycle bin folder (optional)"
							help="Leave empty to use .recycle inside each library folder."
							placeholder="/recycle"
							bind:value={
								() => draft.recycle_bin_path ?? '',
								(value) => (draft.recycle_bin_path = value.trim())
							}
						/>
					</div>

					{#if recycleBinWarning}
						<div
							class="mt-3 flex flex-wrap items-center justify-between gap-3 rounded-box border border-warning/45 bg-warning/10 p-3 text-xs"
							role="status"
						>
							<div class="min-w-0 flex-1 space-y-1">
								<strong class="text-title">Recycle bin folder needs confirmation</strong>
								<p class="text-muted">{recycleBinWarning.message}</p>
							</div>
							{#if recycleBinWarning.accept_folder}
								<RecycleBinFolderAccept
									path={settings.persisted?.recycle_bin_path || draft.recycle_bin_path}
								/>
							{/if}
						</div>
					{/if}
				</Card>
			</section>

			<!-- Single sticky SaveBar -->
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

			<!-- Mobile Receipt Modal Sheet (< 1280px) -->
			{#if activeProfile}
				<Modal
					bind:open={mobileReceiptOpen}
					size="sheet"
					title="Live receipt"
					description="Preview what your current rules change on a real album. Nothing is written."
					icon={ReceiptText}
					focusTitle
				>
					<div class="h-full overflow-y-auto p-4">
						{#if mobileReceiptOpen}
							<RulesReceiptPanel
								profile={activeProfile}
								namingScripts={draft.naming_scripts}
								taggingScripts={draft.tagging_scripts}
								bind:selectedAlbumId={selectedSampleAlbumId}
								bind:receipt={liveReceipt}
								hideEyebrow
							/>
						{/if}
					</div>
					{#snippet actions()}
						<Button variant="ghost" size="sm" onclick={() => (mobileReceiptOpen = false)}>
							Close
						</Button>
					{/snippet}
				</Modal>

				<RulesCustomizeSheet
					bind:open={customizeOpen}
					initialTab={customizeTab}
					profile={activeProfile}
					namingScripts={draft.naming_scripts}
					taggingScripts={draft.tagging_scripts}
					{managedFields}
					onapply={applyCustomizedProfile}
				/>

				{#if serverPresetProfile}
					<Modal
						bind:open={presetUpdateModalOpen}
						size="sheet"
						title="Updated preset available"
						description={`Review sections that changed in the built-in ${activeProfile.name} preset. Reset individual sections or update the rule set, then save rules.`}
						icon={RotateCcw}
						focusTitle
					>
						<div class="h-full space-y-3 overflow-y-auto p-4 sm:p-6">
							{#each PRESET_GROUPS.filter((group) => presetUpgradeGroups.includes(group) || presetDiffGroups.includes(group)) as group (group)}
								{@const info = PRESET_GROUP_COPY[group]}
								{@const isUpgrade = presetUpgradeGroups.includes(group)}
								{@const stillDiffers = presetDiffGroups.includes(group)}
								<Card variant="bordered" padding="sm">
									<div class="flex flex-wrap items-center justify-between gap-3">
										<div class="min-w-0 flex-1">
											<div class="flex flex-wrap items-center gap-2">
												<strong class="text-sm text-title">{info.label}</strong>
												{#if !stillDiffers}
													<StatusChip size="xs" tone="success">Up to date</StatusChip>
												{:else if isUpgrade}
													<StatusChip size="xs" tone="info">Preset update</StatusChip>
												{:else}
													<StatusChip size="xs">Custom</StatusChip>
												{/if}
											</div>
											<p class="mt-0.5 text-xs text-muted">{info.description}</p>
										</div>
										<Button
											variant="outline"
											size="xs"
											disabled={!stillDiffers}
											onclick={() => resetPresetSection(group)}
										>
											Reset section
										</Button>
									</div>
								</Card>
							{:else}
								<p class="text-sm text-muted">
									All sections already match the latest built-in preset. Update the rule set to mark
									it current.
								</p>
							{/each}
						</div>
						{#snippet actions()}
							<Button variant="ghost" size="sm" onclick={() => (presetUpdateModalOpen = false)}>
								Close
							</Button>
							<Button variant="primary" size="sm" onclick={applyAllPresetUpdates}>
								Update rule set
							</Button>
						{/snippet}
					</Modal>
				{/if}
			{/if}
		{/snippet}
	</QueryBoundary>
</div>

<ActivationSampleSheet
	bind:open={sampleSheetOpen}
	proposedSettings={sampleSheetSettings}
	widenedRootIds={sampleSheetRootIds}
	{roots}
	expectedSettingsRevision={settings.revision}
	expectedPolicyRevision={policyRevision}
	onconfirmed={handleActivationConfirmed}
/>

<RulesProfileSharingModal
	shareProfile={shareTarget}
	{importOpen}
	settingsRevision={settings.revision}
	onshareclose={() => (shareTarget = null)}
	onimportclose={() => (importOpen = false)}
	onimported={handleImportedProfile}
/>

<Modal
	bind:open={createModalOpen}
	title={createModalMode === 'duplicate' ? 'Duplicate rule set' : 'New rule set'}
	description={createModalMode === 'duplicate'
		? 'Starts with a copy of your current rule set. Save rules when ready.'
		: 'Starts from the recommended preset (Names, folders and missing tags). Save rules when ready.'}
	icon={SlidersHorizontal}
	size="sm"
	focusTitle
>
	<TextField
		label="Rule set name"
		placeholder="e.g. Lossless Archive"
		bind:value={newProfileName}
	/>
	{#snippet actions()}
		<Button variant="ghost" size="sm" onclick={() => (createModalOpen = false)}>Cancel</Button>
		<Button
			variant="primary"
			size="sm"
			disabled={!newProfileName.trim()}
			onclick={submitCreateProfile}
		>
			Create rule set
		</Button>
	{/snippet}
</Modal>

<Modal bind:open={renameModalOpen} title="Rename rule set" icon={Pencil} size="sm" focusTitle>
	<div class="space-y-3">
		<TextField label="Name" bind:value={renameProfileName} />
		<TextField label="Description" bind:value={renameProfileDesc} />
	</div>
	{#snippet actions()}
		<Button variant="ghost" size="sm" onclick={() => (renameModalOpen = false)}>Cancel</Button>
		<Button
			variant="primary"
			size="sm"
			disabled={!renameProfileName.trim()}
			onclick={submitRenameProfile}
		>
			Save name
		</Button>
	{/snippet}
</Modal>

<ConfirmDialog
	bind:open={deleteConfirmOpen}
	title="Delete rule set?"
	message={activeProfile
		? `Remove "${activeProfile.name}"? Folders using it must be unassigned first.`
		: 'Remove this custom rule set?'}
	confirmLabel="Delete rule set"
	tone="danger"
	pending={deleteProfileMutation.isPending}
	onconfirm={confirmDeleteProfile}
/>
