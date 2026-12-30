//! Library Management: the profile routes (create, export, import
//! preview, import) over HTTP, profile sharing against the golden bundle,
//! refusal of malformed bundles and of bundles shared from v2, and stored
//! sections and profiles read as they were.

use crate::common;

use std::path::PathBuf;

use droppedneedle_kernel::runtime_config::sections::{
    DEFAULT_SIDECAR_PATTERNS, LibraryManagement, LibraryManagementProfile, NamingScript,
    TaggingScript,
};
use droppedneedle_library::management::settings::{
    export_profile_bundle, initial_settings, migrate_presets, normalize, parse_profile_bundle,
    preview_materialized_profile,
};

fn fixture(name: &str) -> String {
    let path: PathBuf = [
        env!("CARGO_MANIFEST_DIR"),
        "tests",
        "fixtures",
        "settings",
        name,
    ]
    .iter()
    .collect();
    std::fs::read_to_string(&path).expect("golden fixture reads")
}

/// The profile input the golden bundle was exported from. Section
/// defaults fill the rest, so this also pins the defaults a bundle
/// carries.
fn golden_profile_input() -> serde_json::Value {
    serde_json::json!({
        "id": "11111111-1111-4111-8111-111111111111",
        "name": "Golden Export",
        "description": "Café test — unicode ✓",
        "revision": "abc123",
        "metadata": {
            "enabled": true,
            "tagging_script_ids": ["22222222-2222-4222-8222-222222222222"],
            "fields": [
                {"field": "title", "mode": "replace", "clear_when_canonical_missing": true}
            ]
        },
        "organization": {
            "rename_enabled": true,
            "move_enabled": true,
            "naming_script_id": "33333333-3333-4333-8333-333333333333",
            "multi_disc_naming_script_id": null
        },
        "artwork": {"external_enabled": true},
        "enrichment": {"lyrics": {"enabled": true, "preserve_existing": false}}
    })
}

fn golden_profile() -> LibraryManagementProfile {
    serde_json::from_value(golden_profile_input()).expect("golden input deserializes")
}

fn golden_naming() -> Vec<NamingScript> {
    vec![
        serde_json::from_value(serde_json::json!({
            "id": "33333333-3333-4333-8333-333333333333",
            "name": "Standard",
            "source": "{title}"
        }))
        .expect("naming script deserializes"),
    ]
}

fn golden_tagging() -> Vec<TaggingScript> {
    vec![
        serde_json::from_value(serde_json::json!({
            "id": "22222222-2222-4222-8222-222222222222",
            "name": "Tag",
            "source": "set genre = \"Rock\""
        }))
        .expect("tagging script deserializes"),
    ]
}

/// A shared profile comes back as it left: the document and the share
/// code parse to the same hash, and the imported profile carries the
/// same settings and scripts under its new ids.
#[test]
fn a_bundle_round_trips() {
    let profile = golden_profile();
    let bundle = export_profile_bundle(&profile, &golden_naming(), &golden_tagging())
        .expect("golden profile exports");
    assert_eq!(
        bundle.bundle_hash,
        "87107295267311f95d15600f4aa04435820544de7c94f92d2016af5891b0d1a4"
    );
    assert_eq!(
        bundle.document,
        fixture("management_bundle_golden.document.txt")
    );
    // Share codes are zlib streams, and zlib builds emit different but
    // equally valid bytes, so the share code pins a round trip to the
    // same hash instead of exact bytes.
    assert!(bundle.share_code.starts_with("DNLP2:"));
    let from_code = parse_profile_bundle(&bundle.share_code).expect("our share code parses");
    let from_document = parse_profile_bundle(&bundle.document).expect("our document parses");
    assert_eq!(from_code.bundle_hash, bundle.bundle_hash);
    assert_eq!(from_document.bundle_hash, bundle.bundle_hash);

    let imported = preview_materialized_profile(&from_code).expect("preview materializes");
    let naming = &imported.naming_scripts[0];
    let tagging = &imported.tagging_scripts[0];
    assert_eq!(
        (naming.name.as_str(), naming.source.as_str()),
        ("Standard", "{title}")
    );
    assert_eq!(
        (tagging.name.as_str(), tagging.source.as_str()),
        ("Tag", "set genre = \"Rock\"")
    );
    let mut expected = profile;
    expected.id = imported.profile.id.clone();
    expected.revision = imported.profile.revision.clone();
    expected.metadata.tagging_script_ids = vec![tagging.id.clone()];
    expected.organization.naming_script_id = naming.id.clone();
    // Import normalizes, as every save does: compare against the same.
    let mut normalized = LibraryManagement {
        default_profile_id: expected.id.clone(),
        profiles: vec![expected],
        naming_scripts: imported.naming_scripts.clone(),
        tagging_scripts: imported.tagging_scripts.clone(),
        ..LibraryManagement::default()
    };
    normalize(&mut normalized).expect("profile normalizes");
    assert_eq!(imported.profile, normalized.profiles[0]);
}

/// The upgrade that adds `*.ttml` to the default sidecar list: a profile
/// still on the 27-pattern default gets the new list, an edited list is
/// left alone, and the stored settings carry the new catalog version.
#[test]
fn the_preset_migration_adds_ttml_only_to_an_unedited_sidecar_list() {
    let owned =
        |patterns: &[&str]| -> Vec<String> { patterns.iter().map(ToString::to_string).collect() };
    let current = owned(&DEFAULT_SIDECAR_PATTERNS);
    let older: Vec<String> = current
        .iter()
        .filter(|pattern| *pattern != "*.ttml")
        .cloned()
        .collect();
    assert_eq!(older.len(), 27);
    let mut edited = older.clone();
    edited.push("*.txt".to_owned());
    let mut settings = initial_settings();
    settings.preset_catalog_version = 1;
    settings.profiles[0].organization.sidecar_patterns = older;
    settings.profiles[1].organization.sidecar_patterns = edited.clone();

    migrate_presets(&mut settings);
    assert_eq!(settings.preset_catalog_version, 3);
    let lists: Vec<&Vec<String>> = settings
        .profiles
        .iter()
        .map(|profile| &profile.organization.sidecar_patterns)
        .collect();
    assert_eq!(lists[0].len(), 28);
    assert!(lists[0].contains(&"*.ttml".to_owned()), "{:?}", lists[0]);
    assert_eq!(*lists[0], current, "the unedited list is the new default");
    assert_eq!(*lists[1], edited, "the edited list is left alone");
}

/// Every malformed import is refused with its documented reason. v2's
/// profile shape is not v3's: a code or a document shared from v2 is
/// refused with one message saying to share it again from v3.
#[test]
fn bad_bundles_are_refused() {
    let golden = fixture("management_bundle_golden.document.txt");
    let code = export_profile_bundle(&golden_profile(), &golden_naming(), &golden_tagging())
        .expect("golden profile exports")
        .share_code;
    let mut unknown_field: serde_json::Value =
        serde_json::from_str(&golden).expect("golden document is JSON");
    unknown_field["payload"]["profile"]["metadata"]["bogus"] = serde_json::json!(1);
    let mut identity_field: serde_json::Value =
        serde_json::from_str(&golden).expect("golden document is JSON");
    identity_field["payload"]["profile"]["id"] = serde_json::json!("x");
    let mut wrong_format: serde_json::Value =
        serde_json::from_str(&golden).expect("golden document is JSON");
    wrong_format["format"] = serde_json::json!("something-else");
    for (input, reason) in [
        (
            unknown_field.to_string(),
            "Unknown or unsupported profile field: metadata.bogus.",
        ),
        (
            identity_field.to_string(),
            "Unknown or unsupported profile field: id.",
        ),
        (
            golden.replacen("Golden Export", "Golden Exporx", 1),
            "checksum does not match",
        ),
        (
            wrong_format.to_string(),
            "not a DroppedNeedle Library Management profile",
        ),
        ("   ".to_owned(), "Paste a profile code"),
        (code[..code.len() / 2].to_owned(), ""),
        ("DNLP2:".to_owned(), "empty or too large"),
    ] {
        let error = parse_profile_bundle(&input).expect_err("refused");
        assert!(format!("{error:?}").contains(reason), "{reason}: {error:?}");
    }

    let mut v2_document: serde_json::Value =
        serde_json::from_str(&golden).expect("golden document is JSON");
    v2_document["version"] = serde_json::json!(1);
    for (label, input) in [
        (
            "v2 share code",
            fixture("management_bundle_v2.share_code.txt"),
        ),
        ("v2 document", v2_document.to_string()),
    ] {
        let error = parse_profile_bundle(&input).expect_err("v2 bundle refused");
        assert_eq!(
            error.to_string(),
            "This profile was shared from DroppedNeedle v2, which v3 cannot read. \
             Share it again from v3.",
            "{label}"
        );
    }
}

