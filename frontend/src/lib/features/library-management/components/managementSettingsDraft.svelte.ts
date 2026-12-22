/**
 * The Rules tab's settings state: one shared draft for Library Management
 * profiles, scripts, root assignments, retention, and EditionPreferences'
 * `manage_unconfirmed` toggle, plus exact backend-matched preset definitions
 * and drift classification.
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
import { getLibraryManagementSettingsQuery } from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
import { LibraryManagementQueryKeyFactory } from '$lib/features/library-management/queries/LibraryManagementQueryKeyFactory';
import { createUpdateLibraryManagementSettingsMutation } from '$lib/features/library-management/queries/LibraryManagementMutations.svelte';
import type {
	ArtworkManagementSettings,
	EnrichmentManagementSettings,
	GenreManagementSettings,
	LibraryManagementProfile,
	LibraryManagementProfileImportResponse,
	LibraryManagementRootAssignment,
	LibraryManagementRootOverrides,
	LibraryManagementSettings,
	LibraryManagementSettingsResponse,
	ManagementFieldMode,
	ManagementScriptSettings,
	MetadataManagementSettings,
	OrganizationManagementSettings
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

export type RulePresetId =
	'names_and_folders' | 'names_folders_and_missing_tags' | 'tag_files_only' | 'everything';

export type KnownPresetOrigin =
	RulePresetId | 'picard_style_organizer' | 'complete_library_organizer';

type RootAutomationMode = 'hands_off' | 'manual' | 'automatic';
export type DriftKind = 'harmless' | 'narrowing' | 'widening';

export interface RulePresetDefinition {
	id: RulePresetId;
	label: string;
	recommended?: boolean;
	description: string;
}

export const RULE_PRESETS: readonly RulePresetDefinition[] = [
	{
		id: 'names_and_folders',
		label: 'Names and folders',
		description: 'Moves and renames. Tags untouched.'
	},
	{
		id: 'names_folders_and_missing_tags',
		label: 'Names, folders and missing tags',
		recommended: true,
		description: 'Fills gaps, keeps your tags.'
	},
	{
		id: 'tag_files_only',
		label: 'Tag files only',
		description: 'Tags and art in place.'
	},
	{
		id: 'everything',
		label: 'Everything',
		description: 'Tags, art, lyrics, loudness, folders.'
	}
] as const;

export const PICARD_NAMING_SCRIPT_ID = '69202666-cb88-52b0-bac2-0afc62b1e909';
export const PICARD_MULTI_DISC_NAMING_SCRIPT_ID = '5b2bd6e2-4179-53bf-94aa-cfec47de8ab0';

export const DEFAULT_RELATIONSHIP_TYPES: MetadataManagementSettings['relationships']['types'] = [
	'composer',
	'lyricist',
	'conductor',
	'performer',
	'arranger',
	'remixer',
	'producer'
];

export const ALL_RELATIONSHIP_TYPES: MetadataManagementSettings['relationships']['types'] = [
	...DEFAULT_RELATIONSHIP_TYPES,
	'other'
];

export const DEFAULT_LOCAL_ARTWORK_PATTERNS: readonly string[] = [
	'cover.jpg',
	'cover.jpeg',
	'cover.png',
	'cover.webp',
	'folder.jpg',
	'folder.png',
	'front.jpg',
	'front.png'
];

export const COMPLETE_LOCAL_ARTWORK_PATTERNS: readonly string[] = [
	'*.jpg',
	'*.jpeg',
	'*.png',
	'*.webp',
	'*.gif',
	'*.pdf'
];

export const DEFAULT_SIDECAR_PATTERNS: readonly string[] = [
	'cover.jpg',
	'cover.jpeg',
	'cover.png',
	'cover.webp',
	'folder.jpg',
	'folder.jpeg',
	'folder.png',
	'front.jpg',
	'front.png',
	'back.jpg',
	'back.jpeg',
	'back.png',
	'back.webp',
	'booklet*.jpg',
	'booklet*.jpeg',
	'booklet*.png',
	'booklet*.webp',
	'medium*.jpg',
	'medium*.jpeg',
	'medium*.png',
	'medium*.webp',
	'*.cue',
	'*.log',
	'*.lrc',
	'*.ttml',
	'*.m3u',
	'*.m3u8',
	'*.pls'
];

export const DEFAULT_COMPATIBILITY: OrganizationManagementSettings['compatibility'] = {
	windows_compatible: true,
	replace_non_ascii: false,
	replace_spaces_with_underscores: false,
	separator_replacement: '_',
	maximum_component_length: 240,
	maximum_path_length: 4096,
	unicode_normalization: 'NFC',
	extension_case: 'preserve',
	windows_legacy_path_limit: false
};

const LEGACY_PRESET_LABELS: Record<string, string> = {
	picard_style_organizer: 'Picard-style Organizer',
	complete_library_organizer: 'Complete Library Organizer'
};

export function isRulePresetId(value: string | null | undefined): value is RulePresetId {
	return RULE_PRESETS.some((preset) => preset.id === value);
}

export function isKnownPresetOrigin(value: string | null | undefined): value is KnownPresetOrigin {
	return isRulePresetId(value) || Boolean(value && value in LEGACY_PRESET_LABELS);
}

export function presetLabelForOrigin(origin: string | null | undefined): string | null {
	if (!origin) return null;
	const modern = RULE_PRESETS.find((preset) => preset.id === origin);
	if (modern) return modern.label;
	return LEGACY_PRESET_LABELS[origin] ?? null;
}

export interface PresetAspectTemplate {
	rename_enabled: boolean;
	move_enabled: boolean;
	move_sidecars: boolean;
	metadata_enabled: boolean;
	tag_mode: 'fill_missing' | 'replace' | 'disabled';
	normalize_tags: boolean;
	relationships_enabled: boolean;
	relationship_types: MetadataManagementSettings['relationships']['types'];
	acoustid_mode: ManagementFieldMode;
	genres_enabled: boolean;
	genres_mode: GenreManagementSettings['mode'];
	genres_sources: GenreManagementSettings['sources'];
	lyrics_enabled: boolean;
	replaygain_enabled: boolean;
	replaygain_mode: EnrichmentManagementSettings['replaygain']['mode'];
	embedded_enabled: boolean;
	external_enabled: boolean;
	use_edition_cover: boolean;
	never_replace_with_smaller: boolean;
	local_file_patterns: readonly string[];
	unmatched_albums: LibraryManagementProfile['identity']['unmatched_albums'];
}

export const PRESET_TEMPLATES: Record<KnownPresetOrigin, PresetAspectTemplate> = {
	names_and_folders: {
		rename_enabled: true,
		move_enabled: true,
		move_sidecars: true,
		metadata_enabled: false,
		tag_mode: 'disabled',
		normalize_tags: false,
		relationships_enabled: true,
		relationship_types: DEFAULT_RELATIONSHIP_TYPES,
		acoustid_mode: 'disabled',
		genres_enabled: false,
		genres_mode: 'replace',
		genres_sources: ['musicbrainz', 'listenbrainz'],
		lyrics_enabled: false,
		replaygain_enabled: false,
		replaygain_mode: 'preserve',
		embedded_enabled: false,
		external_enabled: false,
		use_edition_cover: false,
		never_replace_with_smaller: true,
		local_file_patterns: DEFAULT_LOCAL_ARTWORK_PATTERNS,
		unmatched_albums: 'skip'
	},
	names_folders_and_missing_tags: {
		rename_enabled: true,
		move_enabled: true,
		move_sidecars: true,
		metadata_enabled: true,
		tag_mode: 'fill_missing',
		normalize_tags: false,
		relationships_enabled: true,
		relationship_types: ALL_RELATIONSHIP_TYPES,
		acoustid_mode: 'fill_missing',
		genres_enabled: true,
		genres_mode: 'fill_missing',
		genres_sources: ['musicbrainz', 'listenbrainz'],
		lyrics_enabled: false,
		replaygain_enabled: false,
		replaygain_mode: 'preserve',
		embedded_enabled: true,
		external_enabled: true,
		use_edition_cover: false,
		never_replace_with_smaller: true,
		local_file_patterns: DEFAULT_LOCAL_ARTWORK_PATTERNS,
		unmatched_albums: 'skip'
	},
	tag_files_only: {
		rename_enabled: false,
		move_enabled: false,
		move_sidecars: false,
		metadata_enabled: true,
		tag_mode: 'replace',
		normalize_tags: false,
		relationships_enabled: true,
		relationship_types: ALL_RELATIONSHIP_TYPES,
		acoustid_mode: 'fill_missing',
		genres_enabled: true,
		genres_mode: 'replace',
		genres_sources: ['musicbrainz', 'listenbrainz'],
		lyrics_enabled: false,
		replaygain_enabled: false,
		replaygain_mode: 'preserve',
		embedded_enabled: true,
		external_enabled: false,
		use_edition_cover: false,
		never_replace_with_smaller: true,
		local_file_patterns: DEFAULT_LOCAL_ARTWORK_PATTERNS,
		unmatched_albums: 'skip'
	},
	everything: {
		rename_enabled: true,
		move_enabled: true,
		move_sidecars: true,
		metadata_enabled: true,
		tag_mode: 'replace',
		normalize_tags: false,
		relationships_enabled: true,
		relationship_types: ALL_RELATIONSHIP_TYPES,
		acoustid_mode: 'fill_missing',
		genres_enabled: true,
		genres_mode: 'replace',
		genres_sources: ['musicbrainz', 'listenbrainz'],
		lyrics_enabled: true,
		replaygain_enabled: true,
		replaygain_mode: 'replace',
		embedded_enabled: true,
		external_enabled: true,
		use_edition_cover: true,
		never_replace_with_smaller: true,
		local_file_patterns: DEFAULT_LOCAL_ARTWORK_PATTERNS,
		unmatched_albums: 'skip'
	},
	picard_style_organizer: {
		rename_enabled: true,
		move_enabled: true,
		move_sidecars: true,
		metadata_enabled: true,
		tag_mode: 'replace',
		normalize_tags: false,
		relationships_enabled: true,
		relationship_types: ALL_RELATIONSHIP_TYPES,
		acoustid_mode: 'fill_missing',
		genres_enabled: true,
		genres_mode: 'replace',
		genres_sources: ['musicbrainz', 'listenbrainz'],
		lyrics_enabled: false,
		replaygain_enabled: false,
		replaygain_mode: 'preserve',
		embedded_enabled: true,
		external_enabled: true,
		use_edition_cover: false,
		never_replace_with_smaller: true,
		local_file_patterns: DEFAULT_LOCAL_ARTWORK_PATTERNS,
		unmatched_albums: 'skip'
	},
	complete_library_organizer: {
		rename_enabled: true,
		move_enabled: true,
		move_sidecars: true,
		metadata_enabled: true,
		tag_mode: 'replace',
		normalize_tags: false,
		relationships_enabled: true,
		relationship_types: ALL_RELATIONSHIP_TYPES,
		acoustid_mode: 'fill_missing',
		genres_enabled: true,
		genres_mode: 'replace',
		genres_sources: ['musicbrainz', 'listenbrainz'],
		lyrics_enabled: true,
		replaygain_enabled: true,
		replaygain_mode: 'replace',
		embedded_enabled: true,
		external_enabled: true,
		use_edition_cover: false,
		never_replace_with_smaller: true,
		local_file_patterns: COMPLETE_LOCAL_ARTWORK_PATTERNS,
		unmatched_albums: 'skip'
	}
};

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

/**
 * Apply a preset template onto a profile while preserving its `id`, `name`,
 * and `preset_origin`, resetting both top-level aspects and Customize-sheet fields
 * back to the preset's exact backend defaults.
 */
