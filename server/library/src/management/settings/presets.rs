//! Built-in presets: the catalog constants, the Picard-style and
//! complete organizer profiles, the fresh-tenant settings, preset
//! migration on load, and the per-group preset diff.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::revision::{naming_script_revision, profile_revision};
use crate::settings_models::BuiltinPresetView;
use droppedneedle_kernel::runtime_config::sections::{
    ArtworkManagementSettings, DEFAULT_NAMING_TEMPLATE, FieldMode, GenreManagementSettings,
    GenreMode, GenreSource, LibraryManagement, LibraryManagementProfile, ManagedField,
    MetadataManagementSettings, NamingScript, OrganizationManagementSettings,
    RelationshipCreditSettings, RelationshipType, ReplayGainMode,
};

/// Management settings schema version.
pub const MANAGEMENT_SCHEMA_VERSION: i64 = 1;
/// Preset catalog version.
pub const PRESET_CATALOG_VERSION: i64 = 3;
/// Picard organizer preset version.
pub const PICARD_ORGANIZER_PRESET_VERSION: i64 = 6;
/// Picard organizer profile id (retained for existing installs).
pub const PICARD_ORGANIZER_PROFILE_ID: &str = "c2741223-da7c-5231-bcf5-7cead27b07d9";
/// Complete organizer profile id (retained for existing installs).
pub const COMPLETE_LIBRARY_ORGANIZER_PROFILE_ID: &str = "4c012b0e-509b-5f23-a759-65552c84db85";
/// "Names and folders" preset profile id.
pub const NAMES_AND_FOLDERS_PROFILE_ID: &str = "cdff74d1-58a4-5b1d-b1c6-b55f3382fa53";
/// "Names, folders and missing tags" preset profile id (fresh-install default).
pub const NAMES_FOLDERS_AND_MISSING_TAGS_PROFILE_ID: &str = "e9ed93a4-5b66-56ed-a475-c4579d1aab49";
/// "Tag files only" preset profile id.
pub const TAG_FILES_ONLY_PROFILE_ID: &str = "2fa20ec8-8bca-53e7-992c-56c6bea5e23b";
/// "Everything" preset profile id.
pub const EVERYTHING_PROFILE_ID: &str = "dc4589b1-b190-5c8f-86c7-147d31b83ef3";
/// Picard single-disc naming script id.
pub const PICARD_NAMING_SCRIPT_ID: &str = "69202666-cb88-52b0-bac2-0afc62b1e909";
/// Picard multi-disc naming script id.
pub const PICARD_MULTI_DISC_NAMING_SCRIPT_ID: &str = "5b2bd6e2-4179-53bf-94aa-cfec47de8ab0";

/// Picard single-disc naming source.
pub const PICARD_STANDARD_NAMING_SOURCE: &str = "{albumartist}/{album}{conditional(is_empty(year), \"\", concat(\" (\", year, \")\"))}{conditional(is_empty(album_disambiguation), \"\", concat(\" (\", album_disambiguation, \")\"))}/{track:02d} - {title}.{ext}";
/// Picard multi-disc naming source.
pub const PICARD_MULTI_DISC_NAMING_SOURCE: &str = "{albumartist}/{album}{conditional(is_empty(year), \"\", concat(\" (\", year, \")\"))}{conditional(is_empty(album_disambiguation), \"\", concat(\" (\", album_disambiguation, \")\"))}/{default(medium_format, \"Disc\")} {medium_number:02d}/{track:02d} - {title}.{ext}";

/// One tag field a profile manages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManagedFieldSpec {
    /// The profile's name for it.
    pub name: &'static str,
    /// What the profile editor calls it.
    pub label: &'static str,
    /// What MusicBrainz fact the value comes from; `None` when nothing
    /// gives one, so the file keeps its value unless a tagging script sets
    /// it or replace with clear removes it.
    pub source: Option<&'static str>,
    /// Whether merge is offered (multi-valued fields).
    pub mergeable: bool,
    /// Whether replace can clear the file's value when the source has
    /// none.
    pub clearable: bool,
}

const fn field(
    name: &'static str,
    label: &'static str,
    source: Option<&'static str>,
    mergeable: bool,
) -> ManagedFieldSpec {
    ManagedFieldSpec {
        name,
        label,
        source,
        mergeable,
        clearable: true,
    }
}

/// A field worked out from the file's audio (AcoustID). A value that
/// could not be worked out says nothing about the file, so clear and
/// merge are not offered.
const fn from_audio(
    name: &'static str,
    label: &'static str,
    source: &'static str,
) -> ManagedFieldSpec {
    ManagedFieldSpec {
        name,
        label,
        source: Some(source),
        mergeable: false,
        clearable: false,
    }
}

