use super::*;
use crate::import::naming;
use crate::management::settings::validate_naming_language;
use crate::matching::model::{CreditedArtist, ReleaseMedium};
use crate::matching::{Release, ReleaseTrack};
use crate::tags::read::HeaderInfo;
use droppedneedle_kernel::runtime_config::secret_sections::DEFAULT_NAMING_SCRIPT;

fn credit(id: &str, name: &str) -> CreditedArtist {
    CreditedArtist {
        id: id.to_owned(),
        name: name.to_owned(),
        sort_name: None,
        join: String::new(),
        disambiguation: None,
    }
}

/// The release and track each table input names: Portishead's "Sour
/// Times" (disc 1, track 3, 1994) with one thing changed.
fn input(label: &str) -> (Release, ReleaseTrack, &'static str) {
    let mut release = Release {
        release_group_id: "rg-id".to_owned(),
        title: "Dummy".to_owned(),
        artists: vec![credit("aa-id", "Portishead")],
        date: Some("1994-08-22".to_owned()),
        original_date: Some("1994-08-22".to_owned()),
        media: vec![ReleaseMedium {
            position: 1,
            track_count: 11,
            ..ReleaseMedium::default()
        }],
        ..Release::default()
    };
    let mut track = ReleaseTrack {
        title: "Sour Times".to_owned(),
        artists: vec![credit("ta-id", "Portishead")],
        disc: 1,
        position: 3,
        ..ReleaseTrack::default()
    };
    let mut format = "flac";
    match label {
        "no_year" => {
            release.date = None;
            release.original_date = None;
        }
        "original" => {
            release.date = Some("2009-03-01".to_owned());
            release.original_date = Some("1991-10-14".to_owned());
        }
        "unsafe" => track.title = "AC/DC: Live?".to_owned(),
        "con" => release.title = "CON".to_owned(),
        "dots" => release.title = "..".to_owned(),
        "long228" => track.title = "é".repeat(114),
        "long260" => track.title = "x".repeat(260),
        "disc2" => {
            track.disc = 2;
            track.position = 12;
        }
        "beatles" => {
            release.artists = vec![credit("aa-id", "The Beatles")];
            track.artists = vec![credit("ta-id", "The Beatles")];
        }
        "mp3" => format = "mp3",
        "etc" => track.title = "Etc.".to_owned(),
        _ => {}
    }
    (release, track, format)
}

const INPUTS: &[&str] = &[
    "plain", "no_year", "original", "unsafe", "con", "dots", "long228", "disc2", "beatles", "mp3",
    "etc",
];