export function applyPresetToProfile(
	profile: LibraryManagementProfile,
	origin: KnownPresetOrigin,
	namingScripts: ManagementScriptSettings[] = []
): void {
	const tpl = PRESET_TEMPLATES[origin];
	profile.organization.rename_enabled = tpl.rename_enabled;
	profile.organization.move_enabled = tpl.move_enabled;
	profile.organization.move_sidecars = tpl.move_sidecars;
	profile.organization.path_rules = [];
	profile.organization.compatibility = { ...DEFAULT_COMPATIBILITY };
	profile.organization.sidecar_patterns = [...DEFAULT_SIDECAR_PATTERNS];
	if (namingScripts.some((script) => script.id === PICARD_NAMING_SCRIPT_ID)) {
		profile.organization.naming_script_id = PICARD_NAMING_SCRIPT_ID;
	}
	if (namingScripts.some((script) => script.id === PICARD_MULTI_DISC_NAMING_SCRIPT_ID)) {
		profile.organization.multi_disc_naming_script_id = PICARD_MULTI_DISC_NAMING_SCRIPT_ID;
	}

	profile.metadata.enabled = tpl.metadata_enabled;
	profile.metadata.normalize_tags = tpl.normalize_tags;
	profile.metadata.scrub_unmanaged_tags = false;
	profile.metadata.preserve_embedded_art_during_scrub = true;
	profile.metadata.preserve_fields = [];
	profile.metadata.tagging_script_ids = [];
	profile.metadata.artist_credits = {
		standardization: 'credited',
		translate_names: false,
		preferred_locales: []
	};
	profile.metadata.relationships.enabled = tpl.relationships_enabled;
	profile.metadata.relationships.types = [...tpl.relationship_types];
	profile.metadata.fields = profile.metadata.fields.map((field) => ({
		...field,
		mode: field.field.startsWith('acoustid_') ? tpl.acoustid_mode : tpl.tag_mode,
		clear_when_canonical_missing: false
	}));

	profile.genres.enabled = tpl.genres_enabled;
	profile.genres.mode = tpl.genres_mode;
	profile.genres.sources = [...tpl.genres_sources];
	profile.genres.maximum_count = 5;
	profile.genres.musicbrainz_minimum_count = 1;
	profile.genres.listenbrainz_minimum_count = 1;
	profile.genres.listenbrainz_curated_only = true;
	profile.genres.canonicalize = true;
	profile.genres.collapse_subgenres = false;
	profile.genres.casing = 'vocabulary';
	profile.genres.allowlist = [];
	profile.genres.denylist = [];
	profile.genres.aliases = [];
	profile.genres.preferred_casing = [];
	profile.genres.write_primary_only_for_constrained_formats = false;

	profile.enrichment.lyrics.enabled = tpl.lyrics_enabled;
	profile.enrichment.lyrics.write_plain = true;
	profile.enrichment.lyrics.write_synced = true;
	profile.enrichment.lyrics.preserve_existing = false;
	profile.enrichment.lyrics.required = false;

	profile.enrichment.replaygain.enabled = tpl.replaygain_enabled;
	profile.enrichment.replaygain.mode = tpl.replaygain_mode;
	profile.enrichment.replaygain.album_aware = true;
	profile.enrichment.replaygain.required = false;

	profile.artwork.embedded_enabled = tpl.embedded_enabled;
	profile.artwork.external_enabled = tpl.external_enabled;
	profile.artwork.use_edition_cover = tpl.use_edition_cover;
	profile.artwork.never_replace_with_smaller = tpl.never_replace_with_smaller;
	profile.artwork.embedded_maximum_size = 1200;
	profile.artwork.embedded_format = 'jpeg';
	profile.artwork.external_maximum_size = 0;
	profile.artwork.external_format = 'original';
	profile.artwork.local_file_patterns = [...tpl.local_file_patterns];

	profile.identity.automatic_edition_acceptance_enabled = false;
	profile.identity.unmatched_albums = tpl.unmatched_albums;
	profile.notification.refresh_external_servers = false;
}