/// A section stored before options were removed still reads: a removed
/// key or value, or a field entry no version names, never fails it, the
/// read writes it back without them, what was read saves, and a folder
/// activated against it stays activated, both where the settings page
/// reads it and where automatic management does. A folder whose removed
/// override changed what it does stays stale.
#[test]
fn a_section_from_before_removed_options_keeps_its_activation() {
    use droppedneedle_kernel::runtime_config::sections::{
        LibraryManagement, LibraryManagementRootAssignment, LibraryManagementRootOverrides,
    };
    use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
    use droppedneedle_library::management::settings::service::LibraryManagementService;
    use droppedneedle_library::management::settings::{
        self as lm, PICARD_ORGANIZER_PROFILE_ID, initial_settings,
    };
    use droppedneedle_library::policy::stable_hash;
    use serde_json::{Value, json};
    use std::sync::Arc;

    fn merge(target: &mut Value, extra: Value) {
        for (key, value) in extra.as_object().expect("an object") {
            target[key] = value.clone();
        }
    }
    /// Every removed profile option, none at its old default.
    fn add_removed_options(profile: &mut Value) {
        merge(
            &mut profile["artwork"],
            json!({
                "providers": ["cover_art_archive_release", "local_files"],
                "approved_only": false,
                "download_size": "500",
                "image_types": ["front", "back"],
                "minimum_width": 300,
                "minimum_height": 300,
                "embedded_front_only": false,
                "external_front_only": false,
                "preserve_existing_types": ["back"],
                "external_naming_script_id": null,
                "overwrite_external_files": true
            }),
        );
        profile["metadata"]["format_compatibility"] = json!({
            "id3_version": "2.3",
            "id3v23_join_delimiter": "/",
            "id3_text_encoding": "utf16",
            "remove_id3_from_flac": true,
            "mp3_apev2_policy": "remove",
            "raw_aac_tag_policy": "do_not_write",
            "wav_tag_policy": "riff_info",
            "constrained_genres_primary_only": false
        });
        profile["genres"]["maximum_ancestry_depth"] = json!(2);
        profile["genres"]["lastfm_minimum_weight"] = json!(25);
        profile["genres"]["lastfm_whitelist_only"] = json!(false);
        merge(
            &mut profile["organization"],
            json!({"source_cleanup": "keep", "remove_empty_directories": false}),
        );
        profile["file_behavior"] = json!({
            "preserve_timestamps": false,
            "preserve_permissions": true,
            "strict_capability_gate": false,
            "reject_symlinks": true,
            "validate_written_metadata": false,
            "validate_technical_audio": false
        });
        profile["enrichment"]["lyrics"]["provider"] = json!("lrclib");
        profile["notification"]["refresh_droppedneedle"] = json!(true);
    }

    let mut settings = initial_settings();
    settings.profiles.push(lm::picard_style_organizer_profile());
    let picard = settings
        .profiles
        .iter_mut()
        .find(|profile| profile.id == PICARD_ORGANIZER_PROFILE_ID)
        .expect("picard profile");
    picard.enrichment.lyrics.preserve_existing = true;
    picard.identity.automatic_edition_acceptance_enabled = true;
    let assignment = LibraryManagementRootAssignment {
        root_id: "music".to_owned(),
        profile_id: Some(PICARD_ORGANIZER_PROFILE_ID.to_owned()),
        enabled: true,
        automatic_scan_discovered: true,
        overrides: Some(LibraryManagementRootOverrides {
            move_sidecars: Some(false),
            ..LibraryManagementRootOverrides::default()
        }),
        ..LibraryManagementRootAssignment::default()
    };
    let effective = lm::pin_profile(&settings, &assignment).expect("profile pins");
    let (standard, multi_disc) =
        lm::pin_naming_scripts(&settings, &effective).expect("scripts pin");

    // The folder's effective profile as it was, removed overrides
    // applied, and the pin hashed from it.
    let mut before = serde_json::to_value(&effective).expect("serializes");
    add_removed_options(&mut before);
    before["organization"]["source_cleanup"] = json!("remove_after_confirmed_move");
    before["file_behavior"]["preserve_timestamps"] = json!(true);
    before
        .as_object_mut()
        .expect("an object")
        .remove("revision");

    let mut document = serde_json::to_value(&settings).expect("serializes");
    document["recycle_bin_path"] = json!("/recycle");
    for profile in document["profiles"].as_array_mut().expect("profiles") {
        add_removed_options(profile);
        profile["metadata"]["artist_credits"]["standardization"] = json!("variations");
    }
    let mut stored_assignment = serde_json::to_value(LibraryManagementRootAssignment {
        activation_profile_revision: Some(stable_hash(&before)),
        activation_naming_policy_revision: Some(lm::naming_policy_revision(
            &standard,
            multi_disc.as_ref(),
        )),
        activation_policy_revision: Some("policy".to_owned()),
        activation_preview_token: Some("token".to_owned()),
        activation_preview_hash: Some("hash".to_owned()),
        activation_confirmed_at: Some(1.0),
        ..assignment
    })
    .expect("serializes");
    merge(
        &mut stored_assignment["overrides"],
        json!({
            "source_cleanup": "remove_after_confirmed_move",
            "preserve_timestamps": true,
            "automatic_edition_acceptance_enabled": true
        }),
    );
    document["root_assignments"] = json!([stored_assignment]);

    let current = |settings: &LibraryManagement| {
        lm::activation_is_current(settings, &settings.root_assignments[0], "policy")
    };
    let mut automatic: LibraryManagement =
        serde_json::from_value(document.clone()).expect("the stored section decodes");
    lm::complete_fields(&mut automatic);
    assert!(current(&automatic), "current where automatic work reads it");

    // The same folder, but its own edition acceptance was off: it now
    // follows the profile, so its activation must be confirmed again.
    let mut differing = document.clone();
    let edition_off = &mut differing["root_assignments"][0];
    edition_off["overrides"]["automatic_edition_acceptance_enabled"] = json!(false);
    let mut before_off = before.clone();
    before_off["identity"]
        .as_object_mut()
        .expect("an object")
        .remove("automatic_edition_acceptance_enabled");
    edition_off["activation_profile_revision"] = json!(stable_hash(&before_off));
    let mut automatic: LibraryManagement =
        serde_json::from_value(differing).expect("the stored section decodes");
    lm::complete_fields(&mut automatic);
    assert!(!current(&automatic), "a changed folder is left stale");

    let dir = common::ScratchDir::new("management-removed-options");
    std::fs::write(
        dir.join("config.json"),
        json!({ "library_management": document }).to_string(),
    )
    .expect("config writes");
    let store = Arc::new(
        ConfigStore::scratch(&dir, Crypto::from_key_bytes(&[7u8; 32]).expect("key"))
            .expect("store opens"),
    );
    let read = LibraryManagementService::new(store)
        .get_settings()
        .expect("the section reads");
    assert!(
        current(&read.settings),
        "current where the settings page reads it"
    );
    let stored: String = rusqlite::Connection::open(dir.join("settings.db"))
        .expect("settings database opens")
        .query_row(
            "SELECT value_json FROM config_sections WHERE key = 'library_management'",
            [],
            |row| row.get(0),
        )
        .expect("the section is stored");
    assert_eq!(read.settings.recycle_bin_path, "/recycle");
    for removed in [
        "file_behavior",
        "approved_only",
        "variations",
        "lastfm_minimum_weight",
        "lastfm_whitelist_only",
    ] {
        assert!(!stored.contains(removed), "{removed} is written back out");
    }

    // A field entry no version names, on fresh settings: the read drops it
    // and writes the section back without it, and what was read saves.
    let mut base = initial_settings();
    base.profiles.push(lm::picard_style_organizer_profile());
    let mut management = serde_json::to_value(base).expect("serializes");
    let fresh_picard = management["profiles"]
        .as_array_mut()
        .expect("profiles")
        .iter_mut()
        .find(|profile| profile["id"] == PICARD_ORGANIZER_PROFILE_ID)
        .expect("picard profile");
    fresh_picard["metadata"]["fields"]
        .as_array_mut()
        .expect("fields")
        .push(json!({"field": "album_mood", "mode": "replace"}));
    let dir = common::ScratchDir::new("management-v2-field");
    std::fs::write(
        dir.join("config.json"),
        json!({ "library_management": management }).to_string(),
    )
    .expect("config writes");
    let store = Arc::new(
        ConfigStore::scratch(&dir, Crypto::from_key_bytes(&[7u8; 32]).expect("key"))
            .expect("store opens"),
    );
    let service = LibraryManagementService::new(store);
    let read = service.get_settings().expect("the section reads");
    let stored: String = rusqlite::Connection::open(dir.join("settings.db"))
        .expect("settings database opens")
        .query_row(
            "SELECT value_json FROM config_sections WHERE key = 'library_management'",
            [],
            |row| row.get(0),
        )
        .expect("the section is stored");
    assert!(
        !stored.contains("album_mood"),
        "the read writes the section back without the field"
    );
    let saved = service
        .save_settings(read.settings, &read.settings_revision)
        .expect("what was read saves");
    let has_unknown = saved
        .settings
        .profiles
        .iter()
        .flat_map(|profile| &profile.metadata.fields)
        .any(|field| field.field == "album_mood");
    assert!(!has_unknown);
}

/// Removing Last.fm as a genre source keeps activated folders stale when
/// genres are enabled and their profile listed `"lastfm"`, auto-repins
/// when genres are disabled, never backfills an emptied source list, and
/// still rejects unknown genre source names.
#[test]
fn lastfm_genre_source_retirement_keeps_affected_folders_stale() {
    use droppedneedle_kernel::runtime_config::sections::{
        GenreManagementSettings, GenreSource, LibraryManagement, LibraryManagementRootAssignment,
    };
    use droppedneedle_library::management::settings::{
        self as lm, PICARD_ORGANIZER_PROFILE_ID, initial_settings,
    };
    use droppedneedle_library::policy::stable_hash;
    use serde_json::{Value, json};

    let build_doc = |genres_enabled: bool, stored_sources: Value| {
        let mut settings = initial_settings();
        settings.profiles.push(lm::picard_style_organizer_profile());
        let picard = settings
            .profiles
            .iter_mut()
            .find(|profile| profile.id == PICARD_ORGANIZER_PROFILE_ID)
            .expect("picard profile");
        picard.enrichment.lyrics.preserve_existing = true;
        picard.identity.automatic_edition_acceptance_enabled = true;
        picard.genres.enabled = genres_enabled;
        let assignment = LibraryManagementRootAssignment {
            root_id: "music".to_owned(),
            profile_id: Some(PICARD_ORGANIZER_PROFILE_ID.to_owned()),
            enabled: true,
            automatic_scan_discovered: true,
            ..LibraryManagementRootAssignment::default()
        };
        let effective = lm::pin_profile(&settings, &assignment).expect("profile pins");
        let (standard, multi_disc) =
            lm::pin_naming_scripts(&settings, &effective).expect("scripts pin");

        let mut before = serde_json::to_value(&effective).expect("serializes");
        before["genres"]["sources"] = stored_sources.clone();
        before["genres"]["lastfm_minimum_weight"] = json!(15);
        before["genres"]["lastfm_whitelist_only"] = json!(false);
        before
            .as_object_mut()
            .expect("an object")
            .remove("revision");

        let mut document = serde_json::to_value(&settings).expect("serializes");
        for profile in document["profiles"].as_array_mut().expect("profiles") {
            if profile["id"] == PICARD_ORGANIZER_PROFILE_ID {
                profile["genres"]["sources"] = stored_sources.clone();
                profile["genres"]["lastfm_minimum_weight"] = json!(15);
                profile["genres"]["lastfm_whitelist_only"] = json!(false);
            }
        }
        let stored_assignment = LibraryManagementRootAssignment {
            activation_profile_revision: Some(stable_hash(&before)),
            activation_naming_policy_revision: Some(lm::naming_policy_revision(
                &standard,
                multi_disc.as_ref(),
            )),
            activation_policy_revision: Some("policy".to_owned()),
            activation_preview_token: Some("token".to_owned()),
            activation_preview_hash: Some("hash".to_owned()),
            activation_confirmed_at: Some(1.0),
            ..assignment
        };
        document["root_assignments"] = json!([stored_assignment]);
        document
    };

    // 1. Enabled genres listing ["musicbrainz", "lastfm"]: drops "lastfm", stays stale.
    let mut mixed: LibraryManagement =
        serde_json::from_value(build_doc(true, json!(["musicbrainz", "lastfm"])))
            .expect("stored section with lastfm decodes");
    lm::complete_fields(&mut mixed);
    let picard = mixed
        .profiles
        .iter()
        .find(|profile| profile.id == PICARD_ORGANIZER_PROFILE_ID)
        .expect("picard profile");
    assert_eq!(picard.genres.sources, vec![GenreSource::Musicbrainz]);
    assert!(
        !lm::activation_is_current(&mixed, &mixed.root_assignments[0], "policy"),
        "enabled genres with lastfm must stay stale"
    );

    // 2. Enabled genres listing ONLY ["lastfm"]: decodes to empty (no auto-backfill), stays stale.
    let mut lastfm_only: LibraryManagement =
        serde_json::from_value(build_doc(true, json!(["lastfm"])))
            .expect("stored section with only lastfm decodes");
    lm::complete_fields(&mut lastfm_only);
    let picard_only = lastfm_only
        .profiles
        .iter()
        .find(|profile| profile.id == PICARD_ORGANIZER_PROFILE_ID)
        .expect("picard profile");
    assert!(
        picard_only.genres.sources.is_empty(),
        "must not auto-backfill sources when lastfm was the only entry"
    );
    assert!(
        !lm::activation_is_current(&lastfm_only, &lastfm_only.root_assignments[0], "policy"),
        "enabled genres with only lastfm must stay stale"
    );

    // 3. Disabled genres listing ["musicbrainz", "lastfm"]: auto-repins cleanly.
    let mut disabled: LibraryManagement =
        serde_json::from_value(build_doc(false, json!(["musicbrainz", "lastfm"])))
            .expect("stored section with disabled genres decodes");
    lm::complete_fields(&mut disabled);
    assert!(
        lm::activation_is_current(&disabled, &disabled.root_assignments[0], "policy"),
        "disabled genres do not change writes and must auto-repin"
    );

    // 4. Unknown genre source strings still fail deserialization.
    let invalid = serde_json::from_value::<GenreManagementSettings>(json!({
        "sources": ["musicbrainz", "not_a_real_source"]
    }));
    assert!(
        invalid.is_err(),
        "non-lastfm unknown genre source must still be rejected"
    );
}