/// Every tag field a profile manages, in the editor's order, under v2's
/// names. Mergeable is v2's list plus the multi-valued fields added since.
pub const MANAGED_FIELDS: &[ManagedFieldSpec] = &[
    field("title", "Title", Some("Track title"), false),
    field("title_sort", "Title sort", None, false),
    field("album", "Album", Some("Release title"), false),
    field("album_sort", "Album sort", None, false),
    field("artist", "Artist", Some("Track artist credit"), true),
    field("artists", "Artists", Some("Track artist names"), true),
    field(
        "artist_sort",
        "Artist sort",
        Some("Track artist sort names"),
        true,
    ),
    field(
        "album_artist",
        "Album artist",
        Some("Release artist credit"),
        true,
    ),
    field(
        "album_artists",
        "Album artists",
        Some("Release artist names"),
        true,
    ),
    field(
        "album_artist_sort",
        "Album artist sort",
        Some("Release artist sort names"),
        true,
    ),
    field(
        "track_number",
        "Track number",
        Some("Track position"),
        false,
    ),
    field(
        "total_tracks",
        "Total tracks",
        Some("Tracks on the disc"),
        false,
    ),
    field("disc_number", "Disc number", Some("Disc position"), false),
    field(
        "total_discs",
        "Total discs",
        Some("Discs in the release"),
        false,
    ),
    field("disc_subtitle", "Disc subtitle", Some("Disc title"), false),
    field("date", "Date", Some("Release date"), false),
    field(
        "original_date",
        "Original date",
        Some("Release group's first release date"),
        false,
    ),
    field(
        "release_status",
        "Release status",
        Some("Release status"),
        false,
    ),
    field(
        "release_country",
        "Release country",
        Some("Release country"),
        false,
    ),
    field(
        "release_type",
        "Release type",
        Some("Release group types"),
        true,
    ),
    field(
        "compilation",
        "Compilation",
        Some("Release artist is Various Artists"),
        false,
    ),
    field("asin", "ASIN", Some("Release ASIN"), false),
    field("media", "Media", Some("Disc format"), false),
    field("label", "Label", Some("Release labels"), true),
    field(
        "catalog_number",
        "Catalog number",
        Some("Release catalog numbers"),
        true,
    ),
    field("barcode", "Barcode", Some("Release barcode"), false),
    field("isrc", "ISRC", Some("Recording ISRCs"), true),
    field(
        "musicbrainz_recording_id",
        "MusicBrainz recording ID",
        Some("Recording ID"),
        false,
    ),
    field(
        "musicbrainz_release_track_id",
        "MusicBrainz release track ID",
        Some("Release track ID"),
        false,
    ),
    field(
        "musicbrainz_release_id",
        "MusicBrainz release ID",
        Some("Release ID"),
        false,
    ),
    field(
        "musicbrainz_release_group_id",
        "MusicBrainz release group ID",
        Some("Release group ID"),
        false,
    ),
    field(
        "musicbrainz_artist_id",
        "MusicBrainz artist ID",
        Some("Track artist IDs"),
        true,
    ),
    field(
        "musicbrainz_album_artist_id",
        "MusicBrainz album artist ID",
        Some("Release artist IDs"),
        true,
    ),
    field("work", "Work", Some("Performed work's title"), false),
    field(
        "musicbrainz_work_id",
        "MusicBrainz work ID",
        Some("Performed work IDs"),
        true,
    ),
    field("movement", "Movement", None, false),
    field("movement_number", "Movement number", None, false),
    field("movement_count", "Movement count", None, false),
    field(
        "composer",
        "Composer",
        Some("Recording and work credits"),
        true,
    ),
    field(
        "lyricist",
        "Lyricist",
        Some("Recording and work credits"),
        true,
    ),
    field(
        "conductor",
        "Conductor",
        Some("Recording and work credits"),
        true,
    ),
    field(
        "performer",
        "Performer",
        Some("Recording and work credits"),
        true,
    ),
    field(
        "arranger",
        "Arranger",
        Some("Recording and work credits"),
        true,
    ),
    field(
        "remixer",
        "Remixer",
        Some("Recording and work credits"),
        true,
    ),
    field(
        "producer",
        "Producer",
        Some("Recording and work credits"),
        true,
    ),
    field(
        "engineer",
        "Engineer",
        Some("Recording and work credits"),
        true,
    ),
    field("mixer", "Mixer", Some("Recording and work credits"), true),
    field(
        "dj_mixer",
        "DJ-mixer",
        Some("Recording and work credits"),
        true,
    ),
    field("writer", "Writer", Some("Recording and work credits"), true),
    field(
        "director",
        "Director",
        Some("Recording and work credits"),
        true,
    ),
    field("comment", "Comment", None, false),
    field("copyright", "Copyright", None, false),
    field("encoded_by", "Encoded by", None, false),
    from_audio(
        "acoustid_id",
        "AcoustID",
        "AcoustID lookup of the file's audio",
    ),
    from_audio(
        "acoustid_fingerprint",
        "AcoustID fingerprint",
        "The file's audio (Chromaprint)",
    ),
];

/// The managed field by its profile name.
pub fn managed_field(name: &str) -> Option<&'static ManagedFieldSpec> {
    MANAGED_FIELDS.iter().find(|field| field.name == name)
}

/// Older spellings tagging scripts still accept beside the field names:
/// `albumartist`, `albumartists`, `track`, `disc` and `year` name their
/// field, `publisher` is the label's frame, and genre is written by the
/// Genres section.
pub const SCRIPT_FIELD_SPELLINGS: &[&str] = &[
    "albumartist",
    "albumartists",
    "track",
    "disc",
    "year",
    "publisher",
    "genre",
];

/// Older spellings tagging scripts may still append to.
pub const SCRIPT_APPENDABLE_SPELLINGS: &[&str] =
    &["albumartist", "albumartists", "comment", "genre"];

/// Legacy default sidecar patterns (pre-#401).
pub const LEGACY_DEFAULT_SIDECAR_PATTERNS: &[&str] = &[
    "cover.jpg",
    "cover.jpeg",
    "cover.png",
    "cover.webp",
    "folder.jpg",
    "folder.jpeg",
    "folder.png",
    "front.jpg",
    "front.png",
    "*.cue",
    "*.log",
    "*.lrc",
    "*.m3u",
    "*.m3u8",
    "*.pls",
];

