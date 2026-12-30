//! Library Management settings: profiles, presets, naming and tagging
//! scripts, revisions, impact classification, activation health, and
//! profile sharing.
//!
//! The profile service over the `library_management` section and
//! works on the section types directly. All content revisions (settings,
//! profile, script, naming-policy) hash byte-compatibly with v2
//! (ASCII-escaped canonical JSON), so migrated activations and CAS tokens
//! keep working. Golden vectors minted from v2 pin this in the settings
//! tests.
//!
//! Scripts are validated by compiling them with `management::script`, the
//! compiler management runs them with, then checking the settings rules
//! (path shape, known variables and targets, append gates) over the
//! result. Imports compile every script and saves compile new and edited
//! ones; a stored script the compiler refuses is kept and fails per item.

use droppedneedle_kernel::runtime_config::settings_error::SettingsError;
pub(crate) use normalize::validate_genre_limits;
pub(crate) use normalize::validate_path_compatibility;
pub use normalize::{
    complete_fields, migration_carry, migration_carry_with_roots, normalize,
    validate_preset_provenance,
};
pub(crate) use script::{
    LanguageFault, check_naming_language, check_tagging_language, compile_checked_naming,
    compile_checked_path_rule_condition, naming_variables, tagging_variables,
    validate_naming_language, validate_path_rule_condition,
};

mod activation;
mod bundle;
mod impact;
mod normalize;
mod presets;
mod retired;
mod revision;
mod script;
pub mod service;

pub use activation::{
    ActivationHealth, activation_health, activation_is_current, activation_is_current_for_root,
    migration_carry_applies_for_root, pin_naming_scripts, pin_profile, validate_root_assignments,
};
pub use bundle::{
    EncodedProfileBundle, MAX_MANAGEMENT_NAME_LENGTH, MAX_PROFILE_BUNDLE_BYTES,
    MAX_PROFILE_SHARE_CODE_CHARS, MaterializedProfileBundle, PROFILE_BUNDLE_FORMAT,
    PROFILE_BUNDLE_MIME_TYPE, PROFILE_BUNDLE_VERSION, PROFILE_PREVIEW_NAMESPACE,
    PROFILE_SHARE_CODE_PREFIX, ParsedProfileBundle, PortableDocument, PortablePayload,
    PortableProfile, PortableScript, ProfileImportWarning, export_profile_bundle,
    materialize_profile_bundle, parse_profile_bundle, preview_materialized_profile,
    profile_aspects, profile_bundle_filename, profile_import_warnings, resolve_import_names,
    unique_import_name,
};
pub use impact::{
    ChangeImpact, DriftKind, active_automatic, classify, classify_assignment_drift, classify_drift,
    classify_overrides_drift, classify_roots_drift, scope_payload,
};
pub use presets::{
    COMPLETE_LIBRARY_ORGANIZER_PROFILE_ID, EVERYTHING_PROFILE_ID, LEGACY_DEFAULT_SIDECAR_PATTERNS,
    LegacyConversion, MANAGED_FIELDS, MANAGEMENT_SCHEMA_VERSION, ManagedFieldSpec,
    NAMES_AND_FOLDERS_PROFILE_ID, NAMES_FOLDERS_AND_MISSING_TAGS_PROFILE_ID,
    PICARD_MULTI_DISC_NAMING_SCRIPT_ID, PICARD_MULTI_DISC_NAMING_SOURCE, PICARD_NAMING_SCRIPT_ID,
    PICARD_ORGANIZER_PRESET_VERSION, PICARD_ORGANIZER_PROFILE_ID, PICARD_STANDARD_NAMING_SOURCE,
    PRESET_CATALOG_VERSION, PRESET_DIFF_GROUPS, PresetDiff, TAG_FILES_ONLY_PROFILE_ID,
    builtin_preset_catalog, complete_library_organizer_profile, current_picard_preset_scripts,
    everything_profile, initial_settings, legacy_template_to_script, managed_field,
    migrate_presets, names_and_folders_profile, names_folders_and_missing_tags_profile,
    picard_style_organizer_profile, preset_diff, preset_profile_for_origin,
    sidecar_default_history, tag_files_only_profile, unique_preset_name,
};
pub use revision::{
    naming_policy_revision, naming_script_revision, profile_revision, settings_revision,
    tagging_script_revision,
};