/// Every template against every input: the path the template engine
/// gave, except where a comment names a known difference. D2: a value
/// ending in a dot before an added `.{ext}` keeps its dot, and a file
/// name that is only dots stops the import. CUT: names are cut at 240
/// bytes, not 252. `{LONG}` is a 228-byte title.
const TABLE: &[(&str, [Option<&str>; 11])] = &[
    (
        "{albumartist}/{album} ({year})/{disc:02d}{track:02d} {title}.{ext}",
        [
            Some("Portishead/Dummy (1994)/0103 Sour Times.flac"),
            Some("Portishead/Dummy/0103 Sour Times.flac"),
            Some("Portishead/Dummy (1991)/0103 Sour Times.flac"),
            Some("Portishead/Dummy (1994)/0103 AC_DC_ Live_.flac"),
            Some("Portishead/CON (1994)/0103 Sour Times.flac"),
            Some("Portishead/(1994)/0103 Sour Times.flac"),
            Some("Portishead/Dummy (1994)/0103 {LONG}.flac"),
            Some("Portishead/Dummy (1994)/0212 Sour Times.flac"),
            Some("The Beatles/Dummy (1994)/0103 Sour Times.flac"),
            Some("Portishead/Dummy (1994)/0103 Sour Times.mp3"),
            Some("Portishead/Dummy (1994)/0103 Etc..flac"),
        ],
    ),
    (
        "{albumartist}/{album} ({year})/{track:02d} {title}",
        [
            Some("Portishead/Dummy (1994)/03 Sour Times.flac"),
            Some("Portishead/Dummy/03 Sour Times.flac"),
            Some("Portishead/Dummy (1991)/03 Sour Times.flac"),
            Some("Portishead/Dummy (1994)/03 AC_DC_ Live_.flac"),
            Some("Portishead/CON (1994)/03 Sour Times.flac"),
            Some("Portishead/(1994)/03 Sour Times.flac"),
            Some("Portishead/Dummy (1994)/03 {LONG}.flac"),
            Some("Portishead/Dummy (1994)/12 Sour Times.flac"),
            Some("The Beatles/Dummy (1994)/03 Sour Times.flac"),
            Some("Portishead/Dummy (1994)/03 Sour Times.mp3"),
            Some("Portishead/Dummy (1994)/03 Etc..flac"), // D2
        ],
    ),
    (
        "{albumartist}/{album}/{track} {title}",
        [
            Some("Portishead/Dummy/3 Sour Times.flac"),
            Some("Portishead/Dummy/3 Sour Times.flac"),
            Some("Portishead/Dummy/3 Sour Times.flac"),
            Some("Portishead/Dummy/3 AC_DC_ Live_.flac"),
            Some("Portishead/_CON/3 Sour Times.flac"),
            Some("Portishead/_/3 Sour Times.flac"),
            Some("Portishead/Dummy/3 {LONG}.flac"),
            Some("Portishead/Dummy/12 Sour Times.flac"),
            Some("The Beatles/Dummy/3 Sour Times.flac"),
            Some("Portishead/Dummy/3 Sour Times.mp3"),
            Some("Portishead/Dummy/3 Etc..flac"), // D2
        ],
    ),
    (
        "{initial}/{albumartist}/[{year}] {album}/{disc:02d}-{track:02d} {title}.{ext}",
        [
            Some("P/Portishead/[1994] Dummy/01-03 Sour Times.flac"),
            Some("P/Portishead/Dummy/01-03 Sour Times.flac"),
            Some("P/Portishead/[1991] Dummy/01-03 Sour Times.flac"),
            Some("P/Portishead/[1994] Dummy/01-03 AC_DC_ Live_.flac"),
            Some("P/Portishead/[1994] CON/01-03 Sour Times.flac"),
            Some("P/Portishead/[1994]/01-03 Sour Times.flac"),
            Some("P/Portishead/[1994] Dummy/01-03 {LONG}.flac"),
            Some("P/Portishead/[1994] Dummy/02-12 Sour Times.flac"),
            Some("B/The Beatles/[1994] Dummy/01-03 Sour Times.flac"),
            Some("P/Portishead/[1994] Dummy/01-03 Sour Times.mp3"),
            Some("P/Portishead/[1994] Dummy/01-03 Etc..flac"),
        ],
    ),
    (
        "{artist}/{album}",
        [
            Some("Portishead/Dummy.flac"),
            Some("Portishead/Dummy.flac"),
            Some("Portishead/Dummy.flac"),
            Some("Portishead/Dummy.flac"),
            Some("Portishead/_CON.flac"),
            None, // D2: no name before the extension
            Some("Portishead/Dummy.flac"),
            Some("Portishead/Dummy.flac"),
            Some("The Beatles/Dummy.flac"),
            Some("Portishead/Dummy.mp3"),
            Some("Portishead/Dummy.flac"),
        ],
    ),
    (
        "{genre}/{albumartist}/{album}/{title}.{ext}",
        [
            Some("Portishead/Dummy/Sour Times.flac"),
            Some("Portishead/Dummy/Sour Times.flac"),
            Some("Portishead/Dummy/Sour Times.flac"),
            Some("Portishead/Dummy/AC_DC_ Live_.flac"),
            Some("Portishead/_CON/Sour Times.flac"),
            Some("Portishead/_/Sour Times.flac"),
            Some("Portishead/Dummy/{LONG}.flac"),
            Some("Portishead/Dummy/Sour Times.flac"),
            Some("The Beatles/Dummy/Sour Times.flac"),
            Some("Portishead/Dummy/Sour Times.mp3"),
            Some("Portishead/Dummy/Etc..flac"),
        ],
    ),
    (
        "{musicbrainz_id}/{artist_mbid}/{title}.flac",
        [
            Some("rg-id/aa-id/Sour Times.flac"),
            Some("rg-id/aa-id/Sour Times.flac"),
            Some("rg-id/aa-id/Sour Times.flac"),
            Some("rg-id/aa-id/AC_DC_ Live_.flac"),
            Some("rg-id/aa-id/Sour Times.flac"),
            Some("rg-id/aa-id/Sour Times.flac"),
            Some("rg-id/aa-id/{LONG}.flac"),
            Some("rg-id/aa-id/Sour Times.flac"),
            Some("rg-id/aa-id/Sour Times.flac"),
            Some("rg-id/aa-id/Sour Times.flac.mp3"),
            Some("rg-id/aa-id/Etc..flac"),
        ],
    ),
    (
        "{albumartist}/{album} {} }/{year:04d} {title}",
        [
            Some("Portishead/Dummy {} }/1994 Sour Times.flac"),
            Some("Portishead/Dummy {} }/Sour Times.flac"),
            Some("Portishead/Dummy {} }/1991 Sour Times.flac"),
            Some("Portishead/Dummy {} }/1994 AC_DC_ Live_.flac"),
            Some("Portishead/CON {} }/1994 Sour Times.flac"),
            Some("Portishead/{} }/1994 Sour Times.flac"),
            Some("Portishead/Dummy {} }/1994 {LONG}.flac"),
            Some("Portishead/Dummy {} }/1994 Sour Times.flac"),
            Some("The Beatles/Dummy {} }/1994 Sour Times.flac"),
            Some("Portishead/Dummy {} }/1994 Sour Times.mp3"),
            Some("Portishead/Dummy {} }/1994 Etc..flac"), // D2
        ],
    ),
    (
        "./{albumartist}/{album}/",
        [
            Some("_/Portishead/Dummy.flac"),
            Some("_/Portishead/Dummy.flac"),
            Some("_/Portishead/Dummy.flac"),
            Some("_/Portishead/Dummy.flac"),
            Some("_/Portishead/_CON.flac"),
            None, // D2: no name before the extension
            Some("_/Portishead/Dummy.flac"),
            Some("_/Portishead/Dummy.flac"),
            Some("_/The Beatles/Dummy.flac"),
            Some("_/Portishead/Dummy.mp3"),
            Some("_/Portishead/Dummy.flac"),
        ],
    ),
    (
        "{albumartist}/{{year}}/{title}",
        [
            Some("Portishead/{1994}/Sour Times.flac"),
            Some("Portishead/Sour Times.flac"),
            Some("Portishead/{1991}/Sour Times.flac"),
            Some("Portishead/{1994}/AC_DC_ Live_.flac"),
            Some("Portishead/{1994}/Sour Times.flac"),
            Some("Portishead/{1994}/Sour Times.flac"),
            Some("Portishead/{1994}/{LONG}.flac"),
            Some("Portishead/{1994}/Sour Times.flac"),
            Some("The Beatles/{1994}/Sour Times.flac"),
            Some("Portishead/{1994}/Sour Times.mp3"),
            Some("Portishead/{1994}/Etc..flac"), // D2
        ],
    ),
    (
        "{year}/{albumartist}/{title}.{ext}",
        [
            Some("1994/Portishead/Sour Times.flac"),
            Some("Portishead/Sour Times.flac"),
            Some("1991/Portishead/Sour Times.flac"),
            Some("1994/Portishead/AC_DC_ Live_.flac"),
            Some("1994/Portishead/Sour Times.flac"),
            Some("1994/Portishead/Sour Times.flac"),
            Some("1994/Portishead/{LONG}.flac"),
            Some("1994/Portishead/Sour Times.flac"),
            Some("1994/The Beatles/Sour Times.flac"),
            Some("1994/Portishead/Sour Times.mp3"),
            Some("1994/Portishead/Etc..flac"),
        ],
    ),
    (
        "{albumartist}/{album} - {date}/{track:2} \"{title}\" \\ x.{ext}",
        [
            Some("Portishead/Dummy -/3 _Sour Times_ _ x.flac"),
            Some("Portishead/Dummy -/3 _Sour Times_ _ x.flac"),
            Some("Portishead/Dummy -/3 _Sour Times_ _ x.flac"),
            Some("Portishead/Dummy -/3 _AC_DC_ Live__ _ x.flac"),
            Some("Portishead/CON -/3 _Sour Times_ _ x.flac"),
            Some("Portishead/-/3 _Sour Times_ _ x.flac"),
            Some("Portishead/Dummy -/3 _{LONG}_ _.flac"), // CUT
            Some("Portishead/Dummy -/12 _Sour Times_ _ x.flac"),
            Some("The Beatles/Dummy -/3 _Sour Times_ _ x.flac"),
            Some("Portishead/Dummy -/3 _Sour Times_ _ x.mp3"),
            Some("Portishead/Dummy -/3 _Etc._ _ x.flac"),
        ],
    ),
];

