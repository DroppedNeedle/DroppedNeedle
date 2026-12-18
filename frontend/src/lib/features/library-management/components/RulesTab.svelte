<!--
	Library Management > Rules tab. Folders first: whether DroppedNeedle may
	organize each one, and automatic organizing with its triggers. Then what
	gets changed: presets over the per-aspect switches beside a live receipt
	of a real album, and the best-guess switch kept in Edition preferences.
	Then upkeep: media server refresh and history retention. A save that
	widens automatic writes goes through the 5-album Sample Check.
-->
<script lang="ts">
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import { decideImport, importRulesLine } from './importDecider';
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

	import { tick } from 'svelte';

	import { ApiError } from '$lib/api/errors';
	import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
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
	import SelectField from '$lib/ui/SelectField.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import ToggleSection from '$lib/ui/ToggleSection.svelte';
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
		createManagementSettings,
		describePresetMatch,
		emptyOverrides,
		hydrateProfile,
		profileAcoustIdEnabled,
		profileTagWriteMode,
		setProfileAcoustIdEnabled,
		setProfileMetadataEnabled,
		setProfileTagWriteMode,
		writesAutomatically,
		type AutomaticTriggers,
		type RulePresetId
	} from './managementSettingsDraft.svelte';

	interface Props {
		roots: LibraryRootSettings[];
		policyRevision: string;
	}

	let { roots, policyRevision }: Props = $props();

	const settings = createManagementSettings(() => roots.map((root) => root.id));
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

	function clearMessages(): void {
		settings.error = '';
		settings.saveMessage = '';
	}

	function listNames(names: string[]): string {
		if (names.length <= 1) return names[0] ?? '';
		return `${names.slice(0, -1).join(', ')} and ${names[names.length - 1]}`;
	}

	// Who decides how albums land, from what is saved: one line when every
	// folder has the same answer. Shown while automatic organizing is off too,
	// since that is when the import switches in Settings decide.
	const importLines = $derived.by(() => {
		const saved = section.saved;
		if (!saved || activationHealthQuery.isLoading || roots.length === 0) return [];
		const stale = activationHealthQuery.data?.stale_root_ids ?? [];
		const lines = roots.map((root) => ({
			id: root.id,
			who: root.label,
			text: importRulesLine(decideImport(root, saved, stale))
		}));
		return lines.every((line) => line.text === lines[0].text)
			? [{ ...lines[0], id: 'every', who: lines.length === 1 ? lines[0].who : 'Every folder' }]
			: lines;
	});

	const managedRoots = $derived(roots.filter((root) => settings.assignmentFor(root.id).enabled));
	const handsOffRoots = $derived(roots.filter((root) => !settings.assignmentFor(root.id).enabled));
	const automaticRoots = $derived(
		managedRoots.filter((root) => writesAutomatically(settings.assignmentFor(root.id)))
	);
	const automaticOn = $derived(automaticRoots.length > 0);

	const automaticSummary = $derived(
		managedRoots.length === 0 ? 'Off.' : 'Off - organized only when you ask.'
	);

	function triggerPhrase(rootId: string): string {
		const assignment = settings.assignmentFor(rootId);
		const parts: string[] = [];
		if (assignment.automatic_acquisitions) parts.push('new downloads');
		if (assignment.automatic_drop_imports) parts.push('imports');
		if (assignment.automatic_scan_discovered) parts.push('scans');
		return listNames(parts);
	}

	const automaticDescription = $derived.by(() => {
		if (managedRoots.length === 1 && automaticRoots.length === 1) {
			return `On - after ${triggerPhrase(managedRoots[0].id)}.`;
		}
		if (automaticRoots.length === managedRoots.length) {
			return `On for all ${managedRoots.length} folders.`;
		}
		return `On for ${listNames(automaticRoots.map((root) => root.label))}.`;
	});

	function setAutomaticEverywhere(on: boolean): void {
		clearMessages();
		settings.setAutomaticForRoots(
			managedRoots.map((root) => root.id),
			on
		);
	}

	/** One row per rule set the automatic folders use, so a shared one shows once. */
	const unmatchedProfiles = $derived.by(() => {
		const seen: LibraryManagementProfile[] = [];
		for (const root of automaticRoots) {
			const profile = profileForRoot(root.id);
			if (profile && !seen.some((item) => item.id === profile.id)) seen.push(profile);
		}
		return seen;
	});

	function setRootAutomatic(rootId: string, on: boolean): void {
		clearMessages();
		settings.setRootAutomatic(rootId, on);
	}

	function setRootManaged(rootId: string, on: boolean): void {
		clearMessages();
		settings.setRootManaged(rootId, on);
	}

	function setTrigger(rootId: string, key: keyof AutomaticTriggers, on: boolean): void {
		const assignment = settings.assignmentFor(rootId);
		if (
			!on &&
			key !== 'automatic_custom_editions' &&
			activeAutomaticTriggerCount(assignment) <= 1
		) {
			return;
		}
		clearMessages();
		settings.updateAssignment(rootId, (value) => ({
			...value,
			[key]: on,
			...(key === 'automatic_scan_discovered' && !on ? { automatic_custom_editions: false } : {})
		}));
	}

	function profileForRoot(rootId: string): LibraryManagementProfile | null {
		const draft = settings.draft;
		if (!draft) return null;
		const profileId = settings.assignmentFor(rootId).profile_id ?? draft.default_profile_id;
		return draft.profiles.find((profile) => profile.id === profileId) ?? null;
	}

	const integrations = useIntegrationStatus();
	const refreshServers = $derived.by(() => {
		const status = integrations.current;
		const refresh = settings.draft?.external_refresh;
		return (
			[
				{ key: 'plex_enabled', label: 'Plex', connected: status.plex },
				{ key: 'jellyfin_enabled', label: 'Jellyfin', connected: status.jellyfin },
				{ key: 'navidrome_enabled', label: 'Navidrome', connected: status.navidrome }
			] as const
		).filter((server) => !status.loaded || server.connected || Boolean(refresh?.[server.key]));
	});
	const noMediaServer = $derived(
		integrations.current.loaded &&
			!integrations.current.plex &&
			!integrations.current.jellyfin &&
			!integrations.current.navidrome &&
			!settings.draft?.external_refresh.enabled
	);
	const refreshDescription = $derived.by(() => {
		const refresh = settings.draft?.external_refresh;
		if (!refresh) return '';
		const on = refreshServers.filter((server) => refresh[server.key]).map((server) => server.label);
		return on.length > 0 ? `On - refreshes ${listNames(on)}.` : 'On - pick a server below.';
	});

	let historyOpen = $state(false);
	const historyDirty = $derived.by(() => {
		const draft = settings.draft;
		const saved = settings.persisted;
		if (!draft || !saved) return false;
		return (
			draft.undo_retention_days !== saved.undo_retention_days ||
			draft.preview_retention_hours !== saved.preview_retention_hours ||
			draft.recycle_retention_days !== saved.recycle_retention_days ||
			(draft.recycle_bin_path ?? '') !== (saved.recycle_bin_path ?? '')
		);
	});
	const hasBinWarning = $derived(Boolean(recycleBinWarning));
	$effect(() => {
		if (hasBinWarning || historyDirty) historyOpen = true;
	});
	const historySummary = $derived.by(() => {
		const draft = settings.draft;
		if (!draft) return '';
		const bin = draft.recycle_bin_path ? `, ${draft.recycle_bin_path}` : '';
		return `Undo ${draft.undo_retention_days} days · Previews ${draft.preview_retention_hours}h · Bin ${draft.recycle_retention_days} days${bin}`;
	});

	type RuleGroup = 'paths' | 'inside' | 'artwork';
	let hoverGroup = $state<RuleGroup | null>(null);

	function leaveGroup(group: RuleGroup, event: FocusEvent | PointerEvent): void {
		const next = 'relatedTarget' in event ? event.relatedTarget : null;
		if (next instanceof Node && (event.currentTarget as HTMLElement).contains(next)) return;
		if (hoverGroup === group) hoverGroup = null;
	}

	// The Organize tab links straight to the folders or to automatic organizing.
	const JUMP_TARGETS = ['rules-folders', 'rules-automatic'];
	let scrolledToHash = false;
	$effect(() => {
		if (scrolledToHash || !settings.draft) return;
		const target = window.location.hash.slice(1);
		if (!JUMP_TARGETS.includes(target)) return;
		scrolledToHash = true;
		void tick().then(() => document.getElementById(target)?.scrollIntoView({ block: 'start' }));
	});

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
				return Boolean(
					assignment && writesAutomatically(assignment) && roots.some((root) => root.id === rootId)
				);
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
					.map((item) => item.root_id)
					.filter((rootId) => roots.some((root) => root.id === rootId));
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