/// Picard-style organizer preset profile.
pub fn picard_style_organizer_profile() -> LibraryManagementProfile {
    // Every field, replace; AcoustID fills only what is missing.
    let fields: Vec<ManagedField> = MANAGED_FIELDS
        .iter()
        .map(|field| ManagedField {
            field: field.name.to_owned(),
            mode: if field.name.starts_with("acoustid_") {
                FieldMode::FillMissing
            } else {
                FieldMode::Replace
            },
            clear_when_canonical_missing: false,
        })
        .collect();
    let mut profile = LibraryManagementProfile {
        id: PICARD_ORGANIZER_PROFILE_ID.to_owned(),
        name: "Picard-style Organizer".to_owned(),
        description: "Canonical MusicBrainz tags and artwork with same-root organization, sidecars, and custom-tag preservation.".to_owned(),
        preset_origin: Some("picard_style_organizer".to_owned()),
        preset_version: Some(PICARD_ORGANIZER_PRESET_VERSION),
        metadata: MetadataManagementSettings {
            fields,
            relationships: RelationshipCreditSettings {
                types: RelationshipCreditSettings::default()
                    .types
                    .into_iter()
                    .chain([RelationshipType::Other])
                    .collect(),
                ..RelationshipCreditSettings::default()
            },
            ..MetadataManagementSettings::default()
        },
        organization: OrganizationManagementSettings {
            naming_script_id: PICARD_NAMING_SCRIPT_ID.to_owned(),
            multi_disc_naming_script_id: Some(PICARD_MULTI_DISC_NAMING_SCRIPT_ID.to_owned()),
            ..OrganizationManagementSettings::default()
        },
        ..LibraryManagementProfile::default()
    };
    profile.revision = profile_revision(&profile);
    profile
}

/// Complete library organizer preset profile (the Picard preset with
/// wider genres, artwork, lyrics, and ReplayGain).
pub fn complete_library_organizer_profile() -> LibraryManagementProfile {
    let mut profile = picard_style_organizer_profile();
    profile.id = COMPLETE_LIBRARY_ORGANIZER_PROFILE_ID.to_owned();
    profile.name = "Complete Library Organizer".to_owned();
    profile.description =
        "Best-effort metadata, genres, artwork, lyrics, ReplayGain, and same-root organization."
            .to_owned();
    profile.preset_origin = Some("complete_library_organizer".to_owned());
    profile.preset_version = Some(3);
    profile.genres.sources = vec![GenreSource::Musicbrainz, GenreSource::Listenbrainz];
    profile.artwork.local_file_patterns = ["*.jpg", "*.jpeg", "*.png", "*.webp", "*.gif", "*.pdf"]
        .iter()
        .map(ToString::to_string)
        .collect();
    profile.enrichment.lyrics.enabled = true;
    profile.enrichment.replaygain.enabled = true;
    profile.enrichment.replaygain.mode = ReplayGainMode::Replace;
    profile.revision = profile_revision(&profile);
    profile
}

/// "Names and folders" preset: renames and moves files with sidecars, leaving
/// tags, genres, artwork, and enrichment untouched.
pub fn names_and_folders_profile() -> LibraryManagementProfile {
    let fields: Vec<ManagedField> = MANAGED_FIELDS
        .iter()
        .map(|field| ManagedField {
            field: field.name.to_owned(),
            mode: FieldMode::Disabled,
            clear_when_canonical_missing: false,
        })
        .collect();
    let mut profile = LibraryManagementProfile {
        id: NAMES_AND_FOLDERS_PROFILE_ID.to_owned(),
        name: "Names and folders".to_owned(),
        description:
            "Organizes folder and file names along with sidecars while leaving embedded tags, genres, artwork, and enrichment untouched."
                .to_owned(),
        preset_origin: Some("names_and_folders".to_owned()),
        preset_version: Some(1),
        metadata: MetadataManagementSettings {
            enabled: false,
            fields,
            ..MetadataManagementSettings::default()
        },
        genres: GenreManagementSettings {
            enabled: false,
            ..GenreManagementSettings::default()
        },
        artwork: ArtworkManagementSettings {
            embedded_enabled: false,
            external_enabled: false,
            ..ArtworkManagementSettings::default()
        },
        organization: OrganizationManagementSettings {
            rename_enabled: true,
            move_enabled: true,
            move_sidecars: true,
            naming_script_id: PICARD_NAMING_SCRIPT_ID.to_owned(),
            multi_disc_naming_script_id: Some(PICARD_MULTI_DISC_NAMING_SCRIPT_ID.to_owned()),
            ..OrganizationManagementSettings::default()
        },
        ..LibraryManagementProfile::default()
    };
    profile.revision = profile_revision(&profile);
    profile
}

/// "Names, folders and missing tags" preset (fresh-install default): organizes
/// files and fills missing tags, genres, and artwork without overwriting
/// existing values.
pub fn names_folders_and_missing_tags_profile() -> LibraryManagementProfile {
    let fields: Vec<ManagedField> = MANAGED_FIELDS
        .iter()
        .map(|field| ManagedField {
            field: field.name.to_owned(),
            mode: FieldMode::FillMissing,
            clear_when_canonical_missing: false,
        })
        .collect();
    let mut profile = LibraryManagementProfile {
        id: NAMES_FOLDERS_AND_MISSING_TAGS_PROFILE_ID.to_owned(),
        name: "Names, folders and missing tags".to_owned(),
        description:
            "Organizes files and fills missing tags, genres, and artwork without overwriting existing values."
                .to_owned(),
        preset_origin: Some("names_folders_and_missing_tags".to_owned()),
        preset_version: Some(1),
        metadata: MetadataManagementSettings {
            enabled: true,
            fields,
            relationships: RelationshipCreditSettings {
                types: RelationshipCreditSettings::default()
                    .types
                    .into_iter()
                    .chain([RelationshipType::Other])
                    .collect(),
                ..RelationshipCreditSettings::default()
            },
            ..MetadataManagementSettings::default()
        },
        genres: GenreManagementSettings {
            enabled: true,
            mode: GenreMode::FillMissing,
            sources: vec![GenreSource::Musicbrainz, GenreSource::Listenbrainz],
            ..GenreManagementSettings::default()
        },
        artwork: ArtworkManagementSettings {
            embedded_enabled: true,
            external_enabled: true,
            never_replace_with_smaller: true,
            use_edition_cover: false,
            ..ArtworkManagementSettings::default()
        },
        organization: OrganizationManagementSettings {
            rename_enabled: true,
            move_enabled: true,
            move_sidecars: true,
            naming_script_id: PICARD_NAMING_SCRIPT_ID.to_owned(),
            multi_disc_naming_script_id: Some(PICARD_MULTI_DISC_NAMING_SCRIPT_ID.to_owned()),
            ..OrganizationManagementSettings::default()
        },
        ..LibraryManagementProfile::default()
    };
    profile.revision = profile_revision(&profile);
    profile
}