/// An old `config.json`'s recycle bin settings reach Library Management.
/// A bin set in the download policy is Library Management's after the
/// one-time copy, over a path removals never used, and stays through the
/// first read, which seeds the profiles; the policy no longer holds it. A
/// null section holds nothing: a null Library Management still takes the
/// policy's retention, and a null policy loses none.
#[test]
fn config_json_carries_the_recycle_bin() {
    use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
    use droppedneedle_library::management::settings::service::LibraryManagementService;
    use std::sync::Arc;

    for (name, document, moved_bin, days) in [
        (
            "management-moved-bin",
            serde_json::json!({
                "download_policy": { "recycle_bin_path": "/srv/bin", "recycle_retention_days": 12 },
                "library_management": { "recycle_bin_path": "/srv/stale" },
            }),
            Some("/srv/bin"),
            12,
        ),
        (
            "null-policy",
            serde_json::json!({ "download_policy": null }),
            None,
            30,
        ),
        (
            "null-management",
            serde_json::json!({
                "download_policy": { "recycle_retention_days": 365 },
                "library_management": null,
            }),
            None,
            365,
        ),
    ] {
        let dir = common::ScratchDir::new(name);
        std::fs::write(dir.join("config.json"), document.to_string()).expect("config writes");
        let store = Arc::new(
            ConfigStore::scratch(&dir, Crypto::from_key_bytes(&[7u8; 32]).expect("key"))
                .expect("store opens"),
        );
        let read = LibraryManagementService::new(store.clone())
            .get_settings()
            .expect("the section reads");
        assert!(!read.settings_unreadable, "{name}");
        assert_eq!(read.settings.recycle_retention_days, days, "{name}");
        let Some(bin) = moved_bin else {
            continue;
        };
        assert!(
            !read.settings.profiles.is_empty(),
            "{name}: the first read seeds"
        );
        assert_eq!(read.settings.recycle_bin_path, bin, "{name}");
        let policy = store
            .stored_text("download_policy")
            .expect("the policy is stored");
        assert!(!policy.contains("recycle_bin_path"), "{name}: {policy}");
        assert!(
            !policy.contains("recycle_retention_days"),
            "{name}: {policy}"
        );
    }
}

/// Scripts are checked by the compiler management runs them with. A
/// stored script it refuses neither fails the read nor blocks a save that
/// leaves it untouched; a new or edited script it refuses is refused with
/// its line and column, without breaking later saves; a tagging script
/// using `else:` saves, and one that sets a custom tag is refused.
#[test]
fn scripts_validate_with_the_running_compiler() {
    use droppedneedle_kernel::runtime_config::settings_error::SettingsError;
    use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
    use droppedneedle_library::management::settings::initial_settings;
    use droppedneedle_library::management::settings::service::LibraryManagementService;
    use std::sync::Arc;

    let naming = |id: &str, name: &str, source: &str| -> NamingScript {
        serde_json::from_value(serde_json::json!({"id": id, "name": name, "source": source}))
            .expect("script")
    };
    let mut management = initial_settings();
    management.naming_scripts.push(naming(
        "66666666-6666-4666-8666-666666666666",
        "Shouting",
        "{albumartist}/{shout(title)}",
    ));
    let dir = common::ScratchDir::new("management-script-compile");
    let path = dir.join("config.json");
    std::fs::write(
        &path,
        serde_json::json!({ "library_management": management }).to_string(),
    )
    .expect("config writes");
    let store = Arc::new(
        ConfigStore::scratch(&dir, Crypto::from_key_bytes(&[7u8; 32]).expect("key"))
            .expect("store opens"),
    );
    let service = LibraryManagementService::new(store);

    let read = service
        .get_settings()
        .expect("a stored bad script still reads");
    let mut proposed = read.settings;
    proposed.tagging_scripts.push(
        serde_json::from_value(serde_json::json!({
            "id": "77777777-7777-4777-8777-777777777777",
            "name": "Branches",
            "source": "if is_empty(genre):\n  set genre = \"Unknown\"\nelse:\n  set genre = upper(genre)\nend"
        }))
        .expect("script"),
    );
    let saved = service
        .save_settings(proposed, &read.settings_revision)
        .expect("else: saves beside an untouched refused script");

    let refused = |settings: LibraryManagement| {
        let error = service
            .save_settings(settings, &saved.settings_revision)
            .expect_err("the script is refused");
        let SettingsError::InvalidInput { message } = error else {
            panic!("expected a caller fault, got {error:?}");
        };
        message
    };
    let mut edited = saved.settings.clone();
    if let Some(script) = edited
        .naming_scripts
        .iter_mut()
        .find(|script| script.name == "Shouting")
    {
        script.source = "{albumartist}/{album}/{shout(title)}".to_owned();
    }
    assert_eq!(
        refused(edited),
        "Shouting line 1, column 24: Unknown function: shout."
    );
    let mut wide = saved.settings.clone();
    wide.naming_scripts.push(naming(
        "88888888-8888-4888-8888-888888888888",
        "Wide",
        "{track:070000d}",
    ));
    assert_eq!(
        refused(wide),
        "Wide line 1, column 1: Numeric format 070000d is not valid."
    );
    let mut mood = saved.settings.clone();
    mood.tagging_scripts.push(
        serde_json::from_value(serde_json::json!({
            "id": "99999999-9999-4999-8999-999999999999",
            "name": "Mood",
            "source": "set comment = custom.MOOD\nset custom.MOOD = \"x\""
        }))
        .expect("script"),
    );
    assert_eq!(
        refused(mood),
        "Mood line 2, column 1: Custom tags can be read but not written: custom.MOOD."
    );

    service
        .save_settings(saved.settings.clone(), &saved.settings_revision)
        .expect("a later save still works");
}

