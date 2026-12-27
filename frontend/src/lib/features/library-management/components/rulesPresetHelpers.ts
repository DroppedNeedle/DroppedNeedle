/**
 * Pure preset helpers driven exclusively by server-provided `BuiltinPresetView`
 * profiles: hydration of `skip_serializing_if` fields, preset application,
 * aspect-level diffing, and per-group reset/copy operations.
 */
import { Copy, FileBraces, FileUp, Pencil, Plus, Star, Trash2 } from 'lucide-svelte';

import type {
	BuiltinPresetView,
	LibraryManagementProfile,
	ManagementSampleReceiptResponse,
	ManagementScriptSettings
} from '$lib/features/library-management/queries/types';
import type { MenuItem } from '$lib/ui/ContextMenu.svelte';
import { same } from '$lib/ui/settingsSection.svelte';

export type PresetGroupKey =
	'metadata' | 'genres' | 'artwork' | 'organization' | 'enrichment' | 'identity' | 'notification';

export const PRESET_GROUPS: readonly PresetGroupKey[] = [
	'metadata',
	'genres',
	'artwork',
	'organization',
	'enrichment',
	'identity',
	'notification'
];

export const PRESET_GROUP_COPY: Record<PresetGroupKey, { label: string; description: string }> = {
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

export interface PresetMatchSummary {
	selectedPreset: string | null;
	baseOrigin: string;
	baseLabel: string;
	changeCount: number;
	isLegacy: boolean;
}

export function isPresetGroupKey(value: string): value is PresetGroupKey {
	return (PRESET_GROUPS as readonly string[]).includes(value);
}

/**
 * Hydrate all optional/defaulted fields that Rust omits via `skip_serializing_if`
 * so `section.saved`, `section.draft`, and server `preset.profile` always share
 * identical key shapes before diffing or applying.
 */
export function hydrateProfile(profile: LibraryManagementProfile): LibraryManagementProfile {
	return {
		...profile,
		metadata: {
			...profile.metadata,
			normalize_tags: Boolean(profile.metadata.normalize_tags)
		},
		genres: {
			...profile.genres,
			collapse_subgenres: Boolean(profile.genres.collapse_subgenres),
			casing: profile.genres.casing ?? 'vocabulary',
			aliases: profile.genres.aliases.map((alias) => ({
				source: alias.source,
				target: alias.target,
				targets: Array.isArray(alias.targets) ? [...alias.targets] : []
			}))
		},
		artwork: {
			...profile.artwork,
			use_edition_cover: Boolean(profile.artwork.use_edition_cover)
		},
		organization: {
			...profile.organization,
			path_rules: Array.isArray(profile.organization.path_rules)
				? profile.organization.path_rules
				: []
		},
		identity: {
			...profile.identity,
			unmatched_albums: profile.identity.unmatched_albums ?? 'skip'
		}
	};
}

/** Active (non-legacy) built-in presets in selector order. */
export function activePresets(presets: readonly BuiltinPresetView[]): BuiltinPresetView[] {
	return presets.filter((preset) => !preset.legacy);
}

/** Find a built-in preset (active or legacy) by its stable origin key. */
export function findPresetByOrigin(
	presets: readonly BuiltinPresetView[],
	origin: string | null | undefined
): BuiltinPresetView | null {
	if (!origin) return null;
	return presets.find((preset) => preset.origin === origin) ?? null;
}

/**
 * Apply a canonical server preset profile onto `profile` while preserving its
 * identity (`id`, `name`, `description`, `preset_origin`, `preset_version`,
 * `revision`). Only overwrites naming script IDs when the preset's script ID
 * exists in `namingScripts` (or is `null` for multi-disc).
 */
export function applyPresetToProfile(
	profile: LibraryManagementProfile,
	presetProfile: LibraryManagementProfile,
	namingScripts: readonly ManagementScriptSettings[] = []
): void {
	const source = hydrateProfile(presetProfile);
	const currentNamingId = profile.organization.naming_script_id;
	const currentMultiId = profile.organization.multi_disc_naming_script_id;

	profile.organization = structuredClone(source.organization);
	if (!namingScripts.some((script) => script.id === source.organization.naming_script_id)) {
		profile.organization.naming_script_id = currentNamingId;
	}
	if (
		source.organization.multi_disc_naming_script_id !== null &&
		!namingScripts.some((script) => script.id === source.organization.multi_disc_naming_script_id)
	) {
		profile.organization.multi_disc_naming_script_id = currentMultiId;
	}

	profile.metadata = structuredClone(source.metadata);
	profile.genres = structuredClone(source.genres);
	profile.artwork = structuredClone(source.artwork);
	profile.enrichment = structuredClone(source.enrichment);
	profile.identity = structuredClone(source.identity);
	profile.notification = structuredClone(source.notification);
}

function sameStringSet(a: readonly string[], b: readonly string[]): boolean {
	if (a.length !== b.length) return false;
	const sortedA = [...a].sort();
	const sortedB = [...b].sort();
	return sortedA.every((value, index) => value === sortedB[index]);
}

/**
 * Aspect-level diff strictly against a server-provided preset profile (zero
 * hardcoded defaults, UUIDs, or pattern arrays).
 */
export function countDiffsAgainstPreset(
	profile: LibraryManagementProfile,
	presetProfile: LibraryManagementProfile,
	namingScripts: readonly ManagementScriptSettings[] = []
): number {
	const current = hydrateProfile(profile);
	const preset = hydrateProfile(presetProfile);
	let diffs = 0;

	if (current.organization.rename_enabled !== preset.organization.rename_enabled) diffs += 1;
	if (current.organization.move_enabled !== preset.organization.move_enabled) diffs += 1;
	if (current.organization.move_sidecars !== preset.organization.move_sidecars) diffs += 1;
	if (!same(current.organization.path_rules ?? [], preset.organization.path_rules ?? [])) {
		diffs += 1;
	}
	if (!same(current.organization.compatibility, preset.organization.compatibility)) diffs += 1;
	if (!same(current.organization.sidecar_patterns, preset.organization.sidecar_patterns)) {
		diffs += 1;
	}
	if (
		namingScripts.some((script) => script.id === preset.organization.naming_script_id) &&
		current.organization.naming_script_id !== preset.organization.naming_script_id
	) {
		diffs += 1;
	}
	const presetMultiId = preset.organization.multi_disc_naming_script_id;
	if (
		(presetMultiId === null || namingScripts.some((script) => script.id === presetMultiId)) &&
		current.organization.multi_disc_naming_script_id !== presetMultiId
	) {
		diffs += 1;
	}

	if (current.metadata.enabled !== preset.metadata.enabled) {
		diffs += 1;
	} else {
		const currentFields = new Map(current.metadata.fields.map((field) => [field.field, field]));
		const presetFields = new Map(preset.metadata.fields.map((field) => [field.field, field]));
		const allNames = new Set([...currentFields.keys(), ...presetFields.keys()]);
		const fieldGroupDiffers = (isAcoustId: boolean): boolean => {
			for (const name of allNames) {
				if (name.startsWith('acoustid_') !== isAcoustId) continue;
				const cur = currentFields.get(name);
				const exp = presetFields.get(name);
				const curMode = cur?.mode ?? 'disabled';
				const expMode = exp?.mode ?? 'disabled';
				const curClear = Boolean(cur?.clear_when_canonical_missing);
				const expClear = Boolean(exp?.clear_when_canonical_missing);
				if (curMode !== expMode || curClear !== expClear) return true;
			}
			return false;
		};
		if (fieldGroupDiffers(false)) diffs += 1;
		if (fieldGroupDiffers(true)) diffs += 1;
	}
	if (Boolean(current.metadata.normalize_tags) !== Boolean(preset.metadata.normalize_tags)) {
		diffs += 1;
	}
	if (
		current.metadata.relationships.enabled !== preset.metadata.relationships.enabled ||
		!sameStringSet(current.metadata.relationships.types, preset.metadata.relationships.types)
	) {
		diffs += 1;
	}
	if (
		current.metadata.scrub_unmanaged_tags !== preset.metadata.scrub_unmanaged_tags ||
		current.metadata.preserve_embedded_art_during_scrub !==
			preset.metadata.preserve_embedded_art_during_scrub ||
		!same(current.metadata.preserve_fields, preset.metadata.preserve_fields) ||
		!same(current.metadata.tagging_script_ids, preset.metadata.tagging_script_ids)
	) {
		diffs += 1;
	}
	if (!same(current.metadata.artist_credits, preset.metadata.artist_credits)) {
		diffs += 1;
	}

	if (current.genres.enabled !== preset.genres.enabled) {
		diffs += 1;
	} else if (current.genres.enabled && current.genres.mode !== preset.genres.mode) {
		diffs += 1;
	}
	if (
		!same(current.genres.sources, preset.genres.sources) ||
		current.genres.maximum_count !== preset.genres.maximum_count ||
		current.genres.musicbrainz_minimum_count !== preset.genres.musicbrainz_minimum_count ||
		current.genres.listenbrainz_minimum_count !== preset.genres.listenbrainz_minimum_count ||
		current.genres.listenbrainz_curated_only !== preset.genres.listenbrainz_curated_only ||
		current.genres.canonicalize !== preset.genres.canonicalize ||
		Boolean(current.genres.collapse_subgenres) !== Boolean(preset.genres.collapse_subgenres) ||
		(current.genres.casing ?? 'vocabulary') !== (preset.genres.casing ?? 'vocabulary') ||
		!same(current.genres.allowlist, preset.genres.allowlist) ||
		!same(current.genres.denylist, preset.genres.denylist) ||
		!same(current.genres.aliases, preset.genres.aliases) ||
		!same(current.genres.preferred_casing, preset.genres.preferred_casing) ||
		current.genres.write_primary_only_for_constrained_formats !==
			preset.genres.write_primary_only_for_constrained_formats
	) {
		diffs += 1;
	}

	if (!same(current.enrichment.lyrics, preset.enrichment.lyrics)) {
		diffs += 1;
	}
	if (
		current.enrichment.replaygain.enabled !== preset.enrichment.replaygain.enabled ||
		(current.enrichment.replaygain.enabled &&
			current.enrichment.replaygain.mode !== preset.enrichment.replaygain.mode) ||
		current.enrichment.replaygain.album_aware !== preset.enrichment.replaygain.album_aware ||
		current.enrichment.replaygain.required !== preset.enrichment.replaygain.required
	) {
		diffs += 1;
	}

	if (current.artwork.embedded_enabled !== preset.artwork.embedded_enabled) diffs += 1;
	if (current.artwork.external_enabled !== preset.artwork.external_enabled) diffs += 1;
	if (Boolean(current.artwork.use_edition_cover) !== Boolean(preset.artwork.use_edition_cover)) {
		diffs += 1;
	}
	if (
		current.artwork.never_replace_with_smaller !== preset.artwork.never_replace_with_smaller ||
		current.artwork.embedded_maximum_size !== preset.artwork.embedded_maximum_size ||
		current.artwork.embedded_format !== preset.artwork.embedded_format ||
		current.artwork.external_maximum_size !== preset.artwork.external_maximum_size ||
		current.artwork.external_format !== preset.artwork.external_format ||
		!same(current.artwork.local_file_patterns, preset.artwork.local_file_patterns)
	) {
		diffs += 1;
	}

	if (
		(current.identity.unmatched_albums ?? 'skip') !== (preset.identity.unmatched_albums ?? 'skip')
	) {
		diffs += 1;
	}
	if (
		current.identity.automatic_edition_acceptance_enabled !==
		preset.identity.automatic_edition_acceptance_enabled
	) {
		diffs += 1;
	}
	if (
		current.notification.refresh_external_servers !== preset.notification.refresh_external_servers
	) {
		diffs += 1;
	}

	return diffs;
}

/**
 * Determine which server preset matches a profile (exact match or closest active
 * base + diff count) so the reserved status line never reports phantom diffs.
 */
export function describePresetMatch(
	profile: LibraryManagementProfile,
	presets: readonly BuiltinPresetView[],
	namingScripts: readonly ManagementScriptSettings[] = []
): PresetMatchSummary | null {
	if (presets.length === 0) return null;

	const tracked = findPresetByOrigin(presets, profile.preset_origin);
	if (tracked) {
		const changeCount = countDiffsAgainstPreset(profile, tracked.profile, namingScripts);
		return {
			selectedPreset: changeCount === 0 && !tracked.legacy ? tracked.origin : null,
			baseOrigin: tracked.origin,
			baseLabel: tracked.label,
			changeCount,
			isLegacy: tracked.legacy
		};
	}

	const candidates = activePresets(presets);
	const pool = candidates.length > 0 ? candidates : presets;
	let best: { preset: BuiltinPresetView; count: number } = {
		preset: pool[0],
		count: Number.POSITIVE_INFINITY
	};
	for (const preset of pool) {
		const count = countDiffsAgainstPreset(profile, preset.profile, namingScripts);
		if (count < best.count) {
			best = { preset, count };
		}
	}
	return {
		selectedPreset: best.count === 0 && !best.preset.legacy ? best.preset.origin : null,
		baseOrigin: best.preset.origin,
		baseLabel: best.preset.label,
		changeCount: best.count,
		isLegacy: best.preset.legacy
	};
}

export function groupDiffers(
	currentSnapshot: LibraryManagementProfile,
	presetProfile: LibraryManagementProfile,
	group: PresetGroupKey
): boolean {
	return !same(currentSnapshot[group], presetProfile[group]);
}

export function copyPresetGroup(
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

/** Compact one-line summary shown in the mobile live receipt bar (< 1280px). */
export function formatMobileReceiptSummary(
	receipt: ManagementSampleReceiptResponse | null
): string {
	if (!receipt) return 'Loading sample album...';
	const pathSample =
		receipt.naming_and_paths.samples.find((item) => item.changed) ??
		receipt.naming_and_paths.samples[0];
	if (
		(receipt.naming_and_paths.rename_enabled || receipt.naming_and_paths.move_enabled) &&
		pathSample
	) {
		return pathSample.after_relative_path;
	}
	const activeParts: string[] = [];
	if (receipt.tags.enabled) activeParts.push('tags');
	if (receipt.genres.enabled) activeParts.push('genres');
	if (receipt.embedded_artwork.enabled || receipt.external_cover.enabled) {
		activeParts.push('artwork');
	}
	return activeParts.length > 0 ? `Updates ${activeParts.join(', ')}` : 'No file changes';
}

/** Reset one preset section and bump `preset_version` once every upgrade group matches. */
export function resetProfilePresetSection(
	profile: LibraryManagementProfile,
	serverPresetProfile: LibraryManagementProfile,
	group: PresetGroupKey,
	upgradeGroups: readonly PresetGroupKey[],
	snapshotOf: (p: LibraryManagementProfile) => LibraryManagementProfile = (p) => p
): void {
	copyPresetGroup(profile, serverPresetProfile, group);
	const snapshot = snapshotOf(profile);
	if (
		serverPresetProfile.preset_version != null &&
		upgradeGroups.every(
			(upgradeGroup) => !groupDiffers(snapshot, serverPresetProfile, upgradeGroup)
		)
	) {
		profile.preset_version = serverPresetProfile.preset_version;
	}
}

/** Apply all pending preset update groups and advance `preset_version`. */
export function applyProfilePresetUpdates(
	profile: LibraryManagementProfile,
	serverPresetProfile: LibraryManagementProfile,
	upgradeGroups: readonly PresetGroupKey[],
	diffGroups: readonly PresetGroupKey[]
): void {
	const groupsToReset = upgradeGroups.length > 0 ? upgradeGroups : diffGroups;
	for (const group of groupsToReset) {
		copyPresetGroup(profile, serverPresetProfile, group);
	}
	if (serverPresetProfile.preset_version != null) {
		profile.preset_version = serverPresetProfile.preset_version;
	}
}

/**
 * Apply a selected preset origin onto the draft, switching between built-in
 * profiles without mutating `preset_origin` when a matching built-in exists.
 * Returns the profile id to select (if changed), or `null`.
 */
export function applyPresetSelection(
	draft: {
		profiles: LibraryManagementProfile[];
		default_profile_id: string;
		naming_scripts: ManagementScriptSettings[];
	},
	activeProfile: LibraryManagementProfile,
	presets: readonly BuiltinPresetView[],
	origin: string
): string | null {
	const preset = findPresetByOrigin(presets, origin);
	if (!preset) return null;
	if (activeProfile.preset_origin !== null) {
		const matchingBuiltIn = draft.profiles.find((profile) => profile.preset_origin === origin);
		if (matchingBuiltIn) {
			const wasDefault = activeProfile.id === draft.default_profile_id;
			if (countDiffsAgainstPreset(matchingBuiltIn, preset.profile, draft.naming_scripts) > 0) {
				applyPresetToProfile(matchingBuiltIn, preset.profile, draft.naming_scripts);
			}
			if (wasDefault) draft.default_profile_id = matchingBuiltIn.id;
			return matchingBuiltIn.id;
		}
	}
	applyPresetToProfile(activeProfile, preset.profile, draft.naming_scripts);
	return null;
}

/** Resolve the recommended server preset (or fallback) for creating a new custom profile. */
export function resolveRecommendedPreset(
	presets: readonly BuiltinPresetView[]
): BuiltinPresetView | null {
	return (
		presets.find((preset) => preset.recommended) ??
		findPresetByOrigin(presets, 'names_folders_and_missing_tags')
	);
}

/** True when a built-in profile is behind the server's latest preset version or has upgrade groups. */
export function isPresetUpdateAvailable(
	profile: LibraryManagementProfile | null,
	serverPresetProfile: LibraryManagementProfile | null,
	upgradeGroups: readonly PresetGroupKey[]
): boolean {
	if (!profile?.preset_origin || !serverPresetProfile) return false;
	const targetVersion = serverPresetProfile.preset_version;
	const currentVersion = profile.preset_version;
	if (targetVersion != null && currentVersion != null) return currentVersion < targetVersion;
	return upgradeGroups.length > 0;
}

/** Compute the Rules tab SaveBar status banner from draft, drift, and save state. */
export function computeRulesSaveBarStatus(params: {
	error: string;
	sectionStatus: { tone: 'success' | 'error' | 'info'; message: string } | null;
	combinedDirty: boolean;
	requiresActivationCheck: boolean;
	widenedCount: number;
	saveMessage: string;
}): { tone: 'success' | 'error' | 'info'; message: string } | null {
	if (params.error) return { tone: 'error', message: params.error };
	if (params.sectionStatus?.tone === 'error') return params.sectionStatus;
	if (params.combinedDirty && params.requiresActivationCheck) {
		const count = params.widenedCount;
		return {
			tone: 'info',
			message: `Automatic rules widened for ${count} ${count === 1 ? 'folder' : 'folders'}. Review 5 sample albums before turning on.`
		};
	}
	if (params.combinedDirty) return { tone: 'info', message: 'Unsaved rule changes.' };
	if (params.saveMessage) return { tone: 'success', message: params.saveMessage };
	return params.sectionStatus ?? null;
}

/** Build the Rules tab's rule-set ContextMenu actions. */
export function buildProfileMenuItems(params: {
	profile: LibraryManagementProfile;
	isDefault: boolean;
	dirty: boolean;
	deleteBlocker: string | null;
	onNew: () => void;
	onDuplicate: () => void;
	onRename: () => void;
	onSetDefault: () => void;
	onExport: () => void;
	onImport: () => void;
	onDelete: () => void;
}): MenuItem[] {
	const { profile, isDefault, dirty, deleteBlocker } = params;
	const canDelete = !profile.preset_origin && deleteBlocker === null;
	const items: MenuItem[] = [
		{ label: 'New rule set', icon: Plus, onclick: params.onNew },
		{ label: 'Duplicate', icon: Copy, onclick: params.onDuplicate },
		{
			label: 'Rename',
			icon: Pencil,
			disabled: Boolean(profile.preset_origin),
			onclick: params.onRename
		},
		{
			label: isDefault ? 'Library default' : 'Set as default',
			icon: Star,
			disabled: isDefault,
			onclick: params.onSetDefault
		},
		{
			label: 'Export JSON / code',
			icon: FileBraces,
			disabled: dirty,
			onclick: params.onExport
		},
		{ label: 'Import rule set', icon: FileUp, onclick: params.onImport }
	];
	if (!profile.preset_origin) {
		items.push({
			label: deleteBlocker ? `Delete (${deleteBlocker})` : 'Delete rule set',
			icon: Trash2,
			disabled: !canDelete,
			className: canDelete ? 'text-error' : '',
			onclick: params.onDelete
		});
	}
	return items;
}