/// "Tag files only" preset: writes canonical tags, genres, and embedded cover
/// art in place without renaming or moving files.
pub fn tag_files_only_profile() -> LibraryManagementProfile {
    let mut profile = picard_style_organizer_profile();
    profile.id = TAG_FILES_ONLY_PROFILE_ID.to_owned();
    profile.name = "Tag files only".to_owned();
    profile.description =
        "Writes canonical MusicBrainz tags, genres, and embedded artwork in place without renaming or moving files."
            .to_owned();
    profile.preset_origin = Some("tag_files_only".to_owned());
    profile.preset_version = Some(1);
    profile.genres.enabled = true;
    profile.genres.mode = GenreMode::Replace;
    profile.genres.sources = vec![GenreSource::Musicbrainz, GenreSource::Listenbrainz];
    profile.artwork.embedded_enabled = true;
    profile.artwork.external_enabled = false;
    profile.artwork.use_edition_cover = false;
    profile.organization.rename_enabled = false;
    profile.organization.move_enabled = false;
    profile.organization.move_sidecars = false;
    profile.revision = profile_revision(&profile);
    profile
}

/// "Everything" preset: full canonical tags, MusicBrainz + ListenBrainz genres,
/// embedded and external edition artwork, lyrics, ReplayGain, and organization.
pub fn everything_profile() -> LibraryManagementProfile {
    let mut profile = picard_style_organizer_profile();
    profile.id = EVERYTHING_PROFILE_ID.to_owned();
    profile.name = "Everything".to_owned();
    profile.description =
        "Full canonical tags, MusicBrainz and ListenBrainz genres, embedded and external edition covers, lyrics, ReplayGain, and file organization."
            .to_owned();
    profile.preset_origin = Some("everything".to_owned());
    profile.preset_version = Some(1);
    profile.genres.enabled = true;
    profile.genres.mode = GenreMode::Replace;
    profile.genres.sources = vec![GenreSource::Musicbrainz, GenreSource::Listenbrainz];
    profile.artwork.embedded_enabled = true;
    profile.artwork.external_enabled = true;
    profile.artwork.never_replace_with_smaller = true;
    profile.artwork.use_edition_cover = true;
    profile.enrichment.lyrics.enabled = true;
    profile.enrichment.replaygain.enabled = true;
    profile.enrichment.replaygain.mode = ReplayGainMode::Replace;
    profile.organization.rename_enabled = true;
    profile.organization.move_enabled = true;
    profile.organization.move_sidecars = true;
    profile.revision = profile_revision(&profile);
    profile
}

/// Preset profile for a tracked origin, if known.
pub fn preset_profile_for_origin(origin: &str) -> Option<LibraryManagementProfile> {
    match origin {
        "names_and_folders" => Some(names_and_folders_profile()),
        "names_folders_and_missing_tags" => Some(names_folders_and_missing_tags_profile()),
        "tag_files_only" => Some(tag_files_only_profile()),
        "everything" => Some(everything_profile()),
        "picard_style_organizer" => Some(picard_style_organizer_profile()),
        "complete_library_organizer" => Some(complete_library_organizer_profile()),
        _ => None,
    }
}

/// Canonical built-in preset catalog (4 active + 2 legacy), in selector order.
pub fn builtin_preset_catalog() -> Vec<BuiltinPresetView> {
    vec![
        BuiltinPresetView {
            origin: "names_and_folders".to_owned(),
            label: "Names and folders".to_owned(),
            summary: "Moves and renames. Tags untouched.".to_owned(),
            recommended: false,
            legacy: false,
            profile: names_and_folders_profile(),
        },
        BuiltinPresetView {
            origin: "names_folders_and_missing_tags".to_owned(),
            label: "Names, folders and missing tags".to_owned(),
            summary: "Fills gaps, keeps your tags.".to_owned(),
            recommended: true,
            legacy: false,
            profile: names_folders_and_missing_tags_profile(),
        },
        BuiltinPresetView {
            origin: "tag_files_only".to_owned(),
            label: "Tag files only".to_owned(),
            summary: "Tags and art in place.".to_owned(),
            recommended: false,
            legacy: false,
            profile: tag_files_only_profile(),
        },
        BuiltinPresetView {
            origin: "everything".to_owned(),
            label: "Everything".to_owned(),
            summary: "Tags, art, lyrics, loudness, folders.".to_owned(),
            recommended: false,
            legacy: false,
            profile: everything_profile(),
        },
        BuiltinPresetView {
            origin: "picard_style_organizer".to_owned(),
            label: "Picard-style Organizer".to_owned(),
            summary: "Canonical tags, artwork, and same-root organization.".to_owned(),
            recommended: false,
            legacy: true,
            profile: picard_style_organizer_profile(),
        },
        BuiltinPresetView {
            origin: "complete_library_organizer".to_owned(),
            label: "Complete Library Organizer".to_owned(),
            summary: "Full tags, genres, artwork, lyrics, ReplayGain, and folders.".to_owned(),
            recommended: false,
            legacy: true,
            profile: complete_library_organizer_profile(),
        },
    ]
}

