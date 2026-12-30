// Pure list, profile-toggle, root-assignment, and genre-alias helpers shared
// by the Library Management rules and customize editors.
import type {
	GenreManagementSettings,
	LibraryManagementProfile,
	LibraryManagementRootAssignment,
	LibraryManagementRootOverrides,
	LibraryManagementSettings,
	LibraryManagementSettingsResponse,
	ManagementFieldMode,
	ManagementScriptSettings
} from '$lib/features/library-management/queries/types';
import { hydrateProfile } from './rulesPresetHelpers';

export type RootAutomationMode = 'hands_off' | 'manual' | 'automatic';

/** A folder's automatic triggers, kept while automatic organizing is off within one edit. */
export type AutomaticTriggers = Pick<
	LibraryManagementRootAssignment,
	| 'automatic_acquisitions'
	| 'automatic_drop_imports'
	| 'automatic_scan_discovered'
	| 'automatic_custom_editions'
>;

export type GenreAliasRow = GenreManagementSettings['aliases'][number];

/** Adds or removes one value, keeping the list's order. */
export function toggled<T>(values: T[], value: T, checked: boolean): T[] {
	if (!checked) return values.filter((item) => item !== value);
	return values.includes(value) ? values : [...values, value];
}

/** Join names with commas and "and" before the final item. */
export function listNames(names: string[]): string {
	if (names.length <= 1) return names[0] ?? '';
	return `${names.slice(0, -1).join(', ')} and ${names[names.length - 1]}`;
}

/** The non-empty, trimmed lines of a one-per-line textarea. */
export function lines(value: string): string[] {
	return value
		.split('\n')
		.map((item) => item.trim())
		.filter(Boolean);
}

/** Format a genre alias's single or multi-target list for text editing. */
export function aliasTargetsText(alias: GenreAliasRow): string {
	if (alias.targets && alias.targets.length > 0) return alias.targets.join(', ');
	return alias.target;
}

/** Parse comma-separated genre alias targets into trimmed non-empty strings. */
export function parseAliasTargets(raw: string): string[] {
	return raw
		.split(',')
		.map((part) => part.trim())
		.filter((part) => part.length > 0);
}

/** True when a genre alias has at least one non-empty target (in draft or committed). */
export function aliasHasTarget(alias: GenreAliasRow, draftRaw: string | undefined): boolean {
	if (draftRaw !== undefined) return parseAliasTargets(draftRaw).length > 0;
	return (
		Boolean(alias.targets?.some((entry) => entry.trim().length > 0)) ||
		alias.target.trim().length > 0
	);
}

/** Validate the Customize sheet draft before Done can commit changes. */
export function validateCustomizeDraft(
	profile: LibraryManagementProfile | null,
	namingScripts: readonly ManagementScriptSettings[],
	taggingScripts: readonly ManagementScriptSettings[],
	draftRawForAlias: (alias: GenreAliasRow) => string | undefined
): string | null {
	if (!profile) return null;
	if (namingScripts.some((script) => !script.name.trim())) {
		return 'Give every naming script a name before applying.';
	}
	if (taggingScripts.some((script) => !script.name.trim())) {
		return 'Give every tagging script a name before applying.';
	}
	if (
		(profile.organization.path_rules ?? []).some(
			(rule) => !rule.label.trim() || !rule.condition.trim() || !rule.template.trim()
		)
	) {
		return 'Give every path rule a name, a condition and a path template.';
	}
	if (
		profile.genres.aliases.some(
			(alias) => !alias.source.trim() || !aliasHasTarget(alias, draftRawForAlias(alias))
		)
	) {
		return 'Fill in both sides of every genre alias, or remove blank rows.';
	}
	return null;
}

/** Summarize the primary tag write policy (`fill_missing` vs `replace`) for a profile. */
export function profileTagWriteMode(profile: LibraryManagementProfile): 'fill_missing' | 'replace' {
	const coreFields = profile.metadata.fields.filter(
		(field) => !field.field.startsWith('acoustid_') && field.mode !== 'disabled'
	);
	if (coreFields.some((field) => field.mode === 'replace')) return 'replace';
	return 'fill_missing';
}