/// v2 templates converted to scripts place files where the template
/// did: every [`TABLE`] row, a 260-byte title cut 12 bytes shorter than
/// the template cut it, and v2's default template as the default script.
#[test]
fn legacy_templates_place_files_as_v2_did() {
    let long = "é".repeat(114);
    for (template, expected) in TABLE {
        let converted = legacy_template_to_script(template);
        validate_naming_language(&converted.script, "converted").expect(template);
        for (label, expected) in INPUTS.iter().zip(expected) {
            let (release, track, format) = input(label);
            let rendered = naming::render(
                &converted.script,
                &naming::variables(&release, &track, format, &HeaderInfo::default()),
                "/music",
            )
            .ok();
            let expected = expected.map(|path| path.replace("{LONG}", &long));
            assert_eq!(rendered, expected, "{template} with {label}");
        }
    }

    // A 260-byte title: the x's the template engine kept, 12 more than
    // the script's 240-byte cut keeps.
    const CUTS: &[(&str, &str, usize)] = &[
        (
            "{albumartist}/{album} ({year})/{track:02d} {title}",
            "Portishead/Dummy (1994)/03 ",
            244,
        ),
        (
            "{albumartist}/{album} ({year})/{disc:02d}{track:02d} {title}.{ext}",
            "Portishead/Dummy (1994)/0103 ",
            242,
        ),
        (
            "{initial}/{albumartist}/[{year}] {album}/{disc:02d}-{track:02d} {title}.{ext}",
            "P/Portishead/[1994] Dummy/01-03 ",
            241,
        ),
        (
            "{genre}/{albumartist}/{album}/{title}.{ext}",
            "Portishead/Dummy/",
            247,
        ),
    ];
    let (release, track, format) = input("long260");
    let variables = naming::variables(&release, &track, format, &HeaderInfo::default());
    for (template, folders, template_kept) in CUTS {
        let script = legacy_template_to_script(template).script;
        assert_eq!(
            naming::render(&script, &variables, "/music").expect(template),
            format!("{folders}{}.flac", "x".repeat(template_kept - 12)),
            "long title with {template}"
        );
    }

    assert_eq!(
        legacy_template_to_script(DEFAULT_NAMING_TEMPLATE),
        LegacyConversion {
            script: DEFAULT_NAMING_SCRIPT.to_owned(),
            warnings: Vec::new(),
        },
        "default template"
    );
    assert_eq!(
        legacy_template_to_script(" ").script,
        DEFAULT_NAMING_SCRIPT,
        "blank template"
    );
}