{#snippet triggerRows(root: LibraryRootSettings)}
	{@const assignment = settings.assignmentFor(root.id)}
	{@const triggerCount = activeAutomaticTriggerCount(assignment)}
	<div class="flex flex-col items-start gap-2">
		<ToggleRow
			leading
			label="New downloads"
			disabled={assignment.automatic_acquisitions && triggerCount <= 1}
			bind:checked={
				() => assignment.automatic_acquisitions,
				(on) => setTrigger(root.id, 'automatic_acquisitions', on)
			}
		/>
		<ToggleRow
			leading
			label="Import folder and uploads"
			disabled={assignment.automatic_drop_imports && triggerCount <= 1}
			bind:checked={
				() => assignment.automatic_drop_imports,
				(on) => setTrigger(root.id, 'automatic_drop_imports', on)
			}
		/>
		<ToggleRow
			leading
			label="New scanned albums"
			disabled={assignment.automatic_scan_discovered && triggerCount <= 1}
			bind:checked={
				() => assignment.automatic_scan_discovered,
				(on) => setTrigger(root.id, 'automatic_scan_discovered', on)
			}
		/>
		{#if assignment.automatic_scan_discovered}
			<div class="pl-6">
				<ToggleRow
					leading
					label="Include custom editions"
					bind:checked={
						() => assignment.automatic_custom_editions,
						(on) => setTrigger(root.id, 'automatic_custom_editions', on)
					}
				/>
			</div>
		{/if}
		<p class="-mt-1 h-4 text-xs leading-4 text-muted">
			{triggerCount <= 1 ? 'Keep one trigger on.' : ''}
		</p>
	</div>
{/snippet}

{#snippet unmatchedRows()}
	{#each unmatchedProfiles as profile (profile.id)}
		<ToggleRow
			label="Also organize unmatched albums from local tags"
			description={unmatchedProfiles.length > 1 || profile.id !== activeProfile?.id
				? `Rule set: ${profile.name}`
				: undefined}
			bind:checked={
				() => profile.identity.unmatched_albums === 'local_tags',
				(on) => {
					clearMessages();
					profile.identity.unmatched_albums = on ? 'local_tags' : 'skip';
				}
			}
		/>
	{/each}
{/snippet}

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

			<!-- SECTION 1: FOLDERS AND AUTOMATIC ORGANIZING -->
			<section
				id="rules-folders"
				class="scroll-mt-20 space-y-3"
				aria-labelledby="rules-folders-heading"
			>
				<h2
					id="rules-folders-heading"
					class="font-mono text-xs font-semibold tracking-wider text-muted uppercase"
				>
					Folders and automatic organizing
				</h2>

				{#if roots.length === 0}
					<p class="text-sm text-muted">
						No library folders yet. Add one in
						<a class="link link-primary" href={settingsHref('library-folders')}>
							Settings &gt; Library
						</a>.
					</p>
				{:else}
					{#each roots as root (root.id)}
						{@const assignment = settings.assignmentFor(root.id)}
						{@const rootSummary = overviewQuery.data?.roots.find(
							(item) => item.root_id === root.id
						)}
						<Card
							as="article"
							variant="bordered"
							padding="md"
							aria-labelledby={`rules-root-${root.id}`}
						>
							<div class="min-w-0">
								<div class="flex flex-wrap items-baseline gap-x-2 gap-y-0.5">
									<h3 id={`rules-root-${root.id}`} class="font-semibold text-title">
										{root.label}
									</h3>
									<span class="min-w-0 max-w-full truncate font-mono text-xs text-muted">
										{root.path}
									</span>
								</div>
								<p class="mt-0.5 text-xs text-muted">
									{#if rootSummary}
										{rootSummary.organized_albums.toLocaleString()} organized ·
										{rootSummary.waiting_clean_albums.toLocaleString()} to go ·
									{/if}
									<a class="link" href={settingsHref('library-folders')}>
										Folders are set in Settings
									</a>
								</p>
							</div>

							<div class="mt-3 border-t border-line pt-3">
								<ToggleRow
									label="Let DroppedNeedle organize this folder"
									bind:checked={() => assignment.enabled, (on) => setRootManaged(root.id, on)}
								/>
							</div>

							{#if assignment.enabled}
								<LibraryManagementRootPlacement rootId={root.id} rootLabel={root.label} />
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
				{/if}

				<div id="rules-automatic" class="scroll-mt-20">
					<ToggleSection
						title="Automatic organizing"
						summary={automaticSummary}
						description={automaticDescription}
						disabled={managedRoots.length === 0}
						disabledReason={roots.length > 0
							? 'Turn on a folder above first.'
							: 'Add a library folder in Settings first.'}
						bind:checked={() => automaticOn, (on) => setAutomaticEverywhere(on)}
					>
						{#snippet status()}
							{#if managedRoots.length > 1 && automaticRoots.length > 0 && automaticRoots.length < managedRoots.length}
								<StatusChip size="xs">
									{automaticRoots.length} of {managedRoots.length} folders
								</StatusChip>
							{/if}
						{/snippet}

						{#if managedRoots.length === 1}
							{@render triggerRows(managedRoots[0])}
						{:else}
							{#each managedRoots as root (root.id)}
								{@const folderAutomatic = writesAutomatically(settings.assignmentFor(root.id))}
								<div class="rounded-field border border-line">
									<div class="px-3.5 py-2.5">
										<ToggleRow
											label={root.label}
											description={root.path}
											disabled={folderAutomatic && automaticRoots.length === 1}
											bind:checked={() => folderAutomatic, (on) => setRootAutomatic(root.id, on)}
										/>
									</div>
									{#if folderAutomatic}
										<div class="border-t border-line px-3.5 py-3">
											{@render triggerRows(root)}
										</div>
									{/if}
								</div>
							{/each}
							<p class="-mt-2 h-4 text-xs leading-4 text-muted">
								{automaticRoots.length === 1
									? 'Keep one on, or turn automatic organizing off.'
									: ''}
							</p>
						{/if}
						{#if unmatchedProfiles.length > 0}
							<div class="space-y-2.5 border-t border-line pt-3">
								{@render unmatchedRows()}
							</div>
						{/if}

						{#if handsOffRoots.length > 0}
							<p class="text-xs text-muted">
								Left alone: {listNames(handsOffRoots.map((root) => root.label))}
							</p>
						{/if}
					</ToggleSection>
					{#if importLines.length > 0}
						<div class="mt-2 space-y-0.5 text-xs text-muted">
							{#each importLines as line (line.id)}
								<p>{line.who}: {line.text}</p>
							{/each}
							<a class="link link-primary" href={settingsHref('on-import')}>Import switches</a>
						</div>
					{/if}
				</div>
			</section>

			<!-- SECTION 2: WHAT GETS CHANGED -->
			{#if activeProfile}
				{@const creditsEnabled =
					activeProfile.metadata.relationships.enabled || profileAcoustIdEnabled(activeProfile)}
				{@const enrichmentEnabled =
					activeProfile.enrichment.lyrics.enabled || activeProfile.enrichment.replaygain.enabled}
				<section class="space-y-3" aria-labelledby="rules-what-changes-heading">
					<h2
						id="rules-what-changes-heading"
						class="font-mono text-xs font-semibold tracking-wider text-muted uppercase"
					>
						What gets changed
					</h2>

					<div class="grid gap-6 xl:grid-cols-[minmax(0,1fr)_23rem] xl:items-start">
						<div class="min-w-0 space-y-4">
							<!-- Compact Live Receipt bar below 1280px -->
							<div
								class="flex items-center justify-between gap-3 rounded-box border border-line bg-base-200 px-3.5 py-2.5 xl:hidden"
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

							<div class="flex flex-wrap items-center gap-2">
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
								<ContextMenu
									trigger="button"
									size="sm"
									label="Rule set actions"
									items={profileMenuItems}
									position="end"
								/>
							</div>

							<RadioCards
								label="Rule presets"
								class="sm:grid-cols-2"
								options={presetRadioOptions}
								value={presetMatch?.selectedPreset ?? ('' as RulePresetId)}
								onchange={selectPreset}
							/>

							<!-- Always-reserved preset status line (fixed height, zero layout shift) -->
							<div
								class="flex min-h-9 flex-wrap items-center justify-between gap-x-2 gap-y-1 rounded-field border border-line bg-base-200 px-3 py-1.5 text-xs sm:h-9 sm:flex-nowrap sm:py-0"
								role="status"
								aria-live="polite"
							>
								<div class="flex min-w-0 basis-full items-center gap-2 sm:flex-1 sm:basis-auto">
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

							<Card as="section" variant="bordered" padding="none" aria-label="Rules">
								<!-- Where files live -->
								<div
									role="group"
									aria-labelledby="rules-group-paths"
									data-group="paths"
									onpointerenter={() => (hoverGroup = 'paths')}
									onpointerleave={(event) => leaveGroup('paths', event)}
									onfocusin={() => (hoverGroup = 'paths')}
									onfocusout={(event) => leaveGroup('paths', event)}
								>
									<div
										class="flex items-center justify-between gap-2 border-b border-line px-4 py-2.5"
									>
										<h3
											id="rules-group-paths"
											class="min-w-0 font-mono text-xs font-semibold tracking-wider text-muted uppercase"
										>
											Where files live
										</h3>
										<Button
											variant="primary"
											size="xs"
											icon={SlidersHorizontal}
											class="shrink-0 max-sm:min-h-11"
											onclick={() => openCustomize('naming')}
										>
											Customize naming
										</Button>
									</div>
									<div class="divide-y divide-line">
										<div class="px-4 py-3">
											<ToggleRow
												label="Rename files"
												bind:checked={activeProfile.organization.rename_enabled}
											/>
										</div>
										<div class="px-4 py-3">
											<ToggleRow
												label="Move into folders"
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
								</div>

								<!-- What is inside files -->
								<div
									class="border-t border-line"
									role="group"
									aria-labelledby="rules-group-inside"
									data-group="inside"
									onpointerenter={() => (hoverGroup = 'inside')}
									onpointerleave={(event) => leaveGroup('inside', event)}
									onfocusin={() => (hoverGroup = 'inside')}
									onfocusout={(event) => leaveGroup('inside', event)}
								>
									<div
										class="flex items-center justify-between gap-2 border-b border-line px-4 py-2.5"
									>
										<h3
											id="rules-group-inside"
											class="min-w-0 font-mono text-xs font-semibold tracking-wider text-muted uppercase"
										>
											What is inside files
										</h3>
										<Button
											variant="primary"
											size="xs"
											icon={SlidersHorizontal}
											class="shrink-0 max-sm:min-h-11"
											onclick={() => openCustomize('tags')}
										>
											Customize tags
										</Button>
									</div>
									<div class="divide-y divide-line">
										<div class="px-4 py-3">
											<ToggleRow
												label="Write tags"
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
																label="Repair tags"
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
												description="Composer, performer and producer credits, and audio fingerprints."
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
								</div>

								<!-- Artwork -->
								<div
									class="border-t border-line"
									role="group"
									aria-labelledby="rules-group-artwork"
									data-group="artwork"
									onpointerenter={() => (hoverGroup = 'artwork')}
									onpointerleave={(event) => leaveGroup('artwork', event)}
									onfocusin={() => (hoverGroup = 'artwork')}
									onfocusout={(event) => leaveGroup('artwork', event)}
								>
									<div
										class="flex items-center justify-between gap-2 border-b border-line px-4 py-2.5"
									>
										<h3
											id="rules-group-artwork"
											class="min-w-0 font-mono text-xs font-semibold tracking-wider text-muted uppercase"
										>
											Artwork
										</h3>
										<Button
											variant="primary"
											size="xs"
											icon={SlidersHorizontal}
											class="shrink-0 max-sm:min-h-11"
											onclick={() => openCustomize('artwork')}
										>
											Customize artwork
										</Button>
									</div>
									<div class="divide-y divide-line">
										<div class="px-4 py-3">
											<ToggleRow
												label="Embed cover art"
												bind:checked={activeProfile.artwork.embedded_enabled}
											/>
										</div>
										<div class="px-4 py-3">
											<ToggleRow
												label="Save cover image beside tracks"
												description="Writes cover.jpg in the album folder when missing."
												bind:checked={activeProfile.artwork.external_enabled}
											/>
										</div>
										<div class="px-4 py-3">
											<ToggleRow
												label="Use edition's archive cover"
												description="Replaced covers go to the recycle bin."
												disabled={!activeProfile.artwork.embedded_enabled &&
													!activeProfile.artwork.external_enabled}
												bind:checked={
													() => activeProfile.artwork.use_edition_cover ?? false,
													(on) => (activeProfile.artwork.use_edition_cover = on)
												}
											/>
										</div>
									</div>
								</div>
							</Card>

							<Card
								as="section"
								variant="bordered"
								padding="none"
								aria-labelledby="rules-which-albums"
							>
								<div class="border-b border-line px-4 py-2.5">
									<h3
										id="rules-which-albums"
										class="font-mono text-xs font-semibold tracking-wider text-muted uppercase"
									>
										Which albums
									</h3>
								</div>
								<div class="px-4 py-3">
									<ToggleRow
										label="Also organize best-guess matches"
										description="Every rule set, when you ask and automatically. Off holds them in Organize for your call."
										disabled={settings.editionPrefsQuery.isPending}
										bind:checked={settings.manageUnconfirmed}
									/>
								</div>
							</Card>
						</div>

						<!-- Desktop sticky right column: the live receipt, pinned 5rem down and
							capped at the viewport less 6rem, so its foot stays in view -->
						<aside
							class="hidden xl:sticky xl:top-20 xl:block xl:self-start"
							aria-label="Live album preview receipt"
						>
							<RulesReceiptPanel
								profile={activeProfile}
								namingScripts={draft.naming_scripts}
								taggingScripts={draft.tagging_scripts}
								bind:selectedAlbumId={selectedSampleAlbumId}
								bind:receipt={liveReceipt}
								highlightGroup={hoverGroup}
								sticky
								pinnedMaxHeight="max-h-[calc(100dvh-6rem)]"
							/>
						</aside>
					</div>
				</section>
			{/if}

			<!-- SECTION 3: UPKEEP -->
			<section class="space-y-3" aria-labelledby="rules-upkeep-heading">
				<h2
					id="rules-upkeep-heading"
					class="font-mono text-xs font-semibold tracking-wider text-muted uppercase"
				>
					Upkeep
				</h2>

				<ToggleSection
					title="Media server refresh"
					summary="Off - media servers stay quiet."
					description={refreshDescription}
					disabled={noMediaServer}
					disabledReason="Connect a media server first"
					fix={{ label: 'Settings', href: settingsHref('jellyfin') }}
					bind:checked={draft.external_refresh.enabled}
				>
					<div class="grid gap-2 sm:grid-cols-3">
						{#each refreshServers as server (server.key)}
							<div class="rounded-field border border-line px-3 py-2">
								<ToggleRow label={server.label} bind:checked={draft.external_refresh[server.key]} />
							</div>
						{/each}
					</div>
					{#if activeProfile}
						<div class="rounded-field border border-line px-3 py-2">
							<ToggleRow
								label={`Refresh for rule set "${activeProfile.name}"`}
								bind:checked={activeProfile.notification.refresh_external_servers}
							/>
						</div>
					{/if}
				</ToggleSection>

				<Card as="section" variant="bordered" padding="none" aria-label="History and recycle bin">
					<details class="group" bind:open={historyOpen}>
						<summary
							class="flex cursor-pointer list-none items-center justify-between gap-3 px-4 py-3"
						>
							<span class="min-w-0">
								<span class="flex flex-wrap items-center gap-2">
									<span class="text-sm font-semibold text-title">History and recycle bin</span>
									{#if recycleBinWarning}
										<StatusChip size="xs" tone="warning">Needs you</StatusChip>
									{/if}
								</span>
								<span class="mt-0.5 block truncate text-sm text-muted">{historySummary}</span>
							</span>
							<ChevronDown
								class="size-4 shrink-0 text-muted transition-transform group-open:rotate-180"
								aria-hidden="true"
							/>
						</summary>
						<div class="space-y-3 border-t border-line px-4 py-3">
							<div class="grid gap-4 sm:grid-cols-2 lg:grid-cols-4">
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
									class="flex flex-wrap items-center justify-between gap-3 rounded-box border border-warning/45 bg-warning/10 p-3 text-xs"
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

							<a class="link link-primary text-xs" href={withBasePath('/library/recycle-bin')}>
								Manage in Recycle Bin
							</a>
						</div>
					</details>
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