function sameStringList(a: readonly string[], b: readonly string[]): boolean {
	if (a.length !== b.length) return false;
	return a.every((value, index) => value === b[index]);
}

function sameStringSet(a: readonly string[], b: readonly string[]): boolean {
	if (a.length !== b.length) return false;
	const sortedA = [...a].sort();
	const sortedB = [...b].sort();
	return sortedA.every((value, index) => value === sortedB[index]);
}

function countDiffsAgainstTemplate(
	profile: LibraryManagementProfile,
	tpl: PresetAspectTemplate,
	namingScripts: ManagementScriptSettings[] = []
): number {
	let diffs = 0;
	if (profile.organization.rename_enabled !== tpl.rename_enabled) diffs += 1;
	if (profile.organization.move_enabled !== tpl.move_enabled) diffs += 1;
	if (profile.organization.move_sidecars !== tpl.move_sidecars) diffs += 1;
	if ((profile.organization.path_rules ?? []).length > 0) diffs += 1;
	if (
		profile.organization.compatibility.windows_compatible !==
			DEFAULT_COMPATIBILITY.windows_compatible ||
		profile.organization.compatibility.replace_non_ascii !==
			DEFAULT_COMPATIBILITY.replace_non_ascii ||
		profile.organization.compatibility.replace_spaces_with_underscores !==
			DEFAULT_COMPATIBILITY.replace_spaces_with_underscores ||
		profile.organization.compatibility.separator_replacement !==
			DEFAULT_COMPATIBILITY.separator_replacement ||
		profile.organization.compatibility.maximum_component_length !==
			DEFAULT_COMPATIBILITY.maximum_component_length ||
		profile.organization.compatibility.maximum_path_length !==
			DEFAULT_COMPATIBILITY.maximum_path_length ||
		profile.organization.compatibility.unicode_normalization !==
			DEFAULT_COMPATIBILITY.unicode_normalization ||
		profile.organization.compatibility.extension_case !== DEFAULT_COMPATIBILITY.extension_case ||
		profile.organization.compatibility.windows_legacy_path_limit !==
			DEFAULT_COMPATIBILITY.windows_legacy_path_limit
	) {
		diffs += 1;
	}
	if (!sameStringList(profile.organization.sidecar_patterns, DEFAULT_SIDECAR_PATTERNS)) {
		diffs += 1;
	}
	if (
		namingScripts.some((script) => script.id === PICARD_NAMING_SCRIPT_ID) &&
		profile.organization.naming_script_id !== PICARD_NAMING_SCRIPT_ID
	) {
		diffs += 1;
	}
	if (
		namingScripts.some((script) => script.id === PICARD_MULTI_DISC_NAMING_SCRIPT_ID) &&
		profile.organization.multi_disc_naming_script_id !== PICARD_MULTI_DISC_NAMING_SCRIPT_ID
	) {
		diffs += 1;
	}

	if (profile.metadata.enabled !== tpl.metadata_enabled) {
		diffs += 1;
	} else {
		const nonAcoustFieldsDiffer = profile.metadata.fields.some(
			(field) =>
				!field.field.startsWith('acoustid_') &&
				(field.mode !== tpl.tag_mode || field.clear_when_canonical_missing)
		);
		if (nonAcoustFieldsDiffer) diffs += 1;
		const acoustFieldsDiffer = profile.metadata.fields.some(
			(field) =>
				field.field.startsWith('acoustid_') &&
				(field.mode !== tpl.acoustid_mode || field.clear_when_canonical_missing)
		);
		if (acoustFieldsDiffer) diffs += 1;
	}
	if (Boolean(profile.metadata.normalize_tags) !== tpl.normalize_tags) diffs += 1;
	if (
		profile.metadata.relationships.enabled !== tpl.relationships_enabled ||
		!sameStringSet(profile.metadata.relationships.types, tpl.relationship_types)
	) {
		diffs += 1;
	}
	if (
		profile.metadata.scrub_unmanaged_tags ||
		!profile.metadata.preserve_embedded_art_during_scrub ||
		profile.metadata.preserve_fields.length > 0 ||
		profile.metadata.tagging_script_ids.length > 0
	) {
		diffs += 1;
	}
	if (
		profile.metadata.artist_credits.standardization !== 'credited' ||
		profile.metadata.artist_credits.translate_names ||
		profile.metadata.artist_credits.preferred_locales.length > 0
	) {
		diffs += 1;
	}

	if (profile.genres.enabled !== tpl.genres_enabled) {
		diffs += 1;
	} else if (profile.genres.enabled && profile.genres.mode !== tpl.genres_mode) {
		diffs += 1;
	}
	if (
		!sameStringList(profile.genres.sources, tpl.genres_sources) ||
		profile.genres.maximum_count !== 5 ||
		profile.genres.musicbrainz_minimum_count !== 1 ||
		profile.genres.listenbrainz_minimum_count !== 1 ||
		!profile.genres.listenbrainz_curated_only ||
		!profile.genres.canonicalize ||
		Boolean(profile.genres.collapse_subgenres) ||
		(profile.genres.casing ?? 'vocabulary') !== 'vocabulary' ||
		profile.genres.allowlist.length > 0 ||
		profile.genres.denylist.length > 0 ||
		profile.genres.aliases.length > 0 ||
		profile.genres.preferred_casing.length > 0 ||
		profile.genres.write_primary_only_for_constrained_formats
	) {
		diffs += 1;
	}

	if (
		profile.enrichment.lyrics.enabled !== tpl.lyrics_enabled ||
		!profile.enrichment.lyrics.write_plain ||
		!profile.enrichment.lyrics.write_synced ||
		profile.enrichment.lyrics.preserve_existing ||
		profile.enrichment.lyrics.required
	) {
		diffs += 1;
	}
	if (
		profile.enrichment.replaygain.enabled !== tpl.replaygain_enabled ||
		(profile.enrichment.replaygain.enabled &&
			profile.enrichment.replaygain.mode !== tpl.replaygain_mode) ||
		!profile.enrichment.replaygain.album_aware ||
		profile.enrichment.replaygain.required
	) {
		diffs += 1;
	}

	if (profile.artwork.embedded_enabled !== tpl.embedded_enabled) diffs += 1;
	if (profile.artwork.external_enabled !== tpl.external_enabled) diffs += 1;
	if (Boolean(profile.artwork.use_edition_cover) !== tpl.use_edition_cover) diffs += 1;
	if (
		profile.artwork.never_replace_with_smaller !== tpl.never_replace_with_smaller ||
		profile.artwork.embedded_maximum_size !== 1200 ||
		profile.artwork.embedded_format !== 'jpeg' ||
		profile.artwork.external_maximum_size !== 0 ||
		profile.artwork.external_format !== 'original' ||
		!sameStringList(profile.artwork.local_file_patterns, tpl.local_file_patterns)
	) {
		diffs += 1;
	}

	if ((profile.identity.unmatched_albums ?? 'skip') !== tpl.unmatched_albums) diffs += 1;
	if (profile.identity.automatic_edition_acceptance_enabled) diffs += 1;
	if (profile.notification.refresh_external_servers) diffs += 1;
	return diffs;
}