#[test]
fn four_presets_default_backward_compat_and_revision_stability() {
    let fresh = initial_settings();
    assert_eq!(fresh.preset_catalog_version, PRESET_CATALOG_VERSION);
    assert_eq!(
        fresh.default_profile_id,
        NAMES_FOLDERS_AND_MISSING_TAGS_PROFILE_ID
    );
    assert_eq!(fresh.profiles.len(), 4);
    assert!(
        fresh
            .profiles
            .iter()
            .any(|p| p.id == NAMES_AND_FOLDERS_PROFILE_ID
                && !p.metadata.enabled
                && !p.genres.enabled)
    );
    assert!(
        fresh
            .profiles
            .iter()
            .any(|p| p.id == TAG_FILES_ONLY_PROFILE_ID
                && p.artwork.embedded_enabled
                && !p.organization.rename_enabled
                && !p.organization.move_enabled)
    );
    assert!(fresh.profiles.iter().any(|p| p.id == EVERYTHING_PROFILE_ID
        && p.artwork.use_edition_cover
        && p.enrichment.lyrics.enabled
        && p.enrichment.replaygain.enabled));

    // Legacy Picard & Complete origins still diff cleanly.
    let mut old_picard = picard_style_organizer_profile();
    old_picard.preset_version = Some(1);
    old_picard.genres.enabled = false;
    let diff = preset_diff(&old_picard);
    assert!(diff.differs);
    assert!(diff.changed_groups.contains(&"genres".to_owned()));
    assert!(diff.version_upgrade_groups.contains(&"genres".to_owned()));

    let mut old_complete = complete_library_organizer_profile();
    old_complete.preset_version = Some(1);
    old_complete.enrichment.lyrics.enabled = false;
    let cdiff = preset_diff(&old_complete);
    assert!(cdiff.differs);
    assert!(cdiff.changed_groups.contains(&"enrichment".to_owned()));
    assert!(
        cdiff
            .version_upgrade_groups
            .contains(&"enrichment".to_owned())
    );

    // Migrating a v2 install keeps existing profiles, default_profile_id, and root_assignments untouched.
    let mut legacy = LibraryManagement {
        schema_version: MANAGEMENT_SCHEMA_VERSION,
        preset_catalog_version: 2,
        default_profile_id: PICARD_ORGANIZER_PROFILE_ID.to_owned(),
        profiles: vec![
            picard_style_organizer_profile(),
            complete_library_organizer_profile(),
        ],
        ..LibraryManagement::default()
    };
    migrate_presets(&mut legacy);
    assert_eq!(legacy.preset_catalog_version, PRESET_CATALOG_VERSION);
    assert_eq!(legacy.default_profile_id, PICARD_ORGANIZER_PROFILE_ID);
    assert_eq!(legacy.profiles.len(), 6);

    // Optional fields with skip_serializing_if keep profile_revision byte-identical when default.
    let base = picard_style_organizer_profile();
    let json = serde_json::to_value(&base).expect("serialize");
    assert!(json["identity"].get("unmatched_albums").is_none());
    assert!(json["organization"].get("path_rules").is_none());
    assert!(json["metadata"].get("normalize_tags").is_none());
}