/// Unique preset name against the used set (`Name`, `Name 2`, ...).
pub fn unique_preset_name(base: &str, used: &BTreeSet<String>) -> String {
    if !used.contains(&base.to_lowercase()) {
        return base.to_owned();
    }
    let mut counter = 2;
    loop {
        let candidate = format!("{base} {counter}");
        if !used.contains(&candidate.to_lowercase()) {
            return candidate;
        }
        counter += 1;
    }
}

/// Current Picard preset scripts (names de-duplicated against stored scripts).
pub fn current_picard_preset_scripts(settings: &LibraryManagement) -> (NamingScript, NamingScript) {
    let preset_ids = [PICARD_NAMING_SCRIPT_ID, PICARD_MULTI_DISC_NAMING_SCRIPT_ID];
    let mut used: BTreeSet<String> = settings
        .naming_scripts
        .iter()
        .filter(|script| !preset_ids.contains(&script.id.as_str()))
        .map(|script| script.name.to_lowercase())
        .collect();
    let mut scripts = Vec::new();
    for (script_id, base_name, source) in [
        (
            PICARD_NAMING_SCRIPT_ID,
            "Picard-style: single disc",
            PICARD_STANDARD_NAMING_SOURCE,
        ),
        (
            PICARD_MULTI_DISC_NAMING_SCRIPT_ID,
            "Picard-style: multiple discs",
            PICARD_MULTI_DISC_NAMING_SOURCE,
        ),
    ] {
        let name = unique_preset_name(base_name, &used);
        used.insert(name.to_lowercase());
        let mut script = NamingScript {
            id: script_id.to_owned(),
            name,
            source: source.to_owned(),
            revision: String::new(),
            preset_origin: Some("picard_style_organizer".to_owned()),
            preset_version: Some(PICARD_ORGANIZER_PRESET_VERSION),
        };
        script.revision = naming_script_revision(&script);
        scripts.push(script);
    }
    (scripts.remove(0), scripts.remove(0))
}

/// Fresh-tenant initial settings: the four built-in presets with
/// "Names, folders and missing tags" as default and the two naming scripts.
/// Nothing is assigned to a root, so seeding never starts work.
pub fn initial_settings() -> LibraryManagement {
    let mut settings = LibraryManagement {
        schema_version: MANAGEMENT_SCHEMA_VERSION,
        preset_catalog_version: PRESET_CATALOG_VERSION,
        ..LibraryManagement::default()
    };
    let (standard, multi_disc) = current_picard_preset_scripts(&settings);
    settings.naming_scripts = vec![standard, multi_disc];
    let default_profile = names_folders_and_missing_tags_profile();
    settings.default_profile_id = default_profile.id.clone();
    settings.profiles = vec![
        names_and_folders_profile(),
        default_profile,
        tag_files_only_profile(),
        everything_profile(),
    ];
    settings
}

/// The 27-pattern default sidecar list, before `*.ttml` joined it.
const PRE_TTML_DEFAULT_SIDECAR_PATTERNS: &[&str] = &[
    "cover.jpg",
    "cover.jpeg",
    "cover.png",
    "cover.webp",
    "folder.jpg",
    "folder.jpeg",
    "folder.png",
    "front.jpg",
    "front.png",
    "back.jpg",
    "back.jpeg",
    "back.png",
    "back.webp",
    "booklet*.jpg",
    "booklet*.jpeg",
    "booklet*.png",
    "booklet*.webp",
    "medium*.jpg",
    "medium*.jpeg",
    "medium*.png",
    "medium*.webp",
    "*.cue",
    "*.log",
    "*.lrc",
    "*.m3u",
    "*.m3u8",
    "*.pls",
];

/// Sidecar-pattern history, oldest first: legacy
/// (`cover`+cue/log/lrc/m3u/pls), the 27-pattern default, and the current
/// default.
pub fn sidecar_default_history() -> Vec<Vec<String>> {
    let owned =
        |patterns: &[&str]| -> Vec<String> { patterns.iter().map(ToString::to_string).collect() };
    let current: Vec<String> = OrganizationManagementSettings::default().sidecar_patterns;
    vec![
        owned(LEGACY_DEFAULT_SIDECAR_PATTERNS),
        owned(PRE_TTML_DEFAULT_SIDECAR_PATTERNS),
        current,
    ]
}