export interface PresetMatchSummary {
	selectedPreset: RulePresetId | null;
	baseOrigin: KnownPresetOrigin;
	baseLabel: string;
	changeCount: number;
	isLegacy: boolean;
}

/**
 * Determine which preset matches a profile (exact match or closest base + diff count)
 * so the reserved status line never reports phantom diffs on saved presets.
 */
export function describePresetMatch(
	profile: LibraryManagementProfile,
	namingScripts: ManagementScriptSettings[] = []
): PresetMatchSummary {
	if (isKnownPresetOrigin(profile.preset_origin)) {
		const origin = profile.preset_origin;
		const changeCount = countDiffsAgainstTemplate(profile, PRESET_TEMPLATES[origin], namingScripts);
		return {
			selectedPreset: changeCount === 0 && isRulePresetId(origin) ? origin : null,
			baseOrigin: origin,
			baseLabel: presetLabelForOrigin(origin) ?? profile.name,
			changeCount,
			isLegacy: !isRulePresetId(origin)
		};
	}

	let best: { origin: RulePresetId; count: number } = {
		origin: 'names_folders_and_missing_tags',
		count: Number.POSITIVE_INFINITY
	};
	for (const preset of RULE_PRESETS) {
		const count = countDiffsAgainstTemplate(profile, PRESET_TEMPLATES[preset.id], namingScripts);
		if (count < best.count) {
			best = { origin: preset.id, count };
		}
	}
	return {
		selectedPreset: best.count === 0 ? best.origin : null,
		baseOrigin: best.origin,
		baseLabel: presetLabelForOrigin(best.origin) ?? 'Names, folders and missing tags',
		changeCount: best.count,
		isLegacy: false
	};
}

