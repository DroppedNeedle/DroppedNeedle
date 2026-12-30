/**
 * The Rules tab's settings state: one shared draft for Library Management
 * profiles, scripts, root assignments, retention, and EditionPreferences'
 * `manage_unconfirmed` toggle, backed by server-authoritative presets and
 * debounced drift classification.
 *
 * The settings revision is the one the draft was loaded from. A refetch that
 * brings a newer revision while the draft has unsaved edits keeps the edits
 * and the old revision, so saving is refused as stale instead of silently
 * overwriting newer settings. Discard loads the latest server state.
 *
 * Call while a component initialises: it creates the queries, mutations, and
 * settings-section effects.
 */
import { useQueryClient } from '@tanstack/svelte-query';
import { untrack } from 'svelte';

import type { LibraryRootSettings } from '$lib/features/library-management/queries/LibraryOperationsTypes';
import {
	getLibraryManagementDriftQuery,
	getLibraryManagementSettingsQuery
} from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
import { LibraryManagementQueryKeyFactory } from '$lib/features/library-management/queries/LibraryManagementQueryKeyFactory';
import { createUpdateLibraryManagementSettingsMutation } from '$lib/features/library-management/queries/LibraryManagementMutations.svelte';
import type {
	BuiltinPresetView,
	LibraryManagementProfile,
	LibraryManagementProfileImportResponse,
	LibraryManagementRootAssignment,
	LibraryManagementRootOverrides,
	LibraryManagementSettings,
	LibraryManagementSettingsResponse
} from '$lib/features/library-management/queries/types';
import {
	createSaveEditionPreferencesMutation,
	getEditionPreferencesQuery,
	type EditionPreferences
} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
import { setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
import { createUuid } from '$lib/utils/uuid';
import {
	applyRootAutomationMode,
	emptyOverrides,
	findAssignment,
	settingsPayload,
	triggersOf,
	upsertProfile,
	upsertScripts,
	writesAutomatically,
	type AutomaticTriggers
} from './managementProfileLists';
import { hydrateProfile } from './rulesPresetHelpers';

export {
	profileAcoustIdEnabled,
	profileTagWriteMode,
	writesAutomatically
} from './managementProfileLists';

export function createManagementSettings(knownRootIds?: () => readonly string[]) {
	const queryClient = useQueryClient();
	const query = getLibraryManagementSettingsQuery(
		() => authStore.user?.id,
		() => authStore.isAdmin
	);
	const update = createUpdateLibraryManagementSettingsMutation();
	const editionPrefsQuery = getEditionPreferencesQuery(() => authStore.isAdmin);
	const saveEditionPrefs = createSaveEditionPreferencesMutation();

	const loaded = $derived(query.data ? settingsPayload(query.data) : undefined);
	const unreadable = $derived(query.data?.settings_unreadable ?? false);
	const presets = $derived<BuiltinPresetView[]>(
		(query.data?.presets ?? []).map((preset) => ({
			...preset,
			profile: hydrateProfile(preset.profile)
		}))
	);

	let revision = $state('');
	let copyChoice = $state('');
	/** A failed check, copy, save, or purge, shown on the save bar. */
	let error = $state('');
	let saveMessage = $state('');
	let saveMessageTimer: ReturnType<typeof setTimeout> | undefined;

	function setSaveMessage(message: string): void {
		clearTimeout(saveMessageTimer);
		saveMessage = message;
		if (message) {
			saveMessageTimer = setTimeout(() => {
				saveMessage = '';
			}, 5000);
		}
	}

	// Coordinated `EditionPreferences.manage_unconfirmed` state:
	// guarded so a background refetch never overwrites an unsaved toggle flip.
	let manageUnconfirmedDraft = $state<boolean | null>(null);
	let manageUnconfirmedSeeded = $state<boolean | null>(null);

	$effect.pre(() => {
		const serverValue = editionPrefsQuery.data?.manage_unconfirmed;
		if (serverValue === undefined) return;
		const currentDraft = untrack(() => manageUnconfirmedDraft);
		const lastSeeded = untrack(() => manageUnconfirmedSeeded);
		if (currentDraft === null || currentDraft === lastSeeded) {
			manageUnconfirmedDraft = serverValue;
		}
		manageUnconfirmedSeeded = serverValue;
	});

	const editionDirty = $derived(
		manageUnconfirmedSeeded !== null &&
			manageUnconfirmedDraft !== null &&
			manageUnconfirmedDraft !== manageUnconfirmedSeeded
	);

	function discardEditionDraft(): void {
		if (manageUnconfirmedSeeded !== null) {
			manageUnconfirmedDraft = manageUnconfirmedSeeded;
		}
	}

	const section = createSettingsSection<LibraryManagementSettings>(
		{
			get data() {
				return loaded;
			},
			get isPending() {
				return query.isPending;
			},
			get isError() {
				return query.isError;
			},
			get error() {
				return query.error;
			},
			refetch: () => query.refetch()
		},
		{
			mutateAsync: async (settings) => {
				const saved = await update.mutateAsync({
					settings,
					expected_settings_revision: revision
				});
				revision = saved.settings_revision;
				return settingsPayload(saved);
			},
			get isPending() {
				return update.isPending;
			}
		},
		{
			extraDirty: () => editionDirty,
			onDiscardExtra: discardEditionDraft
		}
	);

	// Runs after the helper has taken the new data: an untouched draft now
	// holds it, so it carries its revision too.
	$effect.pre(() => {
		const latest = query.data?.settings_revision;
		if (latest !== undefined && !untrack(() => section.dirty)) revision = latest;
	});

	const profiles = $derived(section.draft?.profiles ?? []);
	const hasActiveAutomaticKnownRoot = $derived.by(() => {
		const draft = section.draft;
		if (!draft) return false;
		const knownIds = knownRootIds?.();
		return draft.root_assignments.some(
			(assignment) =>
				writesAutomatically(assignment) && (!knownIds || knownIds.includes(assignment.root_id))
		);
	});

	const driftQuery = getLibraryManagementDriftQuery(
		() => authStore.user?.id,
		() => {
			if (!section.dirty || unreadable || !hasActiveAutomaticKnownRoot || !section.draft) {
				return null;
			}
			return {
				settings: $state.snapshot(section.draft) as LibraryManagementSettings,
				expected_settings_revision: revision || null
			};
		},
		() => authStore.isAdmin && section.dirty && !unreadable && hasActiveAutomaticKnownRoot
	);

	const widenedRootIds = $derived.by(() => {
		if (!section.dirty || unreadable || !hasActiveAutomaticKnownRoot || driftQuery.isError) {
			return [];
		}
		const ids = driftQuery.data?.widened_root_ids ?? [];
		const knownIds = knownRootIds?.();
		return knownIds ? ids.filter((id) => knownIds.includes(id)) : [...ids];
	});

	const combinedDirty = $derived(section.dirty || editionDirty);

	// Clear any transient save banner as soon as new edits start.
	$effect(() => {
		if (combinedDirty) {
			clearTimeout(saveMessageTimer);
			saveMessage = '';
		}
	});

	// Cancel any pending auto-clear timer only when the component unmounts.
	$effect(() => () => clearTimeout(saveMessageTimer));

	// Remember per-root triggers while automatic organizing is toggled off in one edit.
	let rememberedTriggers: Record<string, AutomaticTriggers> = {};
	let rememberedAutomaticRoots: string[] | null = null;
	let automaticWhenUnmanaged: string[] = [];
	function forgetAutomatic(): void {
		rememberedTriggers = {};
		rememberedAutomaticRoots = null;
		automaticWhenUnmanaged = [];
	}
	$effect(() => {
		void revision;
		forgetAutomatic();
	});

	function replaceDraft(next: LibraryManagementSettings): void {
		const draft = section.draft;
		if (draft) Object.assign(draft, structuredClone(next));
	}

	function updateAssignment(
		rootId: string,
		change: (assignment: LibraryManagementRootAssignment) => LibraryManagementRootAssignment
	): void {
		const draft = section.draft;
		if (!draft) return;
		const next = change($state.snapshot(findAssignment(draft, rootId)));
		const exists = draft.root_assignments.some((assignment) => assignment.root_id === rootId);
		draft.root_assignments = exists
			? draft.root_assignments.map((assignment) =>
					assignment.root_id === rootId ? next : assignment
				)
			: [...draft.root_assignments, next];
	}

	function setRootAutomatic(rootId: string, on: boolean): void {
		updateAssignment(rootId, (assignment) => {
			if (!on) {
				const triggers = triggersOf(assignment);
				if (triggers) rememberedTriggers[rootId] = triggers;
				return applyRootAutomationMode(assignment, assignment.enabled ? 'manual' : 'hands_off');
			}
			const triggers = triggersOf(assignment) ?? rememberedTriggers[rootId];
			return applyRootAutomationMode({ ...assignment, ...triggers }, 'automatic');
		});
	}

	function setAutomaticForRoots(managedRootIds: string[], on: boolean): void {
		const draft = section.draft;
		if (!draft) return;
		if (!on) {
			const active = managedRootIds.filter((id) => writesAutomatically(findAssignment(draft, id)));
			const kept = [...active, ...automaticWhenUnmanaged.filter((id) => !active.includes(id))];
			if (kept.length > 0) rememberedAutomaticRoots = kept;
			automaticWhenUnmanaged = [];
			for (const id of active) setRootAutomatic(id, false);
			return;
		}
		const kept = (rememberedAutomaticRoots ?? []).filter((id) => managedRootIds.includes(id));
		rememberedAutomaticRoots = null;
		for (const id of kept.length > 0 ? kept : managedRootIds) {
			if (!writesAutomatically(findAssignment(draft, id))) setRootAutomatic(id, true);
		}
	}

	function setRootManaged(rootId: string, on: boolean): void {
		if (on && automaticWhenUnmanaged.includes(rootId)) {
			automaticWhenUnmanaged = automaticWhenUnmanaged.filter((id) => id !== rootId);
			setRootAutomatic(rootId, true);
			return;
		}
		updateAssignment(rootId, (assignment) => {
			if (on) return applyRootAutomationMode(assignment, 'manual');
			if (writesAutomatically(assignment) && !automaticWhenUnmanaged.includes(rootId)) {
				automaticWhenUnmanaged = [...automaticWhenUnmanaged, rootId];
			}
			const triggers = triggersOf(assignment);
			if (triggers) rememberedTriggers[rootId] = triggers;
			return applyRootAutomationMode(assignment, 'hands_off');
		});
	}

	function rootLabelsFor(profileId: string, roots: LibraryRootSettings[]): string[] {
		const draft = section.draft;
		if (!draft) return [];
		return roots.flatMap((root) => {
			const assignment = draft.root_assignments.find((value) => value.root_id === root.id);
			return assignment && (assignment.profile_id ?? draft.default_profile_id) === profileId
				? [root.label]
				: [];
		});
	}

	async function saveEditionPreference(): Promise<boolean> {
		if (!editionDirty) return true;
		const loadedPrefs = editionPrefsQuery.data;
		if (!loadedPrefs || manageUnconfirmedDraft === null) return false;
		const next: EditionPreferences = {
			...structuredClone($state.snapshot(loadedPrefs) as EditionPreferences),
			manage_unconfirmed: manageUnconfirmedDraft
		};
		try {
			const saved = await saveEditionPrefs.mutateAsync(next);
			manageUnconfirmedDraft = saved.manage_unconfirmed;
			manageUnconfirmedSeeded = saved.manage_unconfirmed;
			return true;
		} catch (err) {
			error =
				err instanceof Error && err.message
					? err.message
					: 'Could not save best-guess match setting.';
			return false;
		}
	}

	function discardAll(): void {
		forgetAutomatic();
		error = '';
		setSaveMessage('');
		if (section.dirty) section.discard();
		discardEditionDraft();
	}

	function createCustomProfile(
		source: LibraryManagementProfile,
		name: string
	): LibraryManagementProfile | null {
		const draft = section.draft;
		if (!draft) return null;
		const copy = structuredClone($state.snapshot(source) as LibraryManagementProfile);
		copy.id = createUuid();
		copy.name = name.trim();
		copy.preset_origin = null;
		copy.preset_version = null;
		copy.revision = '';
		draft.profiles = [...draft.profiles, copy];
		return copy;
	}

	return {
		section,
		query,
		editionPrefsQuery,
		get presets() {
			return presets;
		},
		get draft() {
			return section.draft;
		},
		get persisted() {
			return section.saved;
		},
		get dirty() {
			return section.dirty;
		},
		get editionDirty() {
			return editionDirty;
		},
		get combinedDirty() {
			return combinedDirty;
		},
		get savingEdition() {
			return saveEditionPrefs.isPending;
		},
		get manageUnconfirmed() {
			return manageUnconfirmedDraft ?? editionPrefsQuery.data?.manage_unconfirmed ?? false;
		},
		set manageUnconfirmed(value: boolean) {
			manageUnconfirmedDraft = value;
			error = '';
			setSaveMessage('');
		},
		get widenedRootIds() {
			return widenedRootIds;
		},
		get requiresActivationCheck() {
			return widenedRootIds.length > 0;
		},
		get revision() {
			return revision;
		},
		get error() {
			return error;
		},
		set error(message: string) {
			error = message;
		},
		get saveMessage() {
			return saveMessage;
		},
		set saveMessage(message: string) {
			setSaveMessage(message);
		},
		get profiles() {
			return profiles;
		},
		get defaultProfile() {
			return profiles.find((profile) => profile.id === section.draft?.default_profile_id) ?? null;
		},
		get activeAssignments() {
			return (section.saved?.root_assignments ?? []).filter(writesAutomatically);
		},
		get copySourceProfileId() {
			return profiles.some((profile) => profile.id === copyChoice)
				? copyChoice
				: (section.draft?.default_profile_id ?? '');
		},
		set copySourceProfileId(id: string) {
			copyChoice = id;
		},
		snapshot(): LibraryManagementSettings | null {
			return section.draft ? ($state.snapshot(section.draft) as LibraryManagementSettings) : null;
		},
		replaceDraft,
		discardAll,
		saveEditionPreference,
		createCustomProfile,
		accept(saved: LibraryManagementSettingsResponse): void {
			revision = saved.settings_revision;
			const next = settingsPayload(saved);
			section.adoptSaved(next);
			void setQueryDataWithPersister(
				LibraryManagementQueryKeyFactory.settings(authStore.user?.id),
				saved,
				undefined,
				queryClient
			);
		},
		acceptCopy(result: { profile: LibraryManagementProfile; settings_revision: string }): void {
			const draft = section.draft;
			if (!draft) return;
			const wasDirty = section.dirty;
			draft.profiles = upsertProfile(draft.profiles, hydrateProfile(result.profile));
			revision = result.settings_revision;
			if (!wasDirty) {
				section.adoptSaved(structuredClone($state.snapshot(draft) as LibraryManagementSettings));
			}
		},
		acceptImport(result: LibraryManagementProfileImportResponse): void {
			const draft = section.draft;
			if (!draft) return;
			const wasDirty = section.dirty;
			draft.profiles = upsertProfile(draft.profiles, hydrateProfile(result.profile));
			draft.naming_scripts = upsertScripts(draft.naming_scripts, result.naming_scripts);
			draft.tagging_scripts = upsertScripts(draft.tagging_scripts, result.tagging_scripts);
			revision = result.settings_revision;
			copyChoice = result.profile.id;
			if (!wasDirty) {
				section.adoptSaved(structuredClone($state.snapshot(draft) as LibraryManagementSettings));
			}
		},
		acceptDelete(saved: LibraryManagementSettingsResponse, deletedProfileId: string): void {
			const draft = section.draft;
			if (!draft) return;
			const wasDirty = section.dirty;
			draft.profiles = draft.profiles.filter((profile) => profile.id !== deletedProfileId);
			revision = saved.settings_revision;
			if (!wasDirty) {
				section.adoptSaved(settingsPayload(saved));
			}
		},
		assignmentFor(rootId: string): LibraryManagementRootAssignment {
			return findAssignment(section.draft, rootId);
		},
		persistedAssignmentFor(rootId: string): LibraryManagementRootAssignment {
			return findAssignment(section.saved, rootId);
		},
		updateAssignment,
		setRootAutomatic,
		setAutomaticForRoots,
		setRootManaged,
		updateOverrides(rootId: string, change: Partial<LibraryManagementRootOverrides>): void {
			updateAssignment(rootId, (assignment) => ({
				...assignment,
				overrides: { ...(assignment.overrides ?? emptyOverrides()), ...change }
			}));
		},
		setDefaultProfile(profileId: string): void {
			if (section.draft) section.draft.default_profile_id = profileId;
		},
		patchDraft(
			patch: Partial<
				Pick<
					LibraryManagementSettings,
					| 'undo_retention_days'
					| 'preview_retention_hours'
					| 'recycle_retention_days'
					| 'recycle_bin_path'
				>
			>
		): void {
			if (section.draft) Object.assign(section.draft, patch);
		},
		patchExternalRefresh(patch: Partial<LibraryManagementSettings['external_refresh']>): void {
			if (section.draft) Object.assign(section.draft.external_refresh, patch);
		},
		editProfile(profileId: string, change: (profile: LibraryManagementProfile) => void): void {
			const profile = section.draft?.profiles.find((item) => item.id === profileId);
			if (profile) change(profile);
		},
		rootLabelsFor,
		deleteBlocker(profile: LibraryManagementProfile, roots: LibraryRootSettings[]): string | null {
			const draft = section.draft;
			if (!draft || profile.preset_origin) return null;
			if (profiles.length === 1) return 'You need at least one rule set';
			if (profile.id === draft.default_profile_id) return 'Library default';
			if (rootLabelsFor(profile.id, roots).length > 0) return 'Used by a library folder';
			return null;
		}
	};
}