/// Migrate stored settings to the current preset catalog: refresh
/// unedited preset profiles/scripts, bump the catalog version, and heal
/// legacy sidecar patterns. Runs on read (persisted when it changes
/// anything) and before every write.
pub fn migrate_presets(settings: &mut LibraryManagement) {
    if settings.preset_catalog_version >= PRESET_CATALOG_VERSION {
        return;
    }
    let history = sidecar_default_history();
    for profile in &mut settings.profiles {
        if history.contains(&profile.organization.sidecar_patterns) {
            profile.organization.sidecar_patterns =
                OrganizationManagementSettings::default().sidecar_patterns;
        }
    }
    // Refresh the Picard preset scripts when the stored copies are
    // byte-identical to a known preset generation (unedited).
    let (standard, multi_disc) = current_picard_preset_scripts(settings);
    for (fresh, id) in [
        (&standard, PICARD_NAMING_SCRIPT_ID),
        (&multi_disc, PICARD_MULTI_DISC_NAMING_SCRIPT_ID),
    ] {
        if let Some(stored) = settings
            .naming_scripts
            .iter_mut()
            .find(|script| script.id == *id)
            && stored.preset_origin.as_deref() == Some("picard_style_organizer")
            && stored.source != fresh.source
            && is_known_picard_source(&stored.source)
        {
            stored.name = fresh.name.clone();
            stored.source = fresh.source.clone();
            stored.preset_version = fresh.preset_version;
            stored.revision = naming_script_revision(stored);
        }
    }
    // Ensure the built-in naming scripts exist before appending any missing
    // catalog presets that reference them.
    for fresh in [&standard, &multi_disc] {
        if !settings
            .naming_scripts
            .iter()
            .any(|script| script.id == fresh.id)
        {
            settings.naming_scripts.push(fresh.clone());
        }
    }
    // Append any new catalog presets without touching existing profiles,
    // `default_profile_id`, or `root_assignments`.
    let mut used_names: BTreeSet<String> = settings
        .profiles
        .iter()
        .map(|profile| profile.name.to_lowercase())
        .collect();
    for mut preset in [
        names_and_folders_profile(),
        names_folders_and_missing_tags_profile(),
        tag_files_only_profile(),
        everything_profile(),
    ] {
        let already_present = settings.profiles.iter().any(|existing| {
            existing.id == preset.id
                || (existing.preset_origin.is_some()
                    && existing.preset_origin == preset.preset_origin)
        });
        if already_present {
            continue;
        }
        preset.name = unique_preset_name(&preset.name, &used_names);
        used_names.insert(preset.name.to_lowercase());
        preset.revision = profile_revision(&preset);
        settings.profiles.push(preset);
    }
    settings.preset_catalog_version = PRESET_CATALOG_VERSION;
}

/// Whether a naming source is a known Picard preset generation (the
/// standard, multi-disc, v3, or default templates).
fn is_known_picard_source(source: &str) -> bool {
    const KNOWN: &[&str] = &[
        PICARD_STANDARD_NAMING_SOURCE,
        PICARD_MULTI_DISC_NAMING_SOURCE,
        DEFAULT_NAMING_TEMPLATE,
    ];
    KNOWN.contains(&source)
}

/// Group-level preset drift: which top-level profile groups differ from
/// the tracked preset, plus the preset profile for rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = LibraryManagementPresetDiff)]
pub struct PresetDiff {
    /// Profile id.
    pub profile_id: String,
    /// Preset origin, when tracked.
    pub preset_origin: Option<String>,
    /// Preset version, when tracked.
    pub preset_version: Option<i64>,
    /// Whether any group differs.
    pub differs: bool,
    /// Differing groups.
    pub changed_groups: Vec<String>,
    /// Groups a preset version upgrade would touch.
    pub version_upgrade_groups: Vec<String>,
    /// The preset profile, when tracked.
    pub preset_profile: Option<LibraryManagementProfile>,
}

/// Groups compared by the preset diff, in order.
pub const PRESET_DIFF_GROUPS: &[&str] = &[
    "metadata",
    "genres",
    "artwork",
    "organization",
    "enrichment",
    "identity",
    "notification",
];

/// Diff one profile against its tracked preset.
pub fn preset_diff(profile: &LibraryManagementProfile) -> PresetDiff {
    let origin = profile.preset_origin.clone();
    let version = profile.preset_version;
    let preset = origin.as_deref().and_then(preset_profile_for_origin);
    let Some(preset) = preset else {
        return PresetDiff {
            profile_id: profile.id.clone(),
            preset_origin: origin,
            preset_version: version,
            differs: false,
            changed_groups: Vec::new(),
            version_upgrade_groups: Vec::new(),
            preset_profile: None,
        };
    };
    let current_value = serde_json::to_value(profile).unwrap_or(serde_json::Value::Null);
    let preset_value = serde_json::to_value(&preset).unwrap_or(serde_json::Value::Null);
    let mut changed = Vec::new();
    for group in PRESET_DIFF_GROUPS {
        if current_value.get(group) != preset_value.get(group) {
            changed.push((*group).to_owned());
        }
    }
    // A version upgrade touches the groups whose preset content differs
    // between the tracked version and the current catalog: the catalog
    // carries one generation, so any tracked-but-drifted group is an
    // upgrade touch.
    let version_upgrade_groups = match (version, preset.preset_version) {
        (Some(current), Some(target)) if current < target => changed.clone(),
        _ => Vec::new(),
    };
    PresetDiff {
        profile_id: profile.id.clone(),
        preset_origin: origin,
        preset_version: version,
        differs: !changed.is_empty(),
        changed_groups: changed,
        version_upgrade_groups,
        preset_profile: Some(preset),
    }
}

/// A pre-script naming template rewritten as a naming script, with what
/// the rewrite could not keep exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyConversion {
    /// The naming script.
    pub script: String,
    /// One plain sentence per thing to look at.
    pub warnings: Vec<String>,
}

/// Names the template knew whose value can be empty for an imported
/// file, so a folder made only of them can render empty.
const OFTEN_EMPTY_NAMES: &[&str] = &["year", "musicbrainz_id", "artist_mbid"];