/// A caller fault with a v2 message (400).
fn invalid(message: &str) -> SettingsError {
    SettingsError::InvalidInput {
        message: message.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use droppedneedle_kernel::runtime_config::sections::{GenreAlias, GenreCasing};

    #[test]
    fn default_new_genre_fields_preserve_profile_revision_and_bundle_roundtrip() {
        let mut settings = initial_settings();
        let baseline_profile = settings.profiles[0].clone();
        let baseline_rev = profile_revision(&baseline_profile);

        // Default values for collapse_subgenres, casing, and single-target alias targets
        // must omit cleanly from JSON so existing profile revisions stay byte-identical.
        let json = serde_json::to_value(&baseline_profile.genres).expect("serialize genres");
        assert!(json.get("collapse_subgenres").is_none());
        assert!(json.get("casing").is_none());

        let mut single_alias = baseline_profile.clone();
        single_alias.genres.aliases = vec![GenreAlias {
            source: "hip-hop".to_owned(),
            target: "hip hop".to_owned(),
            targets: vec!["hip hop".to_owned()],
        }];
        settings.profiles[0] = single_alias;
        normalize(&mut settings).expect("normalize single target");
        let after_norm = settings
            .profiles
            .iter()
            .find(|p| p.id == baseline_profile.id)
            .expect("profile");
        assert!(after_norm.genres.aliases[0].targets.is_empty());
        let alias_json =
            serde_json::to_value(&after_norm.genres.aliases[0]).expect("serialize alias");
        assert!(alias_json.get("targets").is_none());

        // Explicit default keys in an imported .dnprofile document are accepted cleanly.
        let exported = export_profile_bundle(
            &baseline_profile,
            &settings.naming_scripts,
            &settings.tagging_scripts,
        )
        .expect("export baseline");
        let mut doc: serde_json::Value =
            serde_json::from_str(&exported.document).expect("parse exported json");
        doc["payload"]["profile"]["genres"]["collapse_subgenres"] = serde_json::json!(false);
        doc["payload"]["profile"]["genres"]["casing"] = serde_json::json!("vocabulary");
        doc["payload"]["profile"]["genres"]["aliases"] = serde_json::json!([
            { "source": "prog", "target": "progressive rock", "targets": [] }
        ]);
        // Recompute checksum over modified payload.
        let payload_canonical = serde_json::to_string(&doc["payload"]).expect("canonical");
        use sha2::{Digest, Sha256};
        let digest = hex::encode(Sha256::digest(payload_canonical.as_bytes()));
        doc["checksum"] = serde_json::json!(format!("sha256:{digest}"));
        let parsed =
            parse_profile_bundle(&serde_json::to_string(&doc).expect("doc json")).expect("parse");
        assert!(!parsed.payload.profile.genres.collapse_subgenres);
        assert_eq!(
            parsed.payload.profile.genres.casing,
            GenreCasing::Vocabulary
        );

        // Multi-target aliases, collapse_subgenres, and casing roundtrip cleanly and widen drift.
        let mut custom = baseline_profile.clone();
        custom.genres.collapse_subgenres = true;
        custom.genres.casing = GenreCasing::TitleCase;
        custom.genres.aliases = vec![GenreAlias {
            source: "Pop-Rock".to_owned(),
            target: "Rock".to_owned(),
            targets: vec!["Rock".to_owned(), "Pop Rock".to_owned()],
        }];
        assert_ne!(profile_revision(&custom), baseline_rev);
        assert_eq!(
            classify_drift(&baseline_profile, &custom),
            DriftKind::Widening
        );
        assert_eq!(
            classify_drift(&custom, &{
                let mut narrower = custom.clone();
                narrower.genres.collapse_subgenres = false;
                narrower
            }),
            DriftKind::Narrowing
        );
        let custom_bundle =
            export_profile_bundle(&custom, &settings.naming_scripts, &settings.tagging_scripts)
                .expect("export custom");
        let reparsed = parse_profile_bundle(&custom_bundle.share_code).expect("parse share code");
        assert!(reparsed.payload.profile.genres.collapse_subgenres);
        assert_eq!(
            reparsed.payload.profile.genres.casing,
            GenreCasing::TitleCase
        );
        assert_eq!(
            reparsed.payload.profile.genres.aliases[0].targets,
            vec!["Rock".to_owned(), "Pop Rock".to_owned()]
        );

        // Stored load keeps-first on legacy duplicate alias collisions; API save rejects them.
        let mut dup = initial_settings();
        let target_id = dup.profiles[0].id.clone();
        dup.profiles[0].genres.aliases = vec![
            GenreAlias {
                source: "Pop  Rock".to_owned(),
                target: "Rock".to_owned(),
                targets: Vec::new(),
            },
            GenreAlias {
                source: "pop rock".to_owned(),
                target: "Pop".to_owned(),
                targets: Vec::new(),
            },
        ];
        assert!(normalize(&mut dup.clone()).is_err());
        normalize::normalize_stored(&mut dup).expect("stored keep-first dedupe");
        let deduped = dup
            .profiles
            .iter()
            .find(|p| p.id == target_id)
            .expect("profile");
        assert_eq!(deduped.genres.aliases.len(), 1);
        assert_eq!(deduped.genres.aliases[0].target, "Rock");

        // API save rejects conflicting `target` vs `targets[0]`.
        let mut conflict = initial_settings();
        conflict.profiles[0].genres.aliases = vec![GenreAlias {
            source: "Pop Rock".to_owned(),
            target: "Pop".to_owned(),
            targets: vec!["Rock".to_owned(), "Pop Rock".to_owned()],
        }];
        assert!(normalize(&mut conflict).is_err());
    }
}