/** Update every non-AcoustID field on a profile to `fill_missing` or `replace`. */
export function setProfileTagWriteMode(
	profile: LibraryManagementProfile,
	mode: 'fill_missing' | 'replace'
): void {
	profile.metadata.fields = profile.metadata.fields.map((field) => {
		if (field.field.startsWith('acoustid_')) return field;
		return {
			...field,
			mode,
			clear_when_canonical_missing: mode === 'replace' ? field.clear_when_canonical_missing : false
		};
	});
}

/**
 * Toggle metadata writing on or off. When turning writing ON from a profile
 * whose non-AcoustID fields are all `disabled`/`preserve` (such as `Names and
 * folders`), activate those fields to `fill_missing` so saving actually writes tags.
 */
export function setProfileMetadataEnabled(
	profile: LibraryManagementProfile,
	enabled: boolean
): void {
	const wasOff = !profile.metadata.enabled;
	profile.metadata.enabled = enabled;
	if (wasOff && enabled) {
		const hasActiveField = profile.metadata.fields.some(
			(field) =>
				!field.field.startsWith('acoustid_') &&
				field.mode !== 'disabled' &&
				field.mode !== 'preserve'
		);
		if (!hasActiveField) {
			setProfileTagWriteMode(profile, 'fill_missing');
		}
	}
}

/** True when either AcoustID field is active on a profile. */
export function profileAcoustIdEnabled(profile: LibraryManagementProfile): boolean {
	return profile.metadata.fields.some(
		(field) => field.field.startsWith('acoustid_') && field.mode !== 'disabled'
	);
}

/** Toggle AcoustID fields on or off without altering other managed fields. */
export function setProfileAcoustIdEnabled(
	profile: LibraryManagementProfile,
	enabled: boolean
): void {
	const targetMode: ManagementFieldMode = enabled ? 'fill_missing' : 'disabled';
	const next = profile.metadata.fields.map((field) =>
		field.field.startsWith('acoustid_')
			? { ...field, mode: targetMode, clear_when_canonical_missing: false }
			: field
	);
	for (const name of ['acoustid_id', 'acoustid_fingerprint']) {
		if (!next.some((field) => field.field === name)) {
			next.push({ field: name, mode: targetMode, clear_when_canonical_missing: false });
		}
	}
	profile.metadata.fields = next;
}

function hydrateAssignment(
	assignment: LibraryManagementRootAssignment
): LibraryManagementRootAssignment {
	return {
		...assignment,
		activation_confirmed_by: assignment.activation_confirmed_by ?? null
	};
}

/** Strip response-only metadata (`presets`, `managed_fields`, etc.) and hydrate defaults. */
export function settingsPayload(
	response: LibraryManagementSettingsResponse
): LibraryManagementSettings {
	const value = structuredClone(response);
	const {
		settings_revision: _revision,
		managed_fields: _fields,
		recycle_bin_warning: _warning,
		settings_unreadable: _unreadable,
		organize_job_id: _organizeJobId,
		presets: _presets,
		...settings
	} = value;
	return {
		...settings,
		profiles: settings.profiles.map(hydrateProfile),
		root_assignments: settings.root_assignments.map(hydrateAssignment)
	};
}

/** Count how many automatic triggers are currently enabled on a root assignment. */
export function activeAutomaticTriggerCount(assignment: LibraryManagementRootAssignment): number {
	return (
		(assignment.automatic_acquisitions ? 1 : 0) +
		(assignment.automatic_drop_imports ? 1 : 0) +
		(assignment.automatic_scan_discovered ? 1 : 0)
	);
}

/** True when a root is set up and at least one automatic trigger is on. */
export function writesAutomatically(assignment: LibraryManagementRootAssignment): boolean {
	return (
		assignment.enabled &&
		(assignment.automatic_acquisitions ||
			assignment.automatic_drop_imports ||
			assignment.automatic_scan_discovered)
	);
}