/// The script value a template's `{name}` became; `None` for a name that
/// always rendered empty for an import.
fn legacy_value(name: &str) -> Option<&'static str> {
    Some(match name {
        "artist" => "artist",
        "album" => "album",
        "albumartist" => "albumartist",
        "initial" => "initial",
        "title" => "title",
        "ext" => "ext",
        "track" => "track",
        "disc" => "disc",
        "musicbrainz_id" => "musicbrainz_id",
        // The import read the original release year first.
        "year" => "slice(default(original_date, date), 0, 4)",
        // The release's first credited artist.
        "artist_mbid" => "first(musicbrainz_album_artist_id)",
        _ => return None,
    })
}

/// A string literal for a naming expression. Braces are escaped: a raw
/// `}` would end the expression.
fn script_string(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '{' => out.push_str("\\u007b"),
            '}' => out.push_str("\\u007d"),
            other if other.is_control() => out.push('_'),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// One part of a converted folder or file name.
#[derive(Debug, Clone)]
enum Piece {
    /// Literal path text.
    Text(String),
    /// A `{...}` hole, as script source.
    Hole {
        source: String,
        /// The hole is a plain `{ext}`.
        ext: bool,
        /// The hole can render empty on an import.
        often_empty: bool,
        /// The template text it came from.
        label: String,
    },
}

fn pieces_source(pieces: &[Piece]) -> String {
    let mut out = String::new();
    for piece in pieces {
        match piece {
            Piece::Text(text) => {
                for ch in text.chars() {
                    match ch {
                        '{' | '}' => {
                            out.push('{');
                            out.push_str(&script_string(&ch.to_string()));
                            out.push('}');
                        }
                        other if other.is_control() => out.push('_'),
                        other => out.push(other),
                    }
                }
            }
            Piece::Hole { source, .. } => out.push_str(source),
        }
    }
    out
}

/// Rewrite a v2 naming template as a naming script that places an imported
/// file where the template did. A blank template is v2's default.
///
/// The template's rules carry over: `{name}` and `{track:02d}` holes
/// (names it did not know render nothing), a bracket pair around an empty
/// value disappearing with it, empty folders dropped, a `.` or `..`
/// folder becoming `_`, and the file always ending in `.{ext}`. A folder
/// that renders empty at run time is the one thing a script refuses, so
/// each folder that can is named in the warnings.
pub fn legacy_template_to_script(template: &str) -> LegacyConversion {
    let template = if template.trim().is_empty() {
        DEFAULT_NAMING_TEMPLATE
    } else {
        template
    };
    let mut warnings = Vec::new();
    let segments = template_segments(template);
    let mut keep: Vec<(usize, usize)> = segments
        .iter()
        .map(|(part, _)| (0, part.chars().count()))
        .collect();
    let mut holes: Vec<Option<Piece>> = vec![None; segments.len()];
    for (index, (part, is_token)) in segments.iter().enumerate() {
        if !is_token {
            continue;
        }
        let inner = &part[1..part.len() - 1];
        let (name, format) = inner.split_once(':').unwrap_or((inner, ""));
        let value = legacy_value(name);
        if value.is_none() {
            push_once(
                &mut warnings,
                if name == "genre" {
                    "{genre} was always empty for imports, so it is left out.".to_owned()
                } else {
                    format!("{{{name}}} is not a name the template knew, so it is left out.")
                },
            );
        }
        let numeric = matches!(name, "track" | "disc");
        let never_empty = numeric || matches!(name, "ext" | "initial");
        let group = if never_empty {
            None
        } else {
            template_empty_group(&segments, index)
        };
        let source = match (value, group) {
            (None, _) => None,
            (Some(value), None) if numeric && !format.is_empty() => {
                Some(match number_spec(format, &mut warnings) {
                    Some(spec) => format!("{{{value}:{spec}}}"),
                    None => format!("{{{value}}}"),
                })
            }
            (Some(value), None) => Some(format!("{{{value}}}")),
            (Some(value), Some((before_start, after_end))) => {
                let before: String = segments[index - 1].0.chars().skip(before_start).collect();
                let after: String = segments[index + 1].0.chars().take(after_end).collect();
                Some(format!(
                    "{{conditional(is_empty({value}), \"\", concat({}, {value}, {}))}}",
                    script_string(&before),
                    script_string(&after),
                ))
            }
        };
        if let Some((before_start, after_end)) = group {
            keep[index - 1].1 = keep[index - 1].1.min(before_start);
            keep[index + 1].0 = keep[index + 1].0.max(after_end);
        }
        holes[index] = source.map(|source| Piece::Hole {
            source,
            ext: name == "ext" && format.is_empty(),
            often_empty: OFTEN_EMPTY_NAMES.contains(&name),
            label: part.clone(),
        });
    }

    // Folders, split on the template's own slashes; empty ones go.
    let mut components: Vec<Vec<Piece>> = vec![Vec::new()];
    for (index, (part, is_token)) in segments.iter().enumerate() {
        if *is_token {
            if let (Some(hole), Some(current)) = (holes[index].take(), components.last_mut()) {
                current.push(hole);
            }
            continue;
        }
        let (start, end) = keep[index];
        let text: String = part
            .chars()
            .skip(start)
            .take(end.saturating_sub(start))
            .collect();
        for (n, chunk) in text.split('/').enumerate() {
            if n > 0 {
                components.push(Vec::new());
            }
            if !chunk.is_empty()
                && let Some(current) = components.last_mut()
            {
                current.push(Piece::Text(chunk.to_owned()));
            }
        }
    }
    components.retain(|pieces| !pieces.is_empty());
    for pieces in &mut components {
        let literal_only = pieces.iter().all(|piece| matches!(piece, Piece::Text(_)));
        if literal_only && pieces_source(pieces).trim_matches([' ', '.']).is_empty() {
            *pieces = vec![Piece::Text("_".to_owned())];
        }
    }
    for pieces in &components {
        // Spaces and dots are trimmed off a name, and `{ext}` alone is no
        // name, so `{year}.{ext}` is empty without a year too.
        let may_vanish = pieces.iter().all(|piece| match piece {
            Piece::Text(text) => text.trim_matches([' ', '.']).is_empty(),
            Piece::Hole {
                ext, often_empty, ..
            } => *ext || *often_empty,
        });
        let names: Vec<&str> = pieces
            .iter()
            .filter_map(|piece| match piece {
                Piece::Hole {
                    label,
                    often_empty: true,
                    ..
                } => Some(label.as_str()),
                _ => None,
            })
            .collect();
        if may_vanish && !names.is_empty() {
            warnings.push(format!(
                "A folder or file name made only of {} is empty for a release without it, and such an import stops with an error.",
                names.join(" and ")
            ));
        }
    }

    // The file always ends in `.{ext}`.
    if components.is_empty() {
        components.push(Vec::new());
    }
    if let Some(last) = components.last_mut() {
        if let Some(Piece::Text(text)) = last.last_mut() {
            let trimmed = text.trim_end_matches([' ', '.']).len();
            text.truncate(trimmed);
            if text.is_empty() {
                last.pop();
            }
        }
        let ends_with_ext = matches!(
            last.as_slice(),
            [.., Piece::Text(text), Piece::Hole { ext: true, .. }] if text.ends_with('.')
        );
        if !ends_with_ext {
            let literal_ext = match last.last() {
                Some(Piece::Text(text)) => text
                    .rsplit_once('.')
                    .map(|(_, ext)| ext.to_lowercase())
                    .filter(|ext| !ext.is_empty()),
                _ => None,
            };
            if last.is_empty() {
                last.push(Piece::Text("_".to_owned()));
            }
            let source = match literal_ext {
                Some(ext) => format!(
                    "{{conditional(equals(ext, {}), \"\", concat(\".\", ext))}}",
                    script_string(&ext)
                ),
                None => ".{ext}".to_owned(),
            };
            last.push(Piece::Hole {
                source,
                ext: false,
                often_empty: false,
                label: String::new(),
            });
        }
    }
    let script = components
        .iter()
        .map(|pieces| pieces_source(pieces))
        .collect::<Vec<_>>()
        .join("/");
    LegacyConversion { script, warnings }
}

fn push_once(warnings: &mut Vec<String>, warning: String) {
    if !warnings.contains(&warning) {
        warnings.push(warning);
    }
}

/// The template's `02d`-style number format as a script writes it;
/// `None` for one that rendered the plain number.
fn number_spec(format: &str, warnings: &mut Vec<String>) -> Option<String> {
    let spec = format.strip_suffix('d').unwrap_or(format);
    let mut width = spec.trim_start_matches('0').parse::<usize>().unwrap_or(0);
    if width > 64 {
        push_once(
            warnings,
            format!("A number width of {width} is cut to 64, the widest a script allows."),
        );
        width = 64;
    }
    if width == 0 {
        return None;
    }
    Some(if spec.starts_with('0') {
        format!("0{width}d")
    } else {
        format!("{width}d")
    })
}

/// The template's literal and `{name}` segments, read as the template
/// engine read them: braces holding nothing stay literal.
fn template_segments(template: &str) -> Vec<(String, bool)> {
    let chars: Vec<char> = template.chars().collect();
    let mut out = Vec::new();
    let mut literal_start = 0;
    let mut index = 0;
    while index < chars.len() {
        if chars[index] != '{' {
            index += 1;
            continue;
        }
        let mut end = index + 1;
        while end < chars.len() && chars[end] != '{' && chars[end] != '}' {
            end += 1;
        }
        if end >= chars.len() {
            break;
        }
        if chars[end] == '{' {
            index = end;
            continue;
        }
        if end == index + 1 {
            index = end + 1;
            continue;
        }
        out.push((chars[literal_start..index].iter().collect(), false));
        out.push((chars[index..=end].iter().collect(), true));
        index = end + 1;
        literal_start = index;
    }
    out.push((chars[literal_start..].iter().collect(), false));
    out
}

/// For a value between two literals, the bracket pair around it that the
/// template dropped with an empty value: (start of the opening bracket and
/// the spaces before it, end of the closing bracket), in characters.
/// Nested brackets kept theirs.
fn template_empty_group(segments: &[(String, bool)], token: usize) -> Option<(usize, usize)> {
    if token == 0 || token + 1 >= segments.len() {
        return None;
    }
    let (before, before_token) = &segments[token - 1];
    let (after, after_token) = &segments[token + 1];
    if *before_token || *after_token {
        return None;
    }
    let before: Vec<char> = before.chars().collect();
    let after: Vec<char> = after.chars().collect();
    let opening = before.iter().rposition(|ch| !ch.is_whitespace())?;
    if let Some(outer) = before[..opening].iter().rposition(|ch| !ch.is_whitespace())
        && matches!(before[outer], '(' | '[' | '{')
    {
        return None;
    }
    let closing_char = match before[opening] {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        _ => return None,
    };
    let closing = after.iter().position(|ch| !ch.is_whitespace())?;
    if after[closing] != closing_char {
        return None;
    }
    if let Some(outer) = after[closing + 1..]
        .iter()
        .position(|ch| !ch.is_whitespace())
        && matches!(after[closing + 1 + outer], ')' | ']' | '}')
    {
        return None;
    }
    let mut start = opening;
    while start > 0 && before[start - 1].is_whitespace() {
        start -= 1;
    }
    Some((start, closing + 1))
}

#[cfg(test)]
#[path = "presets_tests.rs"]
mod tests;