/// One admin creates a profile, exports it, previews the share code, and
/// imports it back under a new name. Imports never overwrite: the copy
/// lands beside the original, and a stale revision is refused.
#[tokio::test]
async fn profile_export_preview_import_round_trip() {
    use crate::common::auth::{AuthRig, test_principal, with_test_principal};
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use droppedneedle_auth::users::roles::{Role, SessionKind};
    use serde_json::{Value, json};
    use tower::ServiceExt as _;

    let rig = AuthRig::new("settings-profiles").await;
    let admin = rig.seed_user("brenda", Role::Admin).await;
    let settings = crate::common::bundles::settings_closed(&rig.platform);
    let app = with_test_principal(
        droppedneedle::settings::wiring::routes()
            .with_state(settings)
            .into_router(),
        test_principal(&admin.id, Role::Admin, "sess-1", SessionKind::Standard),
    );
    let call = |method: &'static str, uri: String, body: Option<Value>| {
        let app = app.clone();
        async move {
            let mut builder = Request::builder().method(method).uri(uri);
            if body.is_some() {
                builder = builder.header("content-type", "application/json");
            }
            let request = builder
                .body(body.map_or_else(Body::empty, |json| Body::from(json.to_string())))
                .expect("request builds");
            let response = app.oneshot(request).await.expect("router answers");
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body reads");
            let json: Value = serde_json::from_slice(&bytes).expect("body is json");
            (status, json)
        }
    };
    let base = "/api/v3/settings/library-management";

    // First read seeds the presets.
    let (status, seeded) = call("GET", base.to_owned(), None).await;
    assert_eq!(status, StatusCode::OK, "{seeded}");
    assert_eq!(seeded["profiles"].as_array().map(Vec::len), Some(4));
    let revision = seeded["settings_revision"]
        .as_str()
        .expect("revision")
        .to_owned();

    let profile = &seeded["profiles"][0];
    let profile_id = profile["id"].as_str().expect("id").to_owned();
    let profile_name = profile["name"].as_str().expect("name").to_owned();

    let (status, exported) = call(
        "POST",
        format!("{base}/profiles/{profile_id}/export"),
        Some(json!({"expected_settings_revision": revision})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{exported}");
    let share_code = exported["share_code"]
        .as_str()
        .expect("share code")
        .to_owned();
    assert!(share_code.starts_with("DNLP2:"));

    let (status, refused) = call(
        "POST",
        format!("{base}/profile-imports/preview"),
        Some(json!({
            "content": fixture("management_bundle_v2.share_code.txt"),
            "expected_settings_revision": revision,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert!(
        refused["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("shared from DroppedNeedle v2")),
        "{refused}"
    );

    let (status, preview) = call(
        "POST",
        format!("{base}/profile-imports/preview"),
        Some(json!({"content": share_code, "expected_settings_revision": revision})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(
        preview["profile"]["name"],
        format!("{profile_name} (imported)")
    );
    assert_eq!(preview["bundle_hash"], exported["bundle_hash"]);

    let (status, stale) = call(
        "POST",
        format!("{base}/profile-imports"),
        Some(json!({
            "content": share_code,
            "reviewed_bundle_hash": preview["bundle_hash"],
            "name": "Mine again",
            "expected_settings_revision": "stale",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");

    let (status, imported) = call(
        "POST",
        format!("{base}/profile-imports"),
        Some(json!({
            "content": share_code,
            "reviewed_bundle_hash": preview["bundle_hash"],
            "name": "Mine again",
            "expected_settings_revision": revision,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{imported}");
    assert_eq!(imported["profile"]["name"], "Mine again");
    assert_ne!(imported["profile"]["id"], profile_id.as_str());

    let (_, after) = call("GET", base.to_owned(), None).await;
    let names: Vec<&str> = after["profiles"]
        .as_array()
        .expect("profiles")
        .iter()
        .filter_map(|profile| profile["name"].as_str())
        .collect();
    assert!(
        names.contains(&profile_name.as_str()) && names.contains(&"Mine again"),
        "{names:?}"
    );
    assert_eq!(after["settings_revision"], imported["settings_revision"]);
}

// ---------------------------------------------------------------------------
// Profile fields: one name each, completed from the stored shape
// ---------------------------------------------------------------------------

mod fields {
    use std::collections::BTreeMap;

    use droppedneedle_kernel::runtime_config::sections::RelationshipType;
    use droppedneedle_kernel::runtime_config::sections::{
        FieldMode, LibraryManagement, LibraryManagementRootAssignment, ManagedField, TaggingScript,
    };
    use droppedneedle_library::management::enrich::{AlbumExtras, LyricsAnswer};
    use droppedneedle_library::management::planner::Overrides;
    use droppedneedle_library::management::profile::{self, CompiledScripts, FileInput};
    use droppedneedle_library::management::settings::{self as lm, PICARD_ORGANIZER_PROFILE_ID};
    use droppedneedle_library::matching::model::{
        RELATIONS_VERSION, RecordingRelations, ReleaseMedium, ReleaseRelations, RoleCredit,
    };
    use droppedneedle_library::matching::{CreditedArtist, Release, ReleaseTrack};
    use droppedneedle_library::publish::TagDocument;
    use droppedneedle_library::tags::{TagField, picard};

    /// The Picard preset's fields as stored at version 4: alias spellings
    /// beside their fields, `genre` and `publisher` entries, and no entry
    /// of their own for artist sort, the release facts or original date.
    const STORED_V4_FIELDS: &[&str] = &[
        "title",
        "artist",
        "artists",
        "album",
        "albumartist",
        "album_artist",
        "albumartists",
        "album_artists",
        "track_number",
        "track",
        "disc_number",
        "disc",
        "total_tracks",
        "total_discs",
        "year",
        "date",
        "genre",
        "comment",
        "composer",
        "lyricist",
        "conductor",
        "performer",
        "arranger",
        "remixer",
        "producer",
        "publisher",
        "copyright",
        "encoded_by",
        "isrc",
        "barcode",
        "catalog_number",
        "label",
        "media",
        "musicbrainz_recording_id",
        "musicbrainz_release_id",
        "musicbrainz_release_group_id",
        "musicbrainz_artist_id",
        "musicbrainz_album_artist_id",
        "musicbrainz_work_id",
        "acoustid_id",
        "acoustid_fingerprint",
    ];

    fn entry(name: &str, mode: FieldMode) -> ManagedField {
        ManagedField {
            field: name.to_owned(),
            mode,
            clear_when_canonical_missing: false,
        }
    }

    /// Fresh settings whose Picard profile has these fields, stored as
    /// the version 4 preset left them.
    fn stored(fields: Vec<ManagedField>, preserve: &[&str]) -> LibraryManagement {
        let mut settings = lm::initial_settings();
        settings.profiles.push(lm::picard_style_organizer_profile());
        let picard = settings
            .profiles
            .iter_mut()
            .find(|profile| profile.id == PICARD_ORGANIZER_PROFILE_ID)
            .expect("picard preset");
        picard.metadata.fields = fields;
        picard.metadata.preserve_fields = preserve.iter().map(|name| (*name).to_owned()).collect();
        picard.preset_version = Some(4);
        picard.revision = lm::profile_revision(picard);
        settings
    }

    fn stored_v4(preserve: &[&str]) -> LibraryManagement {
        let fields = STORED_V4_FIELDS
            .iter()
            .map(|name| {
                let mode = if name.starts_with("acoustid_") {
                    FieldMode::FillMissing
                } else {
                    FieldMode::Replace
                };
                entry(name, mode)
            })
            .collect();
        stored(fields, preserve)
    }

    fn modes(settings: &LibraryManagement) -> BTreeMap<String, (FieldMode, bool)> {
        settings
            .profiles
            .iter()
            .find(|profile| profile.id == PICARD_ORGANIZER_PROFILE_ID)
            .expect("picard preset")
            .metadata
            .fields
            .iter()
            .map(|field| {
                (
                    field.field.clone(),
                    (field.mode, field.clear_when_canonical_missing),
                )
            })
            .collect()
    }

    fn artist(name: &str, sort: &str) -> CreditedArtist {
        CreditedArtist {
            id: format!("{name}-id"),
            name: name.to_owned(),
            sort_name: Some(sort.to_owned()),
            join: String::new(),
            disambiguation: None,
        }
    }

    /// A release with every fact the Picard tags read.
    fn release() -> Release {
        Release {
            id: "11111111-1111-4111-8111-111111111111".to_owned(),
            release_group_id: "22222222-2222-4222-8222-222222222222".to_owned(),
            title: "The Album".to_owned(),
            artists: vec![artist("The Band", "Band, The")],
            date: Some("2001-02-03".to_owned()),
            original_date: Some("1999".to_owned()),
            country: Some("GB".to_owned()),
            status: Some("Official".to_owned()),
            barcode: Some("5012345678900".to_owned()),
            asin: Some("B000000001".to_owned()),
            primary_type: Some("Album".to_owned()),
            secondary_types: vec!["Live".to_owned()],
            labels: vec!["Label One".to_owned()],
            catalog_numbers: vec!["CAT-1".to_owned()],
            media: vec![ReleaseMedium {
                position: 1,
                format: Some("CD".to_owned()),
                title: Some("The First Disc".to_owned()),
                track_count: 1,
            }],
            tracks: vec![ReleaseTrack {
                id: "33333333-3333-4333-8333-333333333333".to_owned(),
                recording_id: "44444444-4444-4444-8444-444444444444".to_owned(),
                title: "The Song".to_owned(),
                artists: vec![artist("The Singer", "Singer, The")],
                disc: 1,
                position: 1,
                absolute_position: 1,
                isrcs: vec!["GBAAA0100001".to_owned()],
                ..ReleaseTrack::default()
            }],
            ..Release::default()
        }
    }

    /// A file holding older values for some of the fields.
    fn file() -> TagDocument {
        let managed: BTreeMap<String, Vec<String>> = [
            ("title", "Old Title"),
            ("album_artist", "Old Album Artist"),
            ("artist_sort", "Old Sort"),
            ("original_date", "1980"),
            ("copyright", "(c) Someone"),
        ]
        .iter()
        .map(|(name, value)| ((*name).to_owned(), vec![(*value).to_owned()]))
        .collect();
        serde_json::from_value(serde_json::json!({"managed": managed, "custom": {}}))
            .expect("document")
    }

    /// The tags planning gives the file under the Picard profile.
    fn plan(settings: &LibraryManagement) -> BTreeMap<String, Vec<String>> {
        plan_with(settings, &Overrides::default())
    }

    /// [`plan`] with the file's saved tag edits.
    fn plan_with(
        settings: &LibraryManagement,
        overrides: &Overrides,
    ) -> BTreeMap<String, Vec<String>> {
        plan_release(settings, overrides, &release())
    }

    /// [`plan`] for a release whose track MusicBrainz credits an engineer
    /// and a composer.
    fn plan_engineered(settings: &LibraryManagement) -> BTreeMap<String, Vec<String>> {
        let mut release = release();
        let credit = |role: &str, name: &str| RoleCredit {
            role: role.to_owned(),
            relation_type: role.to_owned(),
            name: name.to_owned(),
            artist_id: format!("{name}-id"),
            ..RoleCredit::default()
        };
        let mut relations = ReleaseRelations {
            version: RELATIONS_VERSION,
            ..ReleaseRelations::default()
        };
        relations.tracks.insert(
            release.tracks[0].id.clone(),
            RecordingRelations {
                recording_id: release.tracks[0].recording_id.clone(),
                credits: vec![
                    credit("engineer", "Eve Engineer"),
                    credit("composer", "Cy Composer"),
                ],
                works: Vec::new(),
            },
        );
        release.graft_relations(&relations);
        plan_release(settings, &Overrides::default(), &release)
    }

    fn plan_release(
        settings: &LibraryManagement,
        overrides: &Overrides,
        release: &Release,
    ) -> BTreeMap<String, Vec<String>> {
        let pinned = profile::pin(settings, PICARD_ORGANIZER_PROFILE_ID, None).expect("pinned");
        let scripts = CompiledScripts::new(&pinned);
        let doc = file();
        let plan = profile::plan_tags(
            &pinned,
            &scripts,
            &FileInput {
                release,
                track: &release.tracks[0],
                doc: &doc,
                format: "flac",
                id3v23: false,
                writable: true,
                overrides,
                extras: &AlbumExtras::default(),
                track_id: "track-1",
                lyrics: &LyricsAnswer::Off,
            },
        )
        .unwrap_or_else(|reason| panic!("planned: {reason:?}"));
        plan.desired
    }

    /// The version 4 Picard preset reads as one entry per field, each
    /// writing what it wrote before: the folded spellings, artist sort,
    /// the release facts and original date under their parents' modes,
    /// and the names it never listed off. Planning gives the file every
    /// Picard tag over its own values; ISRC and album artists, which that
    /// profile listed but never wrote, are now written too.
    #[test]
    fn a_stored_profile_completes_and_plans_as_before() {
        let mut settings = stored_v4(&[]);
        // A clear on comment never removed anything, and still does not.
        for field in &mut settings.profiles[0].metadata.fields {
            field.clear_when_canonical_missing |= field.field == "comment";
        }
        lm::normalize(&mut settings).expect("valid");
        let mut fresh = lm::initial_settings();
        fresh.profiles.push(lm::picard_style_organizer_profile());
        let mut expected = modes(&fresh);
        for name in [
            "title_sort",
            "album_sort",
            "work",
            "movement",
            "movement_number",
            "movement_count",
        ] {
            expected.insert(name.to_owned(), (FieldMode::Disabled, false));
        }
        assert_eq!(modes(&settings), expected);

        let mut expected = file().managed.named();
        expected.extend(picard::release_tags(&release(), &release().tracks[0]));
        assert!(expected.contains_key("isrc") && expected.contains_key("album_artists"));
        assert_eq!(plan(&settings), expected);

        // An ISRC saved in the tag editor still wins over the profile's.
        let by_hand = vec!["XXHAND0000001".to_owned()];
        let overrides = Overrides {
            fields: vec![(TagField::Isrc, "replace".to_owned(), by_hand.clone())],
            revision: 1,
        };
        assert_eq!(plan_with(&settings, &overrides)["isrc"], by_hand);
    }

    /// Stored profile shapes complete to the modes and tags they had, so an
    /// upgrade writes no other tags: folded spellings, preserved parents,
    /// merge fields, a clear with no source and older script spellings.
    #[test]
    fn stored_profiles_complete_as_before() {
        // Two spellings of one field: planning applied them in turn, so
        // replace then fill missing wrote the release's value, and still does.
        let mut settings = stored(
            vec![
                entry("album_artist", FieldMode::Replace),
                entry("albumartist", FieldMode::FillMissing),
            ],
            &[],
        );
        lm::normalize(&mut settings).expect("folded spellings: valid");
        assert_eq!(
            modes(&settings).get("album_artist"),
            Some(&(FieldMode::Replace, false)),
            "folded spellings"
        );
        assert!(
            !modes(&settings).contains_key("albumartist"),
            "folded spellings"
        );
        assert_eq!(
            plan(&settings)["album_artist"],
            vec!["The Band".to_owned()],
            "folded spellings"
        );

        // Preserving `artist` and `year` kept artist sort and original
        // date too, and still does.
        let mut settings = stored_v4(&["artist", "year"]);
        lm::normalize(&mut settings).expect("preserved parent: valid");
        let desired = plan(&settings);
        assert_eq!(
            desired["artist_sort"],
            vec!["Old Sort".to_owned()],
            "preserved parent"
        );
        assert_eq!(
            desired["original_date"],
            vec!["1980".to_owned()],
            "preserved parent"
        );
        assert_eq!(
            desired["album_artist"],
            vec!["The Band".to_owned()],
            "preserved parent"
        );

        // A complete profile preserving `album` and `date` keeps only
        // those: the release facts and original date have their own
        // entries now.
        let named = vec!["album".to_owned(), "date".to_owned()];
        let mut settings = lm::initial_settings();
        for profile in &mut settings.profiles {
            profile.metadata.preserve_fields.clone_from(&named);
        }
        lm::normalize(&mut settings).expect("complete profile: valid");
        for profile in &settings.profiles {
            assert_eq!(
                profile.metadata.preserve_fields, named,
                "complete profile: {}",
                profile.name
            );
        }

        // v2's mergeable fields take merge; merge on a field that holds
        // one value is refused.
        let mut settings = stored(
            vec![
                entry("label", FieldMode::Merge),
                entry("release_type", FieldMode::Merge),
            ],
            &[],
        );
        lm::normalize(&mut settings).expect("merge validates");
        assert_eq!(
            modes(&settings).get("release_type"),
            Some(&(FieldMode::Merge, false)),
            "merge fields"
        );
        for field in &mut settings.profiles[0].metadata.fields {
            if field.field == "comment" {
                field.mode = FieldMode::Merge;
            }
        }
        assert!(
            lm::normalize(&mut settings).is_err(),
            "merge on a one-value field"
        );

        // A clear on a field with no source, set once each field had its
        // own entry, survives the completion that adds the newer fields.
        let mut settings = without_other_role_fields(false);
        for profile in &mut settings.profiles {
            for field in &mut profile.metadata.fields {
                if field.field == "comment" {
                    field.mode = FieldMode::Replace;
                    field.clear_when_canonical_missing = true;
                }
            }
        }
        lm::normalize(&mut settings).expect("clear with no source: valid");
        assert_eq!(
            modes(&settings).get("comment"),
            Some(&(FieldMode::Replace, true)),
            "clear with no source"
        );

        // A tagging script that sets the older spellings still validates.
        let mut settings = stored_v4(&[]);
        settings.tagging_scripts.push(
            serde_json::from_value::<TaggingScript>(serde_json::json!({
                "id": "55555555-5555-4555-8555-555555555555",
                "name": "Older names",
                "source": "set albumartist = \"Someone\"\nset publisher = \"Label\""
            }))
            .expect("script"),
        );
        lm::normalize(&mut settings).expect("older script spellings validate");
    }

    /// A folder activated under the stored profile stays activated once
    /// the completed settings are read, and once a client saves the
    /// stored shape back.
    /// Activate the folder `music` under the stored Picard profile.
    fn activate(stored: &mut LibraryManagement) {
        let assignment = LibraryManagementRootAssignment {
            root_id: "music".to_owned(),
            profile_id: Some(PICARD_ORGANIZER_PROFILE_ID.to_owned()),
            enabled: true,
            ..LibraryManagementRootAssignment::default()
        };
        let profile = lm::pin_profile(stored, &assignment).expect("profile");
        let (standard, multi_disc) = lm::pin_naming_scripts(stored, &profile).expect("scripts");
        stored
            .root_assignments
            .push(LibraryManagementRootAssignment {
                activation_profile_revision: Some(lm::profile_revision(&profile)),
                activation_naming_policy_revision: Some(lm::naming_policy_revision(
                    &standard,
                    multi_disc.as_ref(),
                )),
                activation_policy_revision: Some("policy".to_owned()),
                activation_preview_token: Some("token".to_owned()),
                activation_preview_hash: Some("hash".to_owned()),
                activation_confirmed_at: Some(1.0),
                ..assignment
            });
    }

    /// Whether the folder [`activate`] activated is still current.
    fn current(settings: &LibraryManagement) -> bool {
        lm::activation_is_current(settings, &settings.root_assignments[0], "policy")
    }

    #[test]
    fn an_activation_survives_completion() {
        let mut stored = stored_v4(&[]);
        activate(&mut stored);
        assert!(current(&stored));

        let mut read = stored.clone();
        lm::normalize(&mut read).expect("valid");
        assert!(current(&read), "current after a read");

        let mut saved = stored.clone();
        let invalidated =
            lm::migration_carry(&read, &mut saved, PICARD_ORGANIZER_PROFILE_ID).expect("carried");
        lm::normalize(&mut saved).expect("valid");
        assert!(invalidated.is_empty(), "{invalidated:?}");
        assert!(current(&saved), "current after a save");
    }

    /// The fields "Other roles" writes.
    const OTHER_ROLE_FIELDS: [&str; 5] = ["engineer", "mixer", "dj_mixer", "writer", "director"];

    /// Fresh settings whose Picard profile was saved before the "Other
    /// roles" fields: every other field has its own entry, and Other is
    /// ticked or not.
    fn without_other_role_fields(other: bool) -> LibraryManagement {
        let mut settings = lm::initial_settings();
        settings.profiles.push(lm::picard_style_organizer_profile());
        let picard = settings
            .profiles
            .iter_mut()
            .find(|profile| profile.id == PICARD_ORGANIZER_PROFILE_ID)
            .expect("picard preset");
        picard
            .metadata
            .fields
            .retain(|field| !OTHER_ROLE_FIELDS.contains(&field.field.as_str()));
        if !other {
            picard
                .metadata
                .relationships
                .types
                .retain(|kind| *kind != RelationshipType::Other);
        }
        picard.preset_version = Some(5);
        picard.revision = lm::profile_revision(picard);
        settings
    }

    /// The fields "Other roles" writes follow its tick. With Other off they
    /// read as off and the profile plans what it planned before, an
    /// engineer credit included. With Other ticked they read as replace
    /// without clear, so the profile starts writing them, and a folder
    /// activated under it stays current.
    #[test]
    fn other_role_fields_follow_the_other_tick() {
        let stored = without_other_role_fields(false);
        let mut read = stored.clone();
        lm::normalize(&mut read).expect("other off: valid");
        let read_modes = modes(&read);
        for name in OTHER_ROLE_FIELDS {
            assert_eq!(
                read_modes.get(name),
                Some(&(FieldMode::Disabled, false)),
                "other off: {name}"
            );
        }
        let planned = plan_engineered(&read);
        assert_eq!(planned, plan_engineered(&stored), "other off");
        assert!(!planned.contains_key("engineer"), "other off: {planned:?}");

        let mut stored = without_other_role_fields(true);
        activate(&mut stored);
        assert!(current(&stored), "other on");
        let mut read = stored.clone();
        lm::normalize(&mut read).expect("other on: valid");
        let read_modes = modes(&read);
        for name in OTHER_ROLE_FIELDS {
            assert_eq!(
                read_modes.get(name),
                Some(&(FieldMode::Replace, false)),
                "other on: {name}"
            );
        }
        assert!(current(&read), "other on: current after a read");
        assert_eq!(
            plan_engineered(&read)["engineer"],
            vec!["Eve Engineer".to_owned()],
            "other on"
        );
    }
}

/// Purging >1,000 saved originals completes in chunks and sweeps all
/// unreferenced `library_management_blobs` while keeping referenced ones.
#[tokio::test]
async fn purge_chunks_over_1000_baselines_and_sweeps_management_blobs() {
    use droppedneedle_kernel::db::{Db, DbError, Lane};
    use droppedneedle_library::management::restore::{PURGE_CONFIRMATION, PurgeRequest};

    let dir = crate::common::ScratchDir::new("purge-chunked-blobs");
    let db_path = dir.join("app.db");
    crate::common::migrated_db(&db_path);
    let db = Db::open_for_tests(&db_path).unwrap();

    let count = 1_050usize;
    db.write_blocking(Lane::Background, "seed.baselines", |tx| {
        tx.execute(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('admin', 'Admin', 1)",
            [],
        )?;
        tx.execute(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
             VALUES ('ar-1', 'Artist', 'artist', 'person', 1, 1)",
            [],
        )?;
        tx.execute(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
             album_artist_id, grouping_source, created_at, updated_at)
             VALUES ('al-1', 'r-1', 'g-1', 'Album', 'album', 'ar-1', 'automatic', 1, 1)",
            [],
        )?;
        // One already-orphaned management blob and 1,050 referenced ones.
        tx.execute(
            "INSERT INTO library_management_blobs
             (sha256, kind, byte_length, relative_path, created_at)
             VALUES (?1, 'tag_snapshot', 10, 'blobs/orphan.json', 1)",
            [format!("{:064x}", 999_999usize)],
        )?;
        for i in 0..count {
            let track_id = format!("tr-{i}");
            let sha = format!("{i:064x}");
            let rel = format!("Album/track-{i:04}.flac");
            tx.execute(
                "INSERT INTO local_tracks
                 (id, local_album_id, root_id, file_path, relative_path, path_hash,
                  file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                  album_title, album_title_folded, file_format, ingest_source, imported_at,
                  membership_source)
                 VALUES (?1, 'al-1', 'r-1', ?2, ?2, ?1, 100, 1, 's', ?1, ?1, 'Album', 'album',
                         'flac', 'scan', 1, 'automatic')",
                rusqlite::params![track_id, rel],
            )?;
            tx.execute(
                "INSERT INTO library_management_blobs
                 (sha256, kind, byte_length, relative_path, created_at)
                 VALUES (?1, 'tag_snapshot', 32, ?2, 1)",
                rusqlite::params![sha, format!("blobs/{i}.json")],
            )?;
            tx.execute(
                "INSERT INTO library_management_baselines
                 (id, local_track_id, original_root_id, original_relative_path, format,
                  adapter_version, semantic_snapshot_blob_sha256, stat_revision, tag_revision,
                  created_at)
                 VALUES (?1, ?2, 'r-1', ?3, 'flac', '1', ?4, 's', 't', 1)",
                rusqlite::params![format!("mb-{i}"), track_id, rel, sha],
            )?;
            tx.execute(
                "INSERT INTO library_publish_baselines
                 (track_id, blob_sha256, original_root, original_rel, created_at)
                 VALUES (?1, ?2, 'r-1', ?3, 1)",
                rusqlite::params![track_id, sha, rel],
            )?;
            tx.execute(
                "INSERT INTO library_publish_blob_refs (sha256, owner_kind, owner_id)
                 VALUES (?1, 'baseline', ?2)",
                rusqlite::params![sha, track_id],
            )?;
        }
        Ok::<_, DbError>(())
    })
    .unwrap();

    let mut app_config = droppedneedle_kernel::config::AppConfig::with_root(0, &dir);
    app_config.library_db_path = db_path.clone();
    let platform = crate::common::TestPlatform::on(&db, &dir)
        .config(app_config)
        .build()
        .await;
    let (library, _) = crate::common::library::library_at(&platform);
    let services = crate::common::library::services(&library);

    // Sweeping via publish_tick before purge removes ONLY the 1 unreferenced management blob.
    services.publishing.publish_tick().unwrap();
    let blobs_before: i64 = db
        .read_blocking("count.before", |c| {
            Ok::<_, DbError>(c.query_row(
                "SELECT COUNT(*) FROM library_management_blobs",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(blobs_before, count as i64);

    // Full purge clears all >1,000 baselines in chunks and sweeps all management blobs.
    let management = services.management;
    let impact = management.purge_impact().unwrap();
    assert_eq!(impact.baseline_count, count as i64);
    let outcome = management
        .purge(
            PurgeRequest {
                impact_token: impact.impact_token,
                typed_confirmation: PURGE_CONFIRMATION.to_owned(),
                idempotency_key: "purge-1050".to_owned(),
            },
            "admin",
        )
        .unwrap();
    assert_eq!(outcome.purged_baseline_count, count as i64);
    assert_eq!(outcome.detached_reference_count, count as i64);
    assert_eq!(outcome.cleaned_blob_count, count as i64);

    let (pub_left, mgmt_left, blobs_left): (i64, i64, i64) = db
        .read_blocking("count.after", |c| {
            Ok::<_, DbError>((
                c.query_row("SELECT COUNT(*) FROM library_publish_baselines", [], |r| {
                    r.get(0)
                })?,
                c.query_row(
                    "SELECT COUNT(*) FROM library_management_baselines",
                    [],
                    |r| r.get(0),
                )?,
                c.query_row("SELECT COUNT(*) FROM library_management_blobs", [], |r| {
                    r.get(0)
                })?,
            ))
        })
        .unwrap();
    assert_eq!((pub_left, mgmt_left, blobs_left), (0, 0, 0));
}

/// Daily library operational retention prunes >180d terminal rows across
/// chunks while preserving recent rows, active/undoable bundles, referenced
/// jobs/attempts, and user play history.
#[test]
fn operational_retention_prunes_closed_rows_and_preserves_undo_and_plays() {
    use droppedneedle_kernel::db::{Db, DbError, Lane};
    use droppedneedle_library::retention::{RETENTION_DAYS, prune_operational_history};

    const DAY_MS: i64 = 86_400_000;
    let now_ms: i64 = 1_800_000_000_000;
    let old_ms: i64 = now_ms - (RETENTION_DAYS + 10) * DAY_MS;
    let recent_ms: i64 = now_ms - (RETENTION_DAYS - 10) * DAY_MS;
    let ancient_play_ms: i64 = now_ms - 400 * DAY_MS;

    let dir = crate::common::ScratchDir::new("library-retention");
    let db_path = dir.join("app.db");
    crate::common::migrated_db(&db_path);
    let db = Db::open_for_tests(&db_path).unwrap();

    db.write_blocking(Lane::Background, "seed.retention", |tx| {
        tx.execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u-1', 'One', 1);
             INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar-1', 'A', 'a', 'person', 1, 1);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, grouping_source, created_at, updated_at)
               VALUES ('al-1', 'r-1', 'g-1', 'T', 't', 'ar-1', 'automatic', 1, 1);
             INSERT INTO local_tracks
               (id, local_album_id, root_id, file_path, relative_path, path_hash,
                file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                album_title, album_title_folded, file_format, ingest_source, imported_at,
                membership_source)
               VALUES ('tr-1', 'al-1', 'r-1', 'a.flac', 'a.flac', 'h-1', 10, 1, 's', 'A', 'a',
                       'T', 't', 'flac', 'scan', 1, 'automatic');",
        )?;
        // 1. Publish bundles: old settled (prune), old with open sibling (keep),
        //    old with active undo snapshot (keep), old plugin add/delete (keep),
        //    old with active recycle replacement on a sibling output row (keep whole bundle),
        //    recent settled (keep).
        for (bundle, created) in [
            ("b-old-done", old_ms),
            ("b-old-open", old_ms),
            ("b-old-undo", old_ms),
            ("b-old-plugin", old_ms),
            ("b-old-bin", old_ms),
            ("b-recent", recent_ms),
        ] {
            tx.execute(
                "INSERT INTO library_publish_operations (bundle_id, bundle_json, created_at)
                 VALUES (?1, '{}', ?2)",
                rusqlite::params![bundle, created],
            )?;
        }
        for (id, bundle, kind, state) in [
            ("j-old-done", "b-old-done", "audio", "cleaned"),
            ("j-old-open-1", "b-old-open", "audio", "cleaned"),
            ("j-old-open-2", "b-old-open", "audio", "needs_attention"),
            ("j-old-undo", "b-old-undo", "audio", "cleaned"),
            ("j-old-plugin", "b-old-plugin", "add", "cleaned"),
            ("j-old-bin-audio", "b-old-bin", "audio", "cleaned"),
            ("j-old-bin-cover", "b-old-bin", "artwork", "cleaned"),
            ("j-recent", "b-recent", "audio", "cleaned"),
        ] {
            tx.execute(
                "INSERT INTO library_publish_journal
                 (id, bundle_id, kind, dest_root, dest_rel, staged, staged_sha256, state)
                 VALUES (?1, ?2, ?3, 'r-1', 'a.flac', 's', '0', ?4)",
                rusqlite::params![id, bundle, kind, state],
            )?;
        }
        tx.execute(
            "INSERT INTO library_publish_replacements
             (journal_id, replaced_rel, replaced_sha256, recycle_to, recycled_at, expired_at)
             VALUES ('j-old-bin-cover', 'cover.jpg', '0', 'bin/cover.jpg', ?1, NULL)",
            rusqlite::params![old_ms],
        )?;
        tx.execute(
            "INSERT INTO library_publish_snapshots
             (id, bundle_id, track_id, blob_sha256, created_at, expires_at)
             VALUES ('snap-1', 'b-old-undo', 'tr-1', 'sha', ?1, ?2)",
            rusqlite::params![old_ms, now_ms + DAY_MS],
        )?;
        // 2. Operation jobs: old succeeded (prune), old running (keep),
        //    old referenced by catalog_action (keep), old failed with unresolved
        //    needs_attention publish bundle (keep), recent succeeded (keep).
        for (id, state, ts) in [
            ("job-old-done", "succeeded", old_ms),
            ("job-old-running", "running", old_ms),
            ("job-old-ref", "succeeded", old_ms),
            ("job-old-attn-bundle", "failed", old_ms),
            ("job-recent", "succeeded", recent_ms),
        ] {
            tx.execute(
                "INSERT INTO library_operation_jobs
                 (id, kind, state, created_at, updated_at, terminal_at)
                 VALUES (?1, 'library_management', ?2, ?3, ?3, ?3)",
                rusqlite::params![id, state, ts],
            )?;
        }
        tx.execute(
            "INSERT INTO library_operation_work
             (job_id, ordinal, local_album_id, expected_subject_revision, expected_input_revision,
              action, idempotency_key, state, updated_at, bundle_id)
             VALUES ('job-old-attn-bundle', 0, 'al-1', 1, '1', 'apply', 'ik-1', 'failed', ?1, 'b-old-open')",
            rusqlite::params![old_ms],
        )?;
        tx.execute(
            "INSERT INTO library_catalog_actions
             (id, action_kind, local_album_id, operation_job_id, before_json, after_json, created_at)
             VALUES ('ca-1', 'edition_choice', 'al-1', 'job-old-ref', '{}', '{}', ?1)",
            rusqlite::params![old_ms],
        )?;
        // 3. Identification attempts: 520 old unreferenced (prune across 2 chunks),
        //    1 old referenced by album identity (keep), 1 recent (keep).
        for i in 0..520 {
            tx.execute(
                "INSERT INTO library_identification_attempts
                 (id, local_album_id, trigger, input_tag_revision, input_policy_revision,
                  input_file_revision, matcher_version, state, terminal_reason_code,
                  started_at, completed_at)
                 VALUES (?1, 'al-1', 'scan', '1', '1', '1', '1', 'needs_review', 'NO_MATCH', ?2, ?2)",
                rusqlite::params![format!("att-old-{i}"), old_ms],
            )?;
        }
        for (id, ts) in [("att-old-ref", old_ms), ("att-recent", recent_ms)] {
            tx.execute(
                "INSERT INTO library_identification_attempts
                 (id, local_album_id, trigger, input_tag_revision, input_policy_revision,
                  input_file_revision, matcher_version, state, terminal_reason_code,
                  started_at, completed_at)
                 VALUES (?1, 'al-1', 'scan', '1', '1', '1', '1', 'identified', 'EXACT', ?2, ?2)",
                rusqlite::params![id, ts],
            )?;
        }
        tx.execute(
            "INSERT INTO local_album_external_identities
             (local_album_id, provider, release_group_mbid, decision_source, attempt_id, selected_at)
             VALUES ('al-1', 'musicbrainz', 'rg-1', 'automatic', 'att-old-ref', ?1)",
            rusqlite::params![old_ms],
        )?;
        // 4. Ancient user play history (>400d) must NEVER be touched.
        tx.execute(
            "INSERT INTO library_play_history
             (id, user_id, track_name, artist_name, source, played_at)
             VALUES ('play-ancient', 'u-1', 'Song', 'Artist', 'local', ?1)",
            rusqlite::params![ancient_play_ms],
        )?;
        Ok::<_, DbError>(())
    })
    .unwrap();

    let report = prune_operational_history(&db, now_ms).unwrap();
    assert_eq!(report.publish_journal, 1);
    assert_eq!(report.publish_operations, 1);
    assert_eq!(report.operation_jobs, 1);
    assert_eq!(report.identification_attempts, 520);

    let counts: (i64, i64, i64, i64, i64) = db
        .read_blocking("verify.retention", |c| {
            Ok::<_, DbError>((
                c.query_row("SELECT COUNT(*) FROM library_publish_journal", [], |r| {
                    r.get(0)
                })?,
                c.query_row("SELECT COUNT(*) FROM library_publish_operations", [], |r| {
                    r.get(0)
                })?,
                c.query_row("SELECT COUNT(*) FROM library_operation_jobs", [], |r| {
                    r.get(0)
                })?,
                c.query_row(
                    "SELECT COUNT(*) FROM library_identification_attempts",
                    [],
                    |r| r.get(0),
                )?,
                c.query_row("SELECT COUNT(*) FROM library_play_history", [], |r| {
                    r.get(0)
                })?,
            ))
        })
        .unwrap();
    assert_eq!(counts, (7, 5, 4, 2, 1));
}

/// Daily operational retention prunes expired unreferenced metadata snapshots
/// in 100-row chunks using `now_ms`, keeps unexpired / non-expiring rows and
/// rows referenced by album identities (including merged-id siblings) or
/// pending reviews, prunes rows only referenced by non-pending reviews, and
/// stops cleanly between chunks when `go_on` returns `false`.
#[test]
fn operational_retention_prunes_expired_metadata_snapshots_in_chunks() {
    use droppedneedle_kernel::db::{Db, DbError, Lane};
    use droppedneedle_library::retention::{
        prune_operational_history, prune_operational_history_until,
    };

    let now_ms: i64 = 1_800_000_000_000;
    let expired_ms: i64 = now_ms - 60_000;
    let fresh_ms: i64 = now_ms + 60_000;
    let input_hash = "a".repeat(64);
    let hex64 = |n: usize| format!("{n:064x}");

    let dir = crate::common::ScratchDir::new("library-retention-snapshots");
    let db_path = dir.join("app.db");
    crate::common::migrated_db(&db_path);
    let db = Db::open_for_tests(&db_path).unwrap();

    db.write_blocking(Lane::Background, "seed.retention_snapshots", |tx| {
        tx.execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar-1', 'A', 'a', 'person', 1, 1);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, grouping_source, created_at, updated_at)
               VALUES
                 ('al-1', 'r-1', 'g-1', 'One', 'one', 'ar-1', 'automatic', 1, 1),
                 ('al-2', 'r-1', 'g-2', 'Two', 'two', 'ar-1', 'automatic', 1, 1);",
        )?;
        let mut insert_snap = tx.prepare(
            "INSERT INTO library_management_metadata_snapshots
             (id, provider, entity_kind, entity_id, input_hash,
              canonical_payload_json, payload_sha256, fetched_at, expires_at)
             VALUES (?1, 'musicbrainz', 'release', ?2, ?3, '{}', ?4, ?5, ?6)",
        )?;
        // 125 expired unreferenced snapshots -> spans 2 chunks of 100.
        for i in 0..125usize {
            insert_snap.execute(rusqlite::params![
                format!("snap-exp-{i:03}"),
                format!("rel-exp-{i:03}"),
                input_hash,
                hex64(1000 + i),
                expired_ms - 1000,
                Some(expired_ms),
            ])?;
        }
        // Unexpired snapshot (keep).
        insert_snap.execute(rusqlite::params![
            "snap-fresh",
            "rel-fresh",
            input_hash,
            hex64(1),
            now_ms - 1000,
            Some(fresh_ms),
        ])?;
        // Snapshot with expires_at IS NULL (keep).
        insert_snap.execute(rusqlite::params![
            "snap-no-expiry",
            "rel-no-expiry",
            input_hash,
            hex64(2),
            expired_ms - 1000,
            Option::<i64>::None,
        ])?;
        // Expired snapshot referenced by album external identity (case-insensitive)
        // plus a merged-id sibling sharing its payload_sha256 (both keep).
        insert_snap.execute(rusqlite::params![
            "snap-linked-canon",
            "rel-linked-canon",
            input_hash,
            hex64(3),
            expired_ms - 1000,
            Some(expired_ms),
        ])?;
        insert_snap.execute(rusqlite::params![
            "snap-linked-merged",
            "rel-linked-old-merged",
            input_hash,
            hex64(3),
            expired_ms - 1000,
            Some(expired_ms),
        ])?;
        tx.execute(
            "INSERT INTO local_album_external_identities
             (local_album_id, provider, release_group_mbid, release_mbid,
              decision_source, selected_at)
             VALUES ('al-1', 'musicbrainz', 'rg-1', 'REL-LINKED-CANON', 'automatic', ?1)",
            rusqlite::params![expired_ms],
        )?;
        // Expired snapshot referenced by a pending identify review (case-insensitive)
        // plus its merged-id sibling (both keep).
        insert_snap.execute(rusqlite::params![
            "snap-pending-rev",
            "rel-pending-rev",
            input_hash,
            hex64(4),
            expired_ms - 1000,
            Some(expired_ms),
        ])?;
        insert_snap.execute(rusqlite::params![
            "snap-pending-rev-merged",
            "rel-pending-rev-old",
            input_hash,
            hex64(4),
            expired_ms - 1000,
            Some(expired_ms),
        ])?;
        tx.execute(
            "INSERT INTO library_identify_reviews
             (id, local_album_id, reason_code, candidates_json, state, created_at, updated_at)
             VALUES ('rev-pending', 'al-2', 'AMBIGUOUS', ?1, 'pending', ?2, ?2)",
            rusqlite::params![r#"[{"release_mbid":"REL-PENDING-REV"}]"#, expired_ms],
        )?;
        // Expired snapshot referenced only by a dismissed (non-pending) review (prune).
        insert_snap.execute(rusqlite::params![
            "snap-dismissed-rev",
            "rel-dismissed-rev",
            input_hash,
            hex64(5),
            expired_ms - 1000,
            Some(expired_ms),
        ])?;
        tx.execute(
            "INSERT INTO library_identify_reviews
             (id, local_album_id, reason_code, candidates_json, state, created_at, updated_at)
             VALUES ('rev-dismissed', 'al-2', 'AMBIGUOUS', ?1, 'dismissed', ?2, ?2)",
            rusqlite::params![r#"[{"release_mbid":"rel-dismissed-rev"}]"#, expired_ms],
        )?;
        Ok::<_, DbError>(())
    })
    .unwrap();

    let count_snapshots = || -> i64 {
        db.read_blocking("count.snapshots", |c| {
            Ok::<_, DbError>(c.query_row(
                "SELECT COUNT(*) FROM library_management_metadata_snapshots",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap()
    };
    assert_eq!(count_snapshots(), 132);

    // Immediate cancellation stops before deleting anything and reports incomplete.
    let (report, completed) = prune_operational_history_until(&db, now_ms, &|| false).unwrap();
    assert!(!completed);
    assert_eq!(report.expired_metadata_snapshots, 0);
    assert_eq!(report.total(), 0);
    assert_eq!(count_snapshots(), 132);

    // Stopping after the first 100-row snapshot chunk leaves the rest for the next pass.
    let (report, completed) =
        prune_operational_history_until(&db, now_ms, &|| count_snapshots() >= 132).unwrap();
    assert!(!completed);
    assert_eq!(report.expired_metadata_snapshots, 100);
    assert_eq!(report.total(), 100);
    assert_eq!(count_snapshots(), 32);

    // Resuming drains the remaining 26 prunable rows (25 unreferenced + 1 dismissed-review)
    // and reports completion.
    let (report, completed) = prune_operational_history_until(&db, now_ms, &|| true).unwrap();
    assert!(completed);
    assert_eq!(report.expired_metadata_snapshots, 26);
    assert_eq!(report.total(), 26);

    let remaining: Vec<String> = db
        .read_blocking("verify.snapshots", |c| {
            let mut stmt =
                c.prepare("SELECT id FROM library_management_metadata_snapshots ORDER BY id")?;
            let ids = stmt
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            Ok::<_, DbError>(ids)
        })
        .unwrap();
    assert_eq!(
        remaining,
        vec![
            "snap-fresh",
            "snap-linked-canon",
            "snap-linked-merged",
            "snap-no-expiry",
            "snap-pending-rev",
            "snap-pending-rev-merged",
        ]
    );

    // A follow-up pass is a no-op.
    let report = prune_operational_history(&db, now_ms).unwrap();
    assert_eq!(report.expired_metadata_snapshots, 0);
    assert_eq!(report.total(), 0);
}

#[test]
fn unconfirmed_automatic_widening_returns_activation_confirmation_required() {
    use axum::http::StatusCode;
    use droppedneedle_kernel::error::ApiError;
    use droppedneedle_kernel::runtime_config::secret_sections::{
        IdentificationPolicy, LibraryRoot, TypedLibrary,
    };
    use droppedneedle_kernel::runtime_config::sections::LibraryManagementRootAssignment;
    use droppedneedle_kernel::runtime_config::settings_error::{
        ACTIVATION_CONFIRMATION_REQUIRED, SettingsError,
    };
    use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
    use droppedneedle_library::management::settings::initial_settings;
    use droppedneedle_library::management::settings::service::LibraryManagementService;
    use std::sync::Arc;

    let dir = common::ScratchDir::new("management-activation-code");
    let music_dir = dir.join("music");
    std::fs::create_dir_all(&music_dir).expect("music dir");
    let library = TypedLibrary {
        library_roots: vec![LibraryRoot {
            id: "root-music".to_owned(),
            label: "Music".to_owned(),
            path: music_dir.to_string_lossy().into_owned(),
            policy: IdentificationPolicy::Automatic,
            rules: Vec::new(),
        }],
        ..TypedLibrary::default()
    };
    let management = initial_settings();
    std::fs::write(
        dir.join("config.json"),
        serde_json::json!({
            "library_settings": library,
            "library_management": management
        })
        .to_string(),
    )
    .expect("config writes");

    let store = Arc::new(
        ConfigStore::scratch(&dir, Crypto::from_key_bytes(&[9u8; 32]).expect("key"))
            .expect("store opens"),
    );
    let service = LibraryManagementService::new(store);
    let read = service.get_settings().expect("settings read");

    let mut proposed = read.settings;
    proposed.root_assignments = vec![LibraryManagementRootAssignment {
        root_id: "root-music".to_owned(),
        enabled: true,
        automatic_acquisitions: true,
        ..LibraryManagementRootAssignment::default()
    }];

    let err = service
        .save_settings(proposed, &read.settings_revision)
        .expect_err("unconfirmed automatic widening must be refused");
    assert!(
        matches!(err, SettingsError::ActivationConfirmationRequired { .. }),
        "expected ActivationConfirmationRequired, got {err:?}"
    );
    let api_error = ApiError::from(err);
    assert_eq!(api_error.status(), StatusCode::BAD_REQUEST);
    assert_eq!(api_error.code(), ACTIVATION_CONFIRMATION_REQUIRED);
}

/// A service whose stored Library Management settings hold an automatic
/// assignment for `root-gone`, a folder the library no longer has. The
/// library has one folder, `root-music`, which also has an automatic
/// assignment when `live_automatic` is set.
fn service_with_an_assignment_for_a_removed_folder(
    tag: &str,
    live_automatic: bool,
    custom_on_gone: bool,
) -> (
    common::ScratchDir,
    droppedneedle_library::management::settings::service::LibraryManagementService,
) {
    use droppedneedle_kernel::runtime_config::secret_sections::{
        IdentificationPolicy, LibraryRoot, TypedLibrary,
    };
    use droppedneedle_kernel::runtime_config::sections::LibraryManagementRootAssignment;
    use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
    use droppedneedle_library::management::settings::service::LibraryManagementService;
    use std::sync::Arc;

    let dir = common::ScratchDir::new(tag);
    let music_dir = dir.join("music");
    std::fs::create_dir_all(&music_dir).expect("music dir");
    let library = TypedLibrary {
        library_roots: vec![LibraryRoot {
            id: "root-music".to_owned(),
            label: "Music".to_owned(),
            path: music_dir.to_string_lossy().into_owned(),
            policy: IdentificationPolicy::Automatic,
            rules: Vec::new(),
        }],
        ..TypedLibrary::default()
    };
    let automatic = |root_id: &str| LibraryManagementRootAssignment {
        root_id: root_id.to_owned(),
        enabled: true,
        automatic_acquisitions: true,
        ..LibraryManagementRootAssignment::default()
    };
    let mut management = initial_settings();
    let mut gone = automatic("root-gone");
    if custom_on_gone {
        let mut custom = management.profiles[0].clone();
        custom.id = "11111111-1111-4111-8111-111111111111".to_owned();
        custom.name = "Gone folder rules".to_owned();
        custom.preset_origin = None;
        custom.preset_version = None;
        gone.profile_id = Some(custom.id.clone());
        management.profiles.push(custom);
    }
    management.root_assignments = vec![gone];
    if live_automatic {
        management.root_assignments.push(automatic("root-music"));
    }
    std::fs::write(
        dir.join("config.json"),
        serde_json::json!({
            "library_settings": library,
            "library_management": management
        })
        .to_string(),
    )
    .expect("config writes");
    let store = Arc::new(
        ConfigStore::scratch(&dir, Crypto::from_key_bytes(&[9u8; 32]).expect("key"))
            .expect("store opens"),
    );
    (dir, LibraryManagementService::new(store))
}

#[test]
fn a_save_drops_the_assignment_of_a_removed_folder() {
    use droppedneedle_kernel::runtime_config::sections::LibraryManagementRootAssignment;
    use droppedneedle_kernel::runtime_config::settings_error::SettingsError;

    let (_dir, service) =
        service_with_an_assignment_for_a_removed_folder("management-gone-save", false, false);
    let read = service.get_settings().expect("settings read");
    assert_eq!(read.settings.root_assignments.len(), 1);

    // An assignment for an unknown folder that is new is still refused.
    let mut unknown = read.settings.clone();
    unknown
        .root_assignments
        .push(LibraryManagementRootAssignment {
            root_id: "root-never-seen".to_owned(),
            ..LibraryManagementRootAssignment::default()
        });
    for outcome in [
        service
            .preview_impact(unknown.clone(), Some(&read.settings_revision))
            .map(|_| ()),
        service
            .save_settings(unknown, &read.settings_revision)
            .map(|_| ()),
    ] {
        match outcome {
            Err(SettingsError::InvalidInput { message }) => {
                assert!(message.contains("unknown root"), "{message}");
            }
            other => panic!("expected the unknown-root refusal, got {other:?}"),
        }
    }

    // A rule change saves although a removed folder still had an assignment,
    // and the save drops it.
    let mut proposed = read.settings.clone();
    let other_profile = proposed.profiles[0].id.clone();
    assert_ne!(proposed.default_profile_id, other_profile);
    proposed.default_profile_id = other_profile.clone();
    let saved = service
        .save_settings(proposed, &read.settings_revision)
        .expect("a rule change saves");
    assert!(saved.settings.root_assignments.is_empty());
    let reread = service.get_settings().expect("settings read again");
    assert!(reread.settings.root_assignments.is_empty());
    assert_eq!(reread.settings.default_profile_id, other_profile);

    // A custom rule set assigned only to the removed folder can be deleted,
    // and the delete drops the leftover assignment.
    let (_del_dir, del_service) =
        service_with_an_assignment_for_a_removed_folder("management-gone-delete", false, true);
    let del_read = del_service.get_settings().expect("settings read");
    assert_eq!(del_read.settings.root_assignments.len(), 1);
    let custom_id = "11111111-1111-4111-8111-111111111111";
    let deleted = del_service
        .delete_profile(custom_id, &del_read.settings_revision)
        .expect("custom profile assigned only to a removed folder deletes");
    assert!(deleted.settings.root_assignments.is_empty());
    assert!(
        deleted
            .settings
            .profiles
            .iter()
            .all(|profile| profile.id != custom_id)
    );
    let del_reread = del_service.get_settings().expect("settings read again");
    assert!(del_reread.settings.root_assignments.is_empty());
    assert!(
        del_reread
            .settings
            .profiles
            .iter()
            .all(|profile| profile.id != custom_id)
    );
}

#[test]
fn checks_skip_the_assignment_of_a_removed_folder_and_keep_it() {
    use droppedneedle_kernel::runtime_config::settings_error::SettingsError;
    use droppedneedle_library::management::settings::ActivationHealth;

    let (_dir, service) =
        service_with_an_assignment_for_a_removed_folder("management-gone-check", true, false);
    let read = service.get_settings().expect("settings read");
    assert_eq!(read.settings.root_assignments.len(), 2);

    // The folder that is there is still reported; the removed one is not.
    assert_eq!(
        service.activation_health().expect("health reads"),
        ActivationHealth {
            stale_root_ids: vec!["root-music".to_owned()],
            ..ActivationHealth::default()
        }
    );

    // Starting a dry run targeting the removed folder is still refused.
    match service.prepare_activation(read.settings.clone(), "root-gone", &read.settings_revision) {
        Err(SettingsError::InvalidInput { message }) => {
            assert!(message.contains("unknown root"), "{message}");
        }
        other => panic!("expected the unknown-root refusal, got {other:?}"),
    }

    // A widening edit to the default rule set, which both folders follow, is
    // judged without the removed folder: it asks for a dry run of the folder
    // that is there only.
    let mut proposed = read.settings.clone();
    let default_id = proposed.default_profile_id.clone();
    let default_profile = proposed
        .profiles
        .iter_mut()
        .find(|profile| profile.id == default_id)
        .expect("the default profile exists");
    let compatibility = &mut default_profile.organization.compatibility;
    compatibility.replace_spaces_with_underscores = !compatibility.replace_spaces_with_underscores;
    let impact = service
        .preview_impact(proposed, Some(&read.settings_revision))
        .expect("the impact preview skips the removed folder");
    assert!(!impact.stale);
    assert_eq!(impact.current_settings_revision, read.settings_revision);
    assert!(impact.preview_required, "{impact:?}");
    assert_eq!(impact.affected_root_ids, ["root-music"], "{impact:?}");

    // Nothing was dropped: only a save does that.
    let reread = service.get_settings().expect("settings read again");
    assert_eq!(reread.settings.root_assignments.len(), 2);
    assert_eq!(reread.settings_revision, read.settings_revision);
}

#[test]
fn path_rule_multi_disc_template_preserves_revision_and_round_trips_in_bundle() {
    use droppedneedle_kernel::runtime_config::sections::PathRule;
    use droppedneedle_library::management::settings::profile_revision;

    let mut profile = golden_profile();
    profile.organization.path_rules = vec![PathRule {
        id: "rule-live".to_owned(),
        label: "Live".to_owned(),
        condition: "contains(secondary_release_types, \"Live\")".to_owned(),
        template: "Live/{albumartist}/{album}/{track:02d} - {title}.{ext}".to_owned(),
        multi_disc_template: None,
    }];
    let serialized = serde_json::to_value(&profile).expect("serializes");
    assert!(
        serialized["organization"]["path_rules"][0]
            .get("multi_disc_template")
            .is_none(),
        "None multi_disc_template must be omitted to avoid revision churn"
    );
    let rev_without = profile_revision(&profile);

    // Bundle round-trip with `None` omits the field and preserves the rule.
    let bundle_none = export_profile_bundle(&profile, &golden_naming(), &golden_tagging())
        .expect("exports with None");
    assert!(!bundle_none.document.contains("multi_disc_template"));
    let parsed_none = parse_profile_bundle(&bundle_none.document).expect("parses None bundle");
    let mat_none = preview_materialized_profile(&parsed_none).expect("materializes None");
    assert_eq!(mat_none.profile.organization.path_rules.len(), 1);
    assert_eq!(
        mat_none.profile.organization.path_rules[0].multi_disc_template,
        None
    );

    // Bundle round-trip with `Some(...)` preserves the multi-disc template and changes revision.
    profile.organization.path_rules[0].multi_disc_template =
        Some("Live/{albumartist}/{album}/Disc {disc:02d}/{track:02d} - {title}.{ext}".to_owned());
    let rev_with = profile_revision(&profile);
    assert_ne!(rev_without, rev_with);
    let bundle_some = export_profile_bundle(&profile, &golden_naming(), &golden_tagging())
        .expect("exports with Some");
    let parsed_some = parse_profile_bundle(&bundle_some.share_code).expect("parses Some code");
    let mat_some = preview_materialized_profile(&parsed_some).expect("materializes Some");
    assert_eq!(
        mat_some.profile.organization.path_rules[0]
            .multi_disc_template
            .as_deref(),
        Some("Live/{albumartist}/{album}/Disc {disc:02d}/{track:02d} - {title}.{ext}")
    );
}

#[tokio::test]
async fn naming_rules_preview_endpoint_enforces_admin_and_returns_eight_samples() {
    use axum::http::StatusCode;
    use serde_json::json;

    let app = common::TestApp::start("naming-rules-preview-auth").await;
    let url = "/api/v3/settings/library/naming-rules-preview";
    let payload = json!({
        "naming_source": "{albumartist}/{album}/{track:02d} - {title}.{ext}",
        "multi_disc_source": "{albumartist}/{album}/Disc {disc:02d}/{track:02d} - {title}.{ext}",
        "path_rules": [
            {
                "id": "rule-live",
                "label": "Live album",
                "condition": "contains(secondary_release_types, \"Live\")",
                "template": "Live/{albumartist}/{album}/{track:02d} - {title}.{ext}",
                "multi_disc_template": "Live/{albumartist}/{album}/Disc {disc:02d}/{track:02d} - {title}.{ext}"
            }
        ]
    });

    // Unauthenticated -> 401.
    let (status, _) = app.call("POST", url, &[], Some(payload.clone())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Non-admin user -> 403.
    let user = app.login_user("preview-user").await;
    let (status, _) = app
        .call(
            "POST",
            url,
            &[("authorization", user.authorization.as_str())],
            Some(payload.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Admin -> 200 with all 8 release-type samples and Live using multi_disc_template.
    let admin = app.login_admin().await;
    let headers = [("authorization", admin.as_str())];
    let (status, body) = app.call("POST", url, &headers, Some(payload)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let samples = body["samples"].as_array().expect("samples array");
    assert_eq!(samples.len(), 8, "{body}");
    let live = samples
        .iter()
        .find(|s| s["sample"] == "live")
        .expect("live sample");
    assert_eq!(live["matched_rule_index"], 0, "{live}");
    assert_eq!(live["matched_rule_id"], "rule-live", "{live}");
    assert_eq!(live["used_multi_disc"], true, "{live}");
    assert_eq!(
        live["path"],
        "Live/Johnny Cash/At Folsom Prison/Disc 02/01 - Folsom Prison Blues.flac"
    );

    // Invalid compatibility settings -> 400.
    let bad = json!({
        "naming_source": "{albumartist}/{title}.{ext}",
        "compatibility": { "separator_replacement": "/" }
    });
    let (status, _) = app.call("POST", url, &headers, Some(bad)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    app.stop().await;
}

#[tokio::test]
async fn library_management_get_returns_canonical_preset_catalog() {
    use axum::http::StatusCode;
    use droppedneedle_library::management::settings::preset_profile_for_origin;
    use droppedneedle_library::settings_models::BuiltinPresetView;

    let app = common::TestApp::start("management-presets-catalog").await;
    let admin = app.login_admin().await;
    let headers = [("authorization", admin.as_str())];

    let (status, body) = app
        .call("GET", "/api/v3/settings/library-management", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let presets: Vec<BuiltinPresetView> =
        serde_json::from_value(body["presets"].clone()).expect("presets decode");
    let summary: Vec<(&str, bool, bool)> = presets
        .iter()
        .map(|preset| (preset.origin.as_str(), preset.recommended, preset.legacy))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("names_and_folders", false, false),
            ("names_folders_and_missing_tags", true, false),
            ("tag_files_only", false, false),
            ("everything", false, false),
            ("picard_style_organizer", false, true),
            ("complete_library_organizer", false, true),
        ]
    );
    for preset in &presets {
        assert!(!preset.label.is_empty(), "{preset:?}");
        assert!(!preset.summary.is_empty(), "{preset:?}");
        let expected_profile = preset_profile_for_origin(&preset.origin)
            .expect("every catalog origin has a canonical constructor");
        assert_eq!(preset.profile, expected_profile, "{}", preset.origin);
    }

    app.stop().await;
}

#[tokio::test]
async fn classify_drift_enforces_admin_and_matches_impact_classify() {
    use axum::http::StatusCode;
    use droppedneedle_kernel::runtime_config::sections::LibraryManagementRootAssignment;
    use droppedneedle_library::management::settings::{DriftKind, classify};
    use droppedneedle_library::settings_models::LibraryManagementDriftResponse;
    use serde_json::json;

    let app = common::TestApp::start("management-classify-drift").await;
    let admin = app.login_admin().await;
    let admin_headers = [("authorization", admin.as_str())];

    let (status, settings_body) = app
        .call(
            "GET",
            "/api/v3/settings/library-management",
            &admin_headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{settings_body}");
    let rev = settings_body["settings_revision"]
        .as_str()
        .expect("settings revision")
        .to_owned();
    let mut proposed: LibraryManagement =
        serde_json::from_value(settings_body.clone()).expect("settings decode");
    proposed
        .root_assignments
        .push(LibraryManagementRootAssignment {
            root_id: "root-new".to_owned(),
            enabled: true,
            automatic_acquisitions: true,
            ..LibraryManagementRootAssignment::default()
        });
    let payload = json!({
        "settings": proposed,
        "expected_settings_revision": rev,
    });
    let url = "/api/v3/settings/library-management/classify-drift";

    // Unauthenticated -> 401.
    let (status, _) = app.call("POST", url, &[], Some(payload.clone())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Non-admin user -> 403.
    let member = app.login_user("drift-member").await;
    let (status, _) = app
        .call(
            "POST",
            url,
            &[("authorization", member.authorization.as_str())],
            Some(payload.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Read-only admin API key -> 403.
    let (key_status, key_body) = app
        .call(
            "POST",
            "/api/v3/admin/api-keys",
            &admin_headers,
            Some(json!({"name": "ro-drift", "scope": "read_only", "expiry": "never"})),
        )
        .await;
    assert_eq!(key_status, StatusCode::CREATED, "{key_body}");
    let ro_header = format!(
        "Bearer {}",
        key_body["token"].as_str().expect("api key token")
    );
    let (status, _) = app
        .call(
            "POST",
            url,
            &[("authorization", ro_header.as_str())],
            Some(payload.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Admin -> 200 with newly-enabled automatic root classified as widening.
    let (status, body) = app.call("POST", url, &admin_headers, Some(payload)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let resp: LibraryManagementDriftResponse =
        serde_json::from_value(body).expect("drift response decodes");
    assert!(!resp.stale);
    assert_eq!(resp.current_settings_revision, rev);
    assert_eq!(resp.widened_root_ids, vec!["root-new".to_owned()]);
    assert_eq!(resp.roots.len(), 1);
    assert_eq!(resp.roots[0].root_id, "root-new");
    assert_eq!(resp.roots[0].drift, DriftKind::Widening);

    // Stale expected revision flips `stale: true` without failing.
    let stale_payload = json!({
        "settings": proposed,
        "expected_settings_revision": "stale-rev",
    });
    let (status, stale_body) = app
        .call("POST", url, &admin_headers, Some(stale_payload))
        .await;
    assert_eq!(status, StatusCode::OK, "{stale_body}");
    let stale_resp: LibraryManagementDriftResponse =
        serde_json::from_value(stale_body).expect("stale drift decodes");
    assert!(stale_resp.stale);
    assert_eq!(stale_resp.widened_root_ids, vec!["root-new".to_owned()]);

    app.stop().await;

    // Service-level matrix on an active automatic root + a removed root:
    // harmless, narrowing, widening, and removed-root dropping without disk probes.
    let (_dir, service) =
        service_with_an_assignment_for_a_removed_folder("management-drift-matrix", true, false);
    let read = service.get_settings().expect("settings read");

    // 1. Harmless edit (rename profile): no widening, removed root excluded.
    let mut harmless = read.settings.clone();
    harmless.profiles[0].name = "Renamed Profile".to_owned();
    let harmless_drift = service
        .classify_drift(harmless.clone(), Some(&read.settings_revision))
        .expect("harmless drift");
    assert!(!harmless_drift.stale);
    assert!(
        harmless_drift.widened_root_ids.is_empty(),
        "{harmless_drift:?}"
    );
    assert_eq!(harmless_drift.roots.len(), 1, "{harmless_drift:?}");
    assert_eq!(harmless_drift.roots[0].root_id, "root-music");
    assert_eq!(harmless_drift.roots[0].drift, DriftKind::Harmless);

    // 2. Narrowing edit (disable automatic root): narrowing, no widening.
    let mut narrowing = read.settings.clone();
    narrowing
        .root_assignments
        .iter_mut()
        .find(|assignment| assignment.root_id == "root-music")
        .expect("music assignment")
        .automatic_acquisitions = false;
    let narrowing_drift = service
        .classify_drift(narrowing.clone(), Some(&read.settings_revision))
        .expect("narrowing drift");
    assert!(
        narrowing_drift.widened_root_ids.is_empty(),
        "{narrowing_drift:?}"
    );
    assert_eq!(narrowing_drift.roots.len(), 1);
    assert_eq!(narrowing_drift.roots[0].drift, DriftKind::Narrowing);

    // 3. Widening edit (enable lyrics on default profile): matches impact::classify.
    let mut widening = read.settings.clone();
    let default_id = widening.default_profile_id.clone();
    widening
        .profiles
        .iter_mut()
        .find(|profile| profile.id == default_id)
        .expect("default profile")
        .enrichment
        .lyrics
        .enabled = true;
    let widening_drift = service
        .classify_drift(widening.clone(), Some(&read.settings_revision))
        .expect("widening drift");
    assert_eq!(
        widening_drift.widened_root_ids,
        vec!["root-music".to_owned()]
    );
    assert_eq!(widening_drift.roots.len(), 1);
    assert_eq!(widening_drift.roots[0].drift, DriftKind::Widening);
    let mut stored_live = read.settings.clone();
    stored_live
        .root_assignments
        .retain(|a| a.root_id == "root-music");
    let mut widening_live = widening.clone();
    widening_live
        .root_assignments
        .retain(|a| a.root_id == "root-music");
    let impact_verdict = classify(&stored_live, &widening_live, None);
    assert!(impact_verdict.preview_required);
    assert_eq!(
        impact_verdict.affected_root_ids,
        widening_drift.widened_root_ids
    );
}