/** Puts a folder in one of its three states: left alone, organized when asked, or automatic. */
export function applyRootAutomationMode(
	assignment: LibraryManagementRootAssignment,
	mode: RootAutomationMode
): LibraryManagementRootAssignment {
	if (mode === 'hands_off') {
		return {
			...assignment,
			enabled: false,
			automatic_acquisitions: false,
			automatic_drop_imports: false,
			automatic_scan_discovered: false,
			automatic_custom_editions: false
		};
	}
	if (mode === 'manual') {
		return {
			...assignment,
			enabled: true,
			automatic_acquisitions: false,
			automatic_drop_imports: false,
			automatic_scan_discovered: false,
			automatic_custom_editions: false
		};
	}
	const hasAnyTrigger =
		assignment.automatic_acquisitions ||
		assignment.automatic_drop_imports ||
		assignment.automatic_scan_discovered;
	return {
		...assignment,
		enabled: true,
		automatic_acquisitions: hasAnyTrigger ? assignment.automatic_acquisitions : true,
		automatic_drop_imports: hasAnyTrigger ? assignment.automatic_drop_imports : true,
		automatic_scan_discovered: hasAnyTrigger ? assignment.automatic_scan_discovered : false,
		automatic_custom_editions: hasAnyTrigger ? assignment.automatic_custom_editions : false
	};
}

export function triggersOf(assignment: LibraryManagementRootAssignment): AutomaticTriggers | null {
	if (activeAutomaticTriggerCount(assignment) === 0) return null;
	return {
		automatic_acquisitions: assignment.automatic_acquisitions,
		automatic_drop_imports: assignment.automatic_drop_imports,
		automatic_scan_discovered: assignment.automatic_scan_discovered,
		automatic_custom_editions: assignment.automatic_custom_editions
	};
}

export function emptyOverrides(): LibraryManagementRootOverrides {
	return {
		metadata_enabled: null,
		genres_enabled: null,
		embedded_artwork_enabled: null,
		external_artwork_enabled: null,
		rename_enabled: null,
		move_enabled: null,
		move_sidecars: null,
		naming_script_id: null,
		multi_disc_naming_mode: 'inherit',
		multi_disc_naming_script_id: null
	};
}

function emptyAssignment(rootId: string): LibraryManagementRootAssignment {
	return {
		root_id: rootId,
		profile_id: null,
		overrides: null,
		enabled: true,
		automatic_acquisitions: false,
		automatic_drop_imports: false,
		automatic_scan_discovered: false,
		automatic_custom_editions: false,
		activation_profile_revision: null,
		activation_naming_policy_revision: null,
		activation_policy_revision: null,
		activation_settings_revision: null,
		activation_preview_token: null,
		activation_preview_hash: null,
		activation_confirmed_at: null,
		activation_confirmed_by: null
	};
}

function compareById(a: { id: string }, b: { id: string }): number {
	return a.id < b.id ? -1 : a.id > b.id ? 1 : 0;
}

export function upsertProfile(
	current: LibraryManagementProfile[],
	profile: LibraryManagementProfile
): LibraryManagementProfile[] {
	const saved = structuredClone(profile);
	const next = current.some((value) => value.id === saved.id)
		? current.map((value) => (value.id === saved.id ? saved : value))
		: [...current, saved];
	return next.sort(compareById);
}

export function upsertScripts(
	current: ManagementScriptSettings[],
	created: ManagementScriptSettings[]
): ManagementScriptSettings[] {
	const createdIds = created.map((script) => script.id);
	return [
		...current.filter((script) => !createdIds.includes(script.id)),
		...structuredClone(created)
	].sort(compareById);
}

export function findAssignment(
	settings: LibraryManagementSettings | undefined,
	rootId: string
): LibraryManagementRootAssignment {
	return (
		settings?.root_assignments.find((assignment) => assignment.root_id === rootId) ??
		emptyAssignment(rootId)
	);
}