/**
 * Hydrate all optional/defaulted fields that Rust omits via `skip_serializing_if`
 * so `section.saved` and `section.draft` always have identical key shapes.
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

function hydrateAssignment(
	assignment: LibraryManagementRootAssignment
): LibraryManagementRootAssignment {
	return {
		...assignment,
		activation_confirmed_by: assignment.activation_confirmed_by ?? null
	};
}

function settingsPayload(response: LibraryManagementSettingsResponse): LibraryManagementSettings {
	const value = structuredClone(response);
	const {
		settings_revision: _revision,
		managed_fields: _fields,
		recycle_bin_warning: _warning,
		settings_unreadable: _unreadable,
		organize_job_id: _organizeJobId,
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
function applyRootAutomationMode(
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

/** A folder's automatic triggers, kept while automatic organizing is off within one edit. */
export type AutomaticTriggers = Pick<
	LibraryManagementRootAssignment,
	| 'automatic_acquisitions'
	| 'automatic_drop_imports'
	| 'automatic_scan_discovered'
	| 'automatic_custom_editions'
>;

function triggersOf(assignment: LibraryManagementRootAssignment): AutomaticTriggers | null {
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

// ---------------------------------------------------------------------------
// Exact mirror of server/library/src/management/settings/impact.rs
// ---------------------------------------------------------------------------

function combineDrift(a: DriftKind, b: DriftKind): DriftKind {
	if (a === 'widening' || b === 'widening') return 'widening';
	if (a === 'narrowing' || b === 'narrowing') return 'narrowing';
	return 'harmless';
}

function boolDisableNarrows(oldVal: boolean, newVal: boolean): DriftKind {
	if (oldVal === newVal) return 'harmless';
	return oldVal && !newVal ? 'narrowing' : 'widening';
}

function boolEnableNarrows(oldVal: boolean, newVal: boolean): DriftKind {
	if (oldVal === newVal) return 'harmless';
	return !oldVal && newVal ? 'narrowing' : 'widening';
}

function eqOrWidening(oldVal: unknown, newVal: unknown): DriftKind {
	return JSON.stringify(oldVal) === JSON.stringify(newVal) ? 'harmless' : 'widening';
}

function orderedSubsetDrift<T>(oldArr: readonly T[], newArr: readonly T[]): DriftKind {
	if (JSON.stringify(oldArr) === JSON.stringify(newArr)) return 'harmless';
	const oldJson = oldArr.map((item) => JSON.stringify(item));
	const newJson = newArr.map((item) => JSON.stringify(item));
	const kept = oldJson.filter((value) => newJson.includes(value));
	const isSubset =
		newJson.length === kept.length && newJson.every((value, idx) => value === kept[idx]);
	return isSubset ? 'narrowing' : 'widening';
}

function fieldModeRank(mode: ManagementFieldMode): number {
	switch (mode) {
		case 'disabled':
		case 'preserve':
			return 0;
		case 'fill_missing':
			return 1;
		case 'merge':
			return 2;
		case 'replace':
			return 3;
	}
}

function genreModeRank(mode: GenreManagementSettings['mode']): number {
	switch (mode) {
		case 'fill_missing':
			return 0;
		case 'merge':
			return 1;
		case 'replace':
			return 2;
	}
}

function replayGainModeRank(mode: EnrichmentManagementSettings['replaygain']['mode']): number {
	switch (mode) {
		case 'preserve':
			return 0;
		case 'fill_missing':
			return 1;
		case 'replace':
			return 2;
	}
}

function pinProfile(
	settings: LibraryManagementSettings,
	assignment: LibraryManagementRootAssignment
): LibraryManagementProfile | null {
	const profileId = assignment.profile_id ?? settings.default_profile_id;
	const found = settings.profiles.find((profile) => profile.id === profileId);
	if (!found) return null;
	const profile = structuredClone($state.snapshot(found) as LibraryManagementProfile);
	const overrides = assignment.overrides;
	if (!overrides) return profile;
	if (overrides.metadata_enabled !== null) profile.metadata.enabled = overrides.metadata_enabled;
	if (overrides.genres_enabled !== null) profile.genres.enabled = overrides.genres_enabled;
	if (overrides.embedded_artwork_enabled !== null) {
		profile.artwork.embedded_enabled = overrides.embedded_artwork_enabled;
	}
	if (overrides.external_artwork_enabled !== null) {
		profile.artwork.external_enabled = overrides.external_artwork_enabled;
	}
	if (overrides.rename_enabled !== null) {
		profile.organization.rename_enabled = overrides.rename_enabled;
	}
	if (overrides.move_enabled !== null) profile.organization.move_enabled = overrides.move_enabled;
	if (overrides.move_sidecars !== null) {
		profile.organization.move_sidecars = overrides.move_sidecars;
	}
	if (overrides.naming_script_id !== null) {
		profile.organization.naming_script_id = overrides.naming_script_id;
	}
	if (overrides.multi_disc_naming_mode === 'standard') {
		profile.organization.multi_disc_naming_script_id = null;
	} else if (overrides.multi_disc_naming_mode === 'script') {
		profile.organization.multi_disc_naming_script_id = overrides.multi_disc_naming_script_id;
	}
	return profile;
}

function classifyMetadataDrift(
	oldMeta: MetadataManagementSettings,
	newMeta: MetadataManagementSettings
): DriftKind {
	let drift: DriftKind = 'harmless';
	drift = combineDrift(drift, boolDisableNarrows(oldMeta.enabled, newMeta.enabled));
	drift = combineDrift(
		drift,
		boolDisableNarrows(oldMeta.scrub_unmanaged_tags, newMeta.scrub_unmanaged_tags)
	);
	drift = combineDrift(
		drift,
		boolEnableNarrows(
			oldMeta.preserve_embedded_art_during_scrub,
			newMeta.preserve_embedded_art_during_scrub
		)
	);
	drift = combineDrift(
		drift,
		boolDisableNarrows(Boolean(oldMeta.normalize_tags), Boolean(newMeta.normalize_tags))
	);
	drift = combineDrift(drift, eqOrWidening(oldMeta.tagging_script_ids, newMeta.tagging_script_ids));
	drift = combineDrift(
		drift,
		eqOrWidening(oldMeta.artist_credits.standardization, newMeta.artist_credits.standardization)
	);
	drift = combineDrift(
		drift,
		eqOrWidening(oldMeta.artist_credits.translate_names, newMeta.artist_credits.translate_names)
	);
	drift = combineDrift(
		drift,
		eqOrWidening(oldMeta.artist_credits.preferred_locales, newMeta.artist_credits.preferred_locales)
	);
	drift = combineDrift(
		drift,
		boolDisableNarrows(oldMeta.relationships.enabled, newMeta.relationships.enabled)
	);
	drift = combineDrift(
		drift,
		orderedSubsetDrift(oldMeta.relationships.types, newMeta.relationships.types)
	);

	const oldPreserved = new Set(oldMeta.preserve_fields);
	const newPreserved = new Set(newMeta.preserve_fields);
	const samePreserved =
		oldPreserved.size === newPreserved.size &&
		[...oldPreserved].every((item) => newPreserved.has(item));
	if (!samePreserved) {
		const isSuperset = [...oldPreserved].every((item) => newPreserved.has(item));
		drift = combineDrift(drift, isSuperset ? 'narrowing' : 'widening');
	}

	const oldMap = new Map(oldMeta.fields.map((f) => [f.field, f]));
	const newMap = new Map(newMeta.fields.map((f) => [f.field, f]));
	const allNames = new Set([...oldMap.keys(), ...newMap.keys()]);
	for (const name of allNames) {
		const o = oldMap.get(name);
		const n = newMap.get(name);
		const oldRank = fieldModeRank(o?.mode ?? 'disabled');
		const newRank = fieldModeRank(n?.mode ?? 'disabled');
		if (newRank !== oldRank) {
			drift = combineDrift(drift, newRank < oldRank ? 'narrowing' : 'widening');
		}
		drift = combineDrift(
			drift,
			boolDisableNarrows(
				Boolean(o?.clear_when_canonical_missing),
				Boolean(n?.clear_when_canonical_missing)
			)
		);
	}
	return drift;
}

function classifyGenresDrift(
	oldGenres: GenreManagementSettings,
	newGenres: GenreManagementSettings
): DriftKind {
	let drift: DriftKind = 'harmless';
	drift = combineDrift(drift, boolDisableNarrows(oldGenres.enabled, newGenres.enabled));
	const oldRank = genreModeRank(oldGenres.mode);
	const newRank = genreModeRank(newGenres.mode);
	if (newRank !== oldRank) {
		drift = combineDrift(drift, newRank < oldRank ? 'narrowing' : 'widening');
	}
	drift = combineDrift(drift, orderedSubsetDrift(oldGenres.sources, newGenres.sources));
	if (newGenres.maximum_count !== oldGenres.maximum_count) {
		drift = combineDrift(
			drift,
			newGenres.maximum_count < oldGenres.maximum_count ? 'narrowing' : 'widening'
		);
	}
	if (newGenres.musicbrainz_minimum_count !== oldGenres.musicbrainz_minimum_count) {
		drift = combineDrift(
			drift,
			newGenres.musicbrainz_minimum_count > oldGenres.musicbrainz_minimum_count
				? 'narrowing'
				: 'widening'
		);
	}
	if (newGenres.listenbrainz_minimum_count !== oldGenres.listenbrainz_minimum_count) {
		drift = combineDrift(
			drift,
			newGenres.listenbrainz_minimum_count > oldGenres.listenbrainz_minimum_count
				? 'narrowing'
				: 'widening'
		);
	}
	drift = combineDrift(
		drift,
		boolEnableNarrows(oldGenres.listenbrainz_curated_only, newGenres.listenbrainz_curated_only)
	);
	drift = combineDrift(drift, eqOrWidening(oldGenres.canonicalize, newGenres.canonicalize));
	drift = combineDrift(
		drift,
		boolDisableNarrows(Boolean(oldGenres.collapse_subgenres), Boolean(newGenres.collapse_subgenres))
	);
	drift = combineDrift(
		drift,
		eqOrWidening(oldGenres.casing ?? 'vocabulary', newGenres.casing ?? 'vocabulary')
	);
	drift = combineDrift(drift, eqOrWidening(oldGenres.allowlist, newGenres.allowlist));
	drift = combineDrift(drift, eqOrWidening(oldGenres.denylist, newGenres.denylist));
	drift = combineDrift(drift, eqOrWidening(oldGenres.aliases, newGenres.aliases));
	drift = combineDrift(drift, eqOrWidening(oldGenres.preferred_casing, newGenres.preferred_casing));
	drift = combineDrift(
		drift,
		boolEnableNarrows(
			oldGenres.write_primary_only_for_constrained_formats,
			newGenres.write_primary_only_for_constrained_formats
		)
	);
	return drift;
}

function classifyArtworkDrift(
	oldArt: ArtworkManagementSettings,
	newArt: ArtworkManagementSettings
): DriftKind {
	let drift: DriftKind = 'harmless';
	drift = combineDrift(drift, boolDisableNarrows(oldArt.embedded_enabled, newArt.embedded_enabled));
	drift = combineDrift(drift, boolDisableNarrows(oldArt.external_enabled, newArt.external_enabled));
	drift = combineDrift(drift, eqOrWidening(oldArt.local_file_patterns, newArt.local_file_patterns));
	drift = combineDrift(
		drift,
		eqOrWidening(oldArt.embedded_maximum_size, newArt.embedded_maximum_size)
	);
	drift = combineDrift(drift, eqOrWidening(oldArt.embedded_format, newArt.embedded_format));
	drift = combineDrift(
		drift,
		eqOrWidening(oldArt.external_maximum_size, newArt.external_maximum_size)
	);
	drift = combineDrift(drift, eqOrWidening(oldArt.external_format, newArt.external_format));
	drift = combineDrift(
		drift,
		boolEnableNarrows(oldArt.never_replace_with_smaller, newArt.never_replace_with_smaller)
	);
	drift = combineDrift(
		drift,
		boolDisableNarrows(Boolean(oldArt.use_edition_cover), Boolean(newArt.use_edition_cover))
	);
	return drift;
}

function classifyOrganizationDrift(
	oldOrg: OrganizationManagementSettings,
	newOrg: OrganizationManagementSettings
): DriftKind {
	let drift: DriftKind = 'harmless';
	drift = combineDrift(drift, boolDisableNarrows(oldOrg.rename_enabled, newOrg.rename_enabled));
	drift = combineDrift(drift, boolDisableNarrows(oldOrg.move_enabled, newOrg.move_enabled));
	drift = combineDrift(drift, eqOrWidening(oldOrg.naming_script_id, newOrg.naming_script_id));
	drift = combineDrift(
		drift,
		eqOrWidening(oldOrg.multi_disc_naming_script_id, newOrg.multi_disc_naming_script_id)
	);
	drift = combineDrift(drift, eqOrWidening(oldOrg.path_rules ?? [], newOrg.path_rules ?? []));
	drift = combineDrift(drift, eqOrWidening(oldOrg.compatibility, newOrg.compatibility));
	drift = combineDrift(drift, boolDisableNarrows(oldOrg.move_sidecars, newOrg.move_sidecars));
	drift = combineDrift(drift, orderedSubsetDrift(oldOrg.sidecar_patterns, newOrg.sidecar_patterns));
	return drift;
}

function classifyEnrichmentDrift(
	oldEnr: EnrichmentManagementSettings,
	newEnr: EnrichmentManagementSettings
): DriftKind {
	let drift: DriftKind = 'harmless';
	drift = combineDrift(drift, boolDisableNarrows(oldEnr.lyrics.enabled, newEnr.lyrics.enabled));
	drift = combineDrift(
		drift,
		boolDisableNarrows(oldEnr.lyrics.write_plain, newEnr.lyrics.write_plain)
	);
	drift = combineDrift(
		drift,
		boolDisableNarrows(oldEnr.lyrics.write_synced, newEnr.lyrics.write_synced)
	);
	drift = combineDrift(
		drift,
		boolEnableNarrows(oldEnr.lyrics.preserve_existing, newEnr.lyrics.preserve_existing)
	);
	drift = combineDrift(drift, eqOrWidening(oldEnr.lyrics.required, newEnr.lyrics.required));
	drift = combineDrift(
		drift,
		boolDisableNarrows(oldEnr.replaygain.enabled, newEnr.replaygain.enabled)
	);
	const oldRank = replayGainModeRank(oldEnr.replaygain.mode);
	const newRank = replayGainModeRank(newEnr.replaygain.mode);
	if (newRank !== oldRank) {
		drift = combineDrift(drift, newRank < oldRank ? 'narrowing' : 'widening');
	}
	drift = combineDrift(
		drift,
		eqOrWidening(oldEnr.replaygain.album_aware, newEnr.replaygain.album_aware)
	);
	drift = combineDrift(drift, eqOrWidening(oldEnr.replaygain.required, newEnr.replaygain.required));
	return drift;
}

function classifyIdentityDrift(
	oldId: LibraryManagementProfile['identity'],
	newId: LibraryManagementProfile['identity']
): DriftKind {
	let drift = boolDisableNarrows(
		oldId.automatic_edition_acceptance_enabled,
		newId.automatic_edition_acceptance_enabled
	);
	const oldUnmatched = oldId.unmatched_albums ?? 'skip';
	const newUnmatched = newId.unmatched_albums ?? 'skip';
	if (oldUnmatched !== newUnmatched) {
		drift = combineDrift(drift, newUnmatched === 'skip' ? 'narrowing' : 'widening');
	}
	return drift;
}

export function classifyAssignmentDrift(
	oldSettings: LibraryManagementSettings,
	oldAssignment: LibraryManagementRootAssignment | undefined,
	newSettings: LibraryManagementSettings,
	newAssignment: LibraryManagementRootAssignment | undefined
): DriftKind {
	const oldActive = Boolean(oldAssignment && writesAutomatically(oldAssignment));
	const newActive = Boolean(newAssignment && writesAutomatically(newAssignment));
	if (!oldActive && newActive) return 'widening';
	if (oldActive && !newActive) return 'narrowing';
	if (!oldActive && !newActive) return 'harmless';
	if (!oldAssignment || !newAssignment) return 'harmless';

	const oldCustom =
		oldAssignment.enabled &&
		oldAssignment.automatic_scan_discovered &&
		oldAssignment.automatic_custom_editions;
	const newCustom =
		newAssignment.enabled &&
		newAssignment.automatic_scan_discovered &&
		newAssignment.automatic_custom_editions;
	let drift = boolDisableNarrows(oldCustom, newCustom);

	const removedTrigger =
		(oldAssignment.automatic_acquisitions && !newAssignment.automatic_acquisitions) ||
		(oldAssignment.automatic_drop_imports && !newAssignment.automatic_drop_imports) ||
		(oldAssignment.automatic_scan_discovered && !newAssignment.automatic_scan_discovered);
	if (removedTrigger) drift = combineDrift(drift, 'narrowing');

	const oldProfile = pinProfile(oldSettings, oldAssignment);
	const newProfile = pinProfile(newSettings, newAssignment);
	if (!oldProfile || !newProfile) return 'widening';

	drift = combineDrift(drift, classifyMetadataDrift(oldProfile.metadata, newProfile.metadata));
	drift = combineDrift(drift, classifyGenresDrift(oldProfile.genres, newProfile.genres));
	drift = combineDrift(drift, classifyArtworkDrift(oldProfile.artwork, newProfile.artwork));
	drift = combineDrift(
		drift,
		classifyOrganizationDrift(oldProfile.organization, newProfile.organization)
	);
	drift = combineDrift(
		drift,
		classifyEnrichmentDrift(oldProfile.enrichment, newProfile.enrichment)
	);
	drift = combineDrift(drift, classifyIdentityDrift(oldProfile.identity, newProfile.identity));

	// Naming script name or content changes widen write scope (matches Rust revision.rs).
	const scriptFingerprint = (scripts: ManagementScriptSettings[], id: string | null) => {
		if (!id) return null;
		const script = scripts.find((item) => item.id === id);
		return script ? JSON.stringify({ name: script.name, source: script.source }) : null;
	};
	if (
		scriptFingerprint(oldSettings.naming_scripts, oldProfile.organization.naming_script_id) !==
			scriptFingerprint(newSettings.naming_scripts, newProfile.organization.naming_script_id) ||
		scriptFingerprint(
			oldSettings.naming_scripts,
			oldProfile.organization.multi_disc_naming_script_id
		) !==
			scriptFingerprint(
				newSettings.naming_scripts,
				newProfile.organization.multi_disc_naming_script_id
			)
	) {
		drift = combineDrift(drift, 'widening');
	}

	// Pinned tagging script name or content changes widen write scope.
	const oldTagFingerprints = oldProfile.metadata.tagging_script_ids.map((id) =>
		scriptFingerprint(oldSettings.tagging_scripts, id)
	);
	const newTagFingerprints = newProfile.metadata.tagging_script_ids.map((id) =>
		scriptFingerprint(newSettings.tagging_scripts, id)
	);
	if (JSON.stringify(oldTagFingerprints) !== JSON.stringify(newTagFingerprints)) {
		drift = combineDrift(drift, 'widening');
	}

	return drift;
}

/**
 * Root ids whose draft changes widen automatic file-writing scope and need Sample Check.
 * With `knownRootIds`, an assignment for a folder the library no longer has is left out:
 * a save drops it, and no Sample Check can run for a missing folder.
 */
export function widenedAutomaticRootIds(
	saved: LibraryManagementSettings | undefined,
	draft: LibraryManagementSettings | undefined,
	knownRootIds?: readonly string[]
): string[] {
	if (!saved || !draft) return [];
	const rootIds: string[] = [];
	for (const assignment of [...saved.root_assignments, ...draft.root_assignments]) {
		if (!rootIds.includes(assignment.root_id)) rootIds.push(assignment.root_id);
	}
	const widened: string[] = [];
	for (const rootId of rootIds) {
		if (knownRootIds && !knownRootIds.includes(rootId)) continue;
		const oldAssignment = saved.root_assignments.find(
			(assignment) => assignment.root_id === rootId
		);
		const newAssignment = draft.root_assignments.find(
			(assignment) => assignment.root_id === rootId
		);
		if (!newAssignment || !writesAutomatically(newAssignment)) continue;
		if (classifyAssignmentDrift(saved, oldAssignment, draft, newAssignment) === 'widening') {
			widened.push(rootId);
		}
	}
	return widened;
}

function compareById(a: { id: string }, b: { id: string }): number {
	return a.id < b.id ? -1 : a.id > b.id ? 1 : 0;
}

function upsertProfile(
	current: LibraryManagementProfile[],
	profile: LibraryManagementProfile
): LibraryManagementProfile[] {
	const saved = structuredClone(profile);
	const next = current.some((value) => value.id === saved.id)
		? current.map((value) => (value.id === saved.id ? saved : value))
		: [...current, saved];
	return next.sort(compareById);
}

function upsertScripts(
	current: ManagementScriptSettings[],
	created: ManagementScriptSettings[]
): ManagementScriptSettings[] {
	const createdIds = created.map((script) => script.id);
	return [
		...current.filter((script) => !createdIds.includes(script.id)),
		...structuredClone(created)
	].sort(compareById);
}

function findAssignment(
	settings: LibraryManagementSettings | undefined,
	rootId: string
): LibraryManagementRootAssignment {
	return (
		settings?.root_assignments.find((assignment) => assignment.root_id === rootId) ??
		emptyAssignment(rootId)
	);
}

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
	const widenedRootIds = $derived(
		widenedAutomaticRootIds(section.saved, section.draft, knownRootIds?.())
	);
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

	// What automatic organizing looked like before it was turned off in this
	// edit: each folder's triggers, which folders were automatic when it was
	// turned off everywhere, and which were automatic when they stopped being
	// organized. Turning it back on puts that back. A save while off still
	// sends no triggers; a new saved revision or a discard forgets it all.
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

	/** Turns a folder's automatic organizing on or off, keeping its triggers in this edit. */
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

	/**
	 * Turns automatic organizing off for every organized folder, or back on for
	 * the folders that had it when it was turned off (every organized folder
	 * when none of those is still organized).
	 */
	function setAutomaticForRoots(managedRootIds: string[], on: boolean): void {
		const draft = section.draft;
		if (!draft) return;
		if (!on) {
			const active = managedRootIds.filter((id) => writesAutomatically(findAssignment(draft, id)));
			// A folder left alone while automatic joins this list, so organizing it
			// again leaves it organized only when asked, as automatic is now off.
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

	/**
	 * Lets DroppedNeedle organize a folder when asked, or leaves it alone. A
	 * folder that was automatic when it was left alone in this edit comes back
	 * automatic, with its triggers.
	 */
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

	/** The roots that use a profile, by name or through the library default. */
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

	/** Mutate only `manage_unconfirmed` on the loaded EditionPreferences so other fields stay intact. */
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
		/** The revision the draft was loaded from; every write sends it. */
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
		/** The profile the copy row starts from: the last choice, else the default. */
		get copySourceProfileId() {
			return profiles.some((profile) => profile.id === copyChoice)
				? copyChoice
				: (section.draft?.default_profile_id ?? '');
		},
		set copySourceProfileId(id: string) {
			copyChoice = id;
		},

		/** A copy of the draft to send, or null before it loads. */
		snapshot(): LibraryManagementSettings | null {
			return section.draft ? ($state.snapshot(section.draft) as LibraryManagementSettings) : null;
		},
		replaceDraft,
		discardAll,
		saveEditionPreference,
		createCustomProfile,

		/** Takes settings the server saved outside the save bar (activation sample check). */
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

		/** Adds a profile the server just created by copying, keeping other edits. */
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

		rootLabelsFor,

		/** Why a custom profile cannot be deleted, or null when it can. */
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
