// Shared Library Management settings fixture used by component specs.
import type { LibraryManagementSettingsResponse } from '$lib/features/library-management/queries/types';

export const profileId = 'c2741223-da7c-5231-bcf5-7cead27b07d9';
const namingScriptId = '69202666-cb88-52b0-bac2-0afc62b1e909';
const multiDiscNamingScriptId = '5b2bd6e2-4179-53bf-94aa-cfec47de8ab0';

export function baseSettings(): LibraryManagementSettingsResponse {
	return {
		schema_version: 1,
		preset_catalog_version: 1,
		profiles: [
			{
				id: profileId,
				name: 'Picard-style Organizer',
				description: 'Canonical tags, artwork, and same-root organization.',
				preset_origin: 'picard_style_organizer',
				preset_version: 1,
				revision: 'profile-1',
				metadata: {
					enabled: true,
					fields: [{ field: 'title', mode: 'fill_missing', clear_when_canonical_missing: false }],
					artist_credits: {
						standardization: 'credited',
						translate_names: false,
						preferred_locales: []
					},
					relationships: { enabled: true, types: ['composer', 'performer'] },
					tagging_script_ids: [],
					preserve_fields: [],
					scrub_unmanaged_tags: false,
					preserve_embedded_art_during_scrub: true,
					normalize_tags: false
				},
				genres: {
					enabled: true,
					mode: 'replace',
					sources: ['musicbrainz', 'listenbrainz'],
					maximum_count: 5,
					musicbrainz_minimum_count: 1,
					listenbrainz_minimum_count: 1,
					listenbrainz_curated_only: true,
					canonicalize: true,
					collapse_subgenres: false,
					casing: 'vocabulary',
					allowlist: [],
					denylist: [],
					aliases: [],
					preferred_casing: [],
					write_primary_only_for_constrained_formats: false
				},
				artwork: {
					embedded_enabled: true,
					external_enabled: true,
					local_file_patterns: ['cover.jpg'],
					embedded_maximum_size: 1200,
					embedded_format: 'jpeg',
					external_maximum_size: 0,
					external_format: 'original',
					never_replace_with_smaller: true,
					use_edition_cover: false
				},
				organization: {
					rename_enabled: true,
					move_enabled: true,
					naming_script_id: namingScriptId,
					multi_disc_naming_script_id: multiDiscNamingScriptId,
					compatibility: {
						windows_compatible: true,
						replace_non_ascii: false,
						replace_spaces_with_underscores: false,
						separator_replacement: '_',
						maximum_component_length: 240,
						maximum_path_length: 4096,
						unicode_normalization: 'NFC',
						extension_case: 'preserve',
						windows_legacy_path_limit: false
					},
					move_sidecars: true,
					sidecar_patterns: ['*.cue'],
					path_rules: []
				},
				enrichment: {
					lyrics: {
						enabled: false,
						write_plain: true,
						write_synced: true,
						preserve_existing: false,
						required: false
					},
					replaygain: { enabled: false, mode: 'preserve', album_aware: true, required: false }
				},
				notification: { refresh_external_servers: false },
				identity: { automatic_edition_acceptance_enabled: false, unmatched_albums: 'skip' }
			}
		],
		default_profile_id: profileId,
		root_assignments: [],
		naming_scripts: [
			{
				id: namingScriptId,
				name: 'Picard-style: single disc',
				source:
					'{albumartist}/{album}{conditional(is_empty(year), "", concat(" (", year, ")"))}{conditional(is_empty(album_disambiguation), "", concat(" (", album_disambiguation, ")"))}/{track:02d} - {title}.{ext}',
				revision: 'script-1',
				preset_origin: 'picard_style_organizer',
				preset_version: 1
			},
			{
				id: multiDiscNamingScriptId,
				name: 'Picard-style: multiple discs',
				source:
					'{albumartist}/{album}{conditional(is_empty(year), "", concat(" (", year, ")"))}{conditional(is_empty(album_disambiguation), "", concat(" (", album_disambiguation, ")"))}/{default(medium_format, "Disc")} {medium_number:02d}/{track:02d} - {title}.{ext}',
				revision: 'script-multi-1',
				preset_origin: 'picard_style_organizer',
				preset_version: 3
			}
		],
		tagging_scripts: [],
		undo_retention_days: 90,
		preview_retention_hours: 24,
		recycle_bin_path: '',
		recycle_retention_days: 30,
		external_refresh: {
			enabled: false,
			plex_enabled: false,
			jellyfin_enabled: false,
			navidrome_enabled: false
		},
		settings_revision: 'settings-1',
		managed_fields: [
			{
				name: 'title',
				label: 'Title',
				source: 'Track title',
				mergeable: false,
				clearable: true,
				modes: ['disabled', 'replace', 'fill_missing']
			},
			{
				name: 'label',
				label: 'Label',
				source: 'Release labels',
				mergeable: true,
				clearable: true,
				modes: ['disabled', 'replace', 'fill_missing', 'merge']
			},
			{
				name: 'acoustid_id',
				label: 'AcoustID',
				source: "AcoustID lookup of the file's audio",
				mergeable: false,
				clearable: false,
				modes: ['disabled', 'replace', 'fill_missing']
			},
			{
				name: 'genre',
				label: 'Genre',
				source: 'The Genres section',
				mergeable: true,
				clearable: false,
				modes: ['disabled', 'replace', 'fill_missing', 'merge']
			}
		]
	};
}
