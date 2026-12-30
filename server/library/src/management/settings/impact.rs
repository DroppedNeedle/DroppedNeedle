//! Change-impact classification: which automatic roots gain or lose
//! file-writing scope under a candidate settings document.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::activation::{pin_naming_scripts, pin_profile};
use super::revision::{naming_policy_revision, settings_revision};
use droppedneedle_kernel::runtime_config::sections::{
    ArtistCreditSettings, ArtworkManagementSettings, EnrichmentManagementSettings, FieldMode,
    GenreManagementSettings, GenreMode, IdentityManagementSettings, LibraryManagement,
    LibraryManagementProfile, LibraryManagementRootAssignment, LibraryManagementRootOverrides,
    LyricsManagementSettings, ManagedField, MetadataManagementSettings, NamingScript,
    OrganizationManagementSettings, PathCompatibilitySettings, ProfileNotificationSettings,
    RelationshipCreditSettings, ReplayGainManagementSettings, ReplayGainMode, TaggingScript,
    UnmatchedAlbumsPolicy,
};

/// How a settings change affects file-writing scope for an active root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DriftKind {
    /// No write-scope change (identical write behavior).
    Harmless,
    /// Strictly narrows or restricts file-writing scope.
    Narrowing,
    /// Widens or alters file-writing scope in a way that requires confirmation.
    Widening,
}

impl DriftKind {
    /// Combine two independent drift classifications (worst wins).
    pub fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Self::Widening, _) | (_, Self::Widening) => Self::Widening,
            (Self::Narrowing, _) | (_, Self::Narrowing) => Self::Narrowing,
            (Self::Harmless, Self::Harmless) => Self::Harmless,
        }
    }
}

/// Whether an assignment engages automatic work (custom editions excluded:
/// gaining custom-edition automation is always destructive on its own).
pub fn active_automatic(assignment: Option<&LibraryManagementRootAssignment>) -> bool {
    assignment.is_some_and(|assignment| {
        assignment.enabled
            && (assignment.automatic_acquisitions
                || assignment.automatic_drop_imports
                || assignment.automatic_scan_discovered)
    })
}

/// Scope payload for impact diffing: the effective profile minus
/// identity/notification, plus the naming/tagging script revisions it
/// pins. Missing scripts resolve to None (compare-equal), never fail.
pub fn scope_payload(
    settings: &LibraryManagement,
    assignment: &LibraryManagementRootAssignment,
) -> serde_json::Value {
    let mut payload = match pin_profile(settings, assignment) {
        Ok(effective) => serde_json::to_value(&effective).unwrap_or(serde_json::Value::Null),
        Err(_) => serde_json::Value::Null,
    };
    if let Some(map) = payload.as_object_mut() {
        for field in [
            "id",
            "name",
            "description",
            "preset_origin",
            "preset_version",
            "revision",
            "notification",
        ] {
            map.remove(field);
        }
    }
    let naming: BTreeMap<&str, &NamingScript> = settings
        .naming_scripts
        .iter()
        .map(|script| (script.id.as_str(), script))
        .collect();
    let tagging: BTreeMap<&str, &TaggingScript> = settings
        .tagging_scripts
        .iter()
        .map(|script| (script.id.as_str(), script))
        .collect();
    let (naming_id, multi_id, tagging_ids) = match pin_profile(settings, assignment) {
        Ok(effective) => (
            Some(effective.organization.naming_script_id.clone()),
            effective.organization.multi_disc_naming_script_id.clone(),
            effective.metadata.tagging_script_ids.clone(),
        ),
        Err(_) => (None, None, Vec::new()),
    };
    if let Some(map) = payload.as_object_mut() {
        map.insert(
            "_naming_script_revision".to_owned(),
            naming_id
                .and_then(|id| naming.get(id.as_str()))
                .map(|script| serde_json::Value::String(script.revision.clone()))
                .unwrap_or(serde_json::Value::Null),
        );
        map.insert(
            "_multi_disc_naming_script_revision".to_owned(),
            multi_id
                .and_then(|id| naming.get(id.as_str()))
                .map(|script| serde_json::Value::String(script.revision.clone()))
                .unwrap_or(serde_json::Value::Null),
        );
        map.insert(
            "_naming_policy_revision".to_owned(),
            match pin_profile(settings, assignment)
                .ok()
                .and_then(|effective| pin_naming_scripts(settings, &effective).ok())
            {
                Some((standard, multi_disc)) => serde_json::Value::String(naming_policy_revision(
                    &standard,
                    multi_disc.as_ref(),
                )),
                None => serde_json::Value::Null,
            },
        );
        map.insert(
            "_tagging_script_revisions".to_owned(),
            serde_json::Value::Array(
                tagging_ids
                    .iter()
                    .map(|id| {
                        tagging
                            .get(id.as_str())
                            .map(|script| serde_json::Value::String(script.revision.clone()))
                            .unwrap_or(serde_json::Value::Null)
                    })
                    .collect(),
            ),
        );
    }
    payload
}

/// Turning a capability flag off (`true -> false`) narrows; turning it on widens.
fn bool_disable_narrows(old: bool, new: bool) -> DriftKind {
    match (old, new) {
        (a, b) if a == b => DriftKind::Harmless,
        (true, false) => DriftKind::Narrowing,
        (false, true) => DriftKind::Widening,
        _ => DriftKind::Widening,
    }
}

/// Turning a safety/guard flag on (`false -> true`) narrows; turning it off widens.
fn bool_enable_narrows(old: bool, new: bool) -> DriftKind {
    match (old, new) {
        (a, b) if a == b => DriftKind::Harmless,
        (false, true) => DriftKind::Narrowing,
        (true, false) => DriftKind::Widening,
        _ => DriftKind::Widening,
    }
}

/// Any change widens.
fn eq_or_widening<T: PartialEq>(old: &T, new: &T) -> DriftKind {
    if old == new {
        DriftKind::Harmless
    } else {
        DriftKind::Widening
    }
}

fn field_mode_rank(mode: FieldMode) -> u8 {
    match mode {
        FieldMode::Disabled | FieldMode::Preserve => 0,
        FieldMode::FillMissing => 1,
        FieldMode::Merge => 2,
        FieldMode::Replace => 3,
    }
}

fn genre_mode_rank(mode: GenreMode) -> u8 {
    match mode {
        GenreMode::FillMissing => 0,
        GenreMode::Merge => 1,
        GenreMode::Replace => 2,
    }
}

fn replaygain_mode_rank(mode: ReplayGainMode) -> u8 {
    match mode {
        ReplayGainMode::Preserve => 0,
        ReplayGainMode::FillMissing => 1,
        ReplayGainMode::Replace => 2,
    }
}

fn ordered_subset<T: PartialEq>(candidate: &[T], original: &[T]) -> bool {
    let kept: Vec<&T> = original
        .iter()
        .filter(|value| candidate.contains(value))
        .collect();
    candidate.len() == kept.len() && candidate.iter().zip(kept.iter()).all(|(a, b)| a == *b)
}

fn ordered_subset_drift<T: PartialEq>(old: &[T], new: &[T]) -> DriftKind {
    if old == new {
        DriftKind::Harmless
    } else if ordered_subset(new, old) {
        DriftKind::Narrowing
    } else {
        DriftKind::Widening
    }
}

fn classify_metadata_drift(
    old: &MetadataManagementSettings,
    new: &MetadataManagementSettings,
) -> DriftKind {
    let MetadataManagementSettings {
        enabled: old_enabled,
        fields: old_fields,
        artist_credits: old_artist_credits,
        relationships: old_relationships,
        tagging_script_ids: old_tagging_script_ids,
        preserve_fields: old_preserve_fields,
        scrub_unmanaged_tags: old_scrub,
        preserve_embedded_art_during_scrub: old_preserve_art,
        normalize_tags: old_normalize_tags,
    } = old;
    let MetadataManagementSettings {
        enabled: new_enabled,
        fields: new_fields,
        artist_credits: new_artist_credits,
        relationships: new_relationships,
        tagging_script_ids: new_tagging_script_ids,
        preserve_fields: new_preserve_fields,
        scrub_unmanaged_tags: new_scrub,
        preserve_embedded_art_during_scrub: new_preserve_art,
        normalize_tags: new_normalize_tags,
    } = new;

    let mut drift = DriftKind::Harmless;
    drift = drift.combine(bool_disable_narrows(*old_enabled, *new_enabled));
    drift = drift.combine(bool_disable_narrows(*old_scrub, *new_scrub));
    drift = drift.combine(bool_enable_narrows(*old_preserve_art, *new_preserve_art));
    drift = drift.combine(bool_disable_narrows(
        *old_normalize_tags,
        *new_normalize_tags,
    ));
    drift = drift.combine(eq_or_widening(
        old_tagging_script_ids,
        new_tagging_script_ids,
    ));

    // Artist credits (exhaustive).
    let ArtistCreditSettings {
        standardization: old_std,
        translate_names: old_trans,
        preferred_locales: old_locales,
    } = old_artist_credits;
    let ArtistCreditSettings {
        standardization: new_std,
        translate_names: new_trans,
        preferred_locales: new_locales,
    } = new_artist_credits;
    drift = drift.combine(eq_or_widening(old_std, new_std));
    drift = drift.combine(eq_or_widening(old_trans, new_trans));
    drift = drift.combine(eq_or_widening(old_locales, new_locales));

    // Relationships (exhaustive).
    let RelationshipCreditSettings {
        enabled: old_rel_enabled,
        types: old_rel_types,
    } = old_relationships;
    let RelationshipCreditSettings {
        enabled: new_rel_enabled,
        types: new_rel_types,
    } = new_relationships;
    drift = drift.combine(bool_disable_narrows(*old_rel_enabled, *new_rel_enabled));
    drift = drift.combine(ordered_subset_drift(old_rel_types, new_rel_types));

    // Preserve fields: adding preserved fields narrows writes.
    let old_preserved: BTreeSet<&str> = old_preserve_fields.iter().map(String::as_str).collect();
    let new_preserved: BTreeSet<&str> = new_preserve_fields.iter().map(String::as_str).collect();
    let preserve_drift = if old_preserved == new_preserved {
        DriftKind::Harmless
    } else if new_preserved.is_superset(&old_preserved) {
        DriftKind::Narrowing
    } else {
        DriftKind::Widening
    };
    drift = drift.combine(preserve_drift);

    // Managed fields (exhaustive per field).
    let old_map: BTreeMap<&str, (FieldMode, bool)> = old_fields
        .iter()
        .map(
            |ManagedField {
                 field,
                 mode,
                 clear_when_canonical_missing,
             }| (field.as_str(), (*mode, *clear_when_canonical_missing)),
        )
        .collect();
    let new_map: BTreeMap<&str, (FieldMode, bool)> = new_fields
        .iter()
        .map(
            |ManagedField {
                 field,
                 mode,
                 clear_when_canonical_missing,
             }| (field.as_str(), (*mode, *clear_when_canonical_missing)),
        )
        .collect();
    let mut all_field_names: BTreeSet<&str> = BTreeSet::new();
    all_field_names.extend(old_map.keys().copied());
    all_field_names.extend(new_map.keys().copied());
    for name in all_field_names {
        let (old_mode, old_clear) = old_map
            .get(name)
            .copied()
            .unwrap_or((FieldMode::Disabled, false));
        let (new_mode, new_clear) = new_map
            .get(name)
            .copied()
            .unwrap_or((FieldMode::Disabled, false));
        let old_rank = field_mode_rank(old_mode);
        let new_rank = field_mode_rank(new_mode);
        let mode_drift = if new_rank == old_rank {
            DriftKind::Harmless
        } else if new_rank < old_rank {
            DriftKind::Narrowing
        } else {
            DriftKind::Widening
        };
        let clear_drift = bool_disable_narrows(old_clear, new_clear);
        drift = drift.combine(mode_drift).combine(clear_drift);
    }

    drift
}

fn classify_genres_drift(
    old: &GenreManagementSettings,
    new: &GenreManagementSettings,
) -> DriftKind {
    let GenreManagementSettings {
        enabled: old_enabled,
        mode: old_mode,
        sources: old_sources,
        maximum_count: old_max,
        musicbrainz_minimum_count: old_mb_min,
        listenbrainz_minimum_count: old_lb_min,
        listenbrainz_curated_only: old_curated,
        canonicalize: old_canon,
        collapse_subgenres: old_collapse,
        casing: old_casing_mode,
        allowlist: old_allow,
        denylist: old_deny,
        aliases: old_aliases,
        preferred_casing: old_casing,
        write_primary_only_for_constrained_formats: old_primary_only,
    } = old;
    let GenreManagementSettings {
        enabled: new_enabled,
        mode: new_mode,
        sources: new_sources,
        maximum_count: new_max,
        musicbrainz_minimum_count: new_mb_min,
        listenbrainz_minimum_count: new_lb_min,
        listenbrainz_curated_only: new_curated,
        canonicalize: new_canon,
        collapse_subgenres: new_collapse,
        casing: new_casing_mode,
        allowlist: new_allow,
        denylist: new_deny,
        aliases: new_aliases,
        preferred_casing: new_casing,
        write_primary_only_for_constrained_formats: new_primary_only,
    } = new;

    let mut drift = DriftKind::Harmless;
    drift = drift.combine(bool_disable_narrows(*old_enabled, *new_enabled));
    let mode_drift = match genre_mode_rank(*new_mode).cmp(&genre_mode_rank(*old_mode)) {
        std::cmp::Ordering::Equal => DriftKind::Harmless,
        std::cmp::Ordering::Less => DriftKind::Narrowing,
        std::cmp::Ordering::Greater => DriftKind::Widening,
    };
    drift = drift.combine(mode_drift);
    drift = drift.combine(ordered_subset_drift(old_sources, new_sources));
    drift = drift.combine(match new_max.cmp(old_max) {
        std::cmp::Ordering::Equal => DriftKind::Harmless,
        std::cmp::Ordering::Less => DriftKind::Narrowing,
        std::cmp::Ordering::Greater => DriftKind::Widening,
    });
    drift = drift.combine(match new_mb_min.cmp(old_mb_min) {
        std::cmp::Ordering::Equal => DriftKind::Harmless,
        std::cmp::Ordering::Greater => DriftKind::Narrowing,
        std::cmp::Ordering::Less => DriftKind::Widening,
    });
    drift = drift.combine(match new_lb_min.cmp(old_lb_min) {
        std::cmp::Ordering::Equal => DriftKind::Harmless,
        std::cmp::Ordering::Greater => DriftKind::Narrowing,
        std::cmp::Ordering::Less => DriftKind::Widening,
    });
    drift = drift.combine(bool_enable_narrows(*old_curated, *new_curated));
    drift = drift.combine(eq_or_widening(old_canon, new_canon));
    drift = drift.combine(bool_disable_narrows(*old_collapse, *new_collapse));
    drift = drift.combine(eq_or_widening(old_casing_mode, new_casing_mode));
    drift = drift.combine(eq_or_widening(old_allow, new_allow));
    drift = drift.combine(eq_or_widening(old_deny, new_deny));
    drift = drift.combine(eq_or_widening(old_aliases, new_aliases));
    drift = drift.combine(eq_or_widening(old_casing, new_casing));
    drift = drift.combine(bool_enable_narrows(*old_primary_only, *new_primary_only));
    drift
}

fn classify_artwork_drift(
    old: &ArtworkManagementSettings,
    new: &ArtworkManagementSettings,
) -> DriftKind {
    let ArtworkManagementSettings {
        embedded_enabled: old_emb,
        external_enabled: old_ext,
        local_file_patterns: old_patterns,
        embedded_maximum_size: old_emb_max,
        embedded_format: old_emb_fmt,
        external_maximum_size: old_ext_max,
        external_format: old_ext_fmt,
        never_replace_with_smaller: old_never_smaller,
        use_edition_cover: old_edition_cover,
    } = old;
    let ArtworkManagementSettings {
        embedded_enabled: new_emb,
        external_enabled: new_ext,
        local_file_patterns: new_patterns,
        embedded_maximum_size: new_emb_max,
        embedded_format: new_emb_fmt,
        external_maximum_size: new_ext_max,
        external_format: new_ext_fmt,
        never_replace_with_smaller: new_never_smaller,
        use_edition_cover: new_edition_cover,
    } = new;

    DriftKind::Harmless
        .combine(bool_disable_narrows(*old_emb, *new_emb))
        .combine(bool_disable_narrows(*old_ext, *new_ext))
        .combine(eq_or_widening(old_patterns, new_patterns))
        .combine(eq_or_widening(old_emb_max, new_emb_max))
        .combine(eq_or_widening(old_emb_fmt, new_emb_fmt))
        .combine(eq_or_widening(old_ext_max, new_ext_max))
        .combine(eq_or_widening(old_ext_fmt, new_ext_fmt))
        .combine(bool_enable_narrows(*old_never_smaller, *new_never_smaller))
        .combine(bool_disable_narrows(*old_edition_cover, *new_edition_cover))
}

fn classify_organization_drift(
    old: &OrganizationManagementSettings,
    new: &OrganizationManagementSettings,
) -> DriftKind {
    let OrganizationManagementSettings {
        rename_enabled: old_rename,
        move_enabled: old_move,
        naming_script_id: old_naming,
        multi_disc_naming_script_id: old_multi,
        path_rules: old_rules,
        compatibility: old_compat,
        move_sidecars: old_move_sidecars,
        sidecar_patterns: old_sidecars,
    } = old;
    let OrganizationManagementSettings {
        rename_enabled: new_rename,
        move_enabled: new_move,
        naming_script_id: new_naming,
        multi_disc_naming_script_id: new_multi,
        path_rules: new_rules,
        compatibility: new_compat,
        move_sidecars: new_move_sidecars,
        sidecar_patterns: new_sidecars,
    } = new;

    let PathCompatibilitySettings {
        windows_compatible: old_win,
        replace_non_ascii: old_non_ascii,
        replace_spaces_with_underscores: old_spaces,
        separator_replacement: old_sep,
        maximum_component_length: old_comp_len,
        maximum_path_length: old_path_len,
        unicode_normalization: old_unicode,
        extension_case: old_ext_case,
        windows_legacy_path_limit: old_win_legacy,
    } = old_compat;
    let PathCompatibilitySettings {
        windows_compatible: new_win,
        replace_non_ascii: new_non_ascii,
        replace_spaces_with_underscores: new_spaces,
        separator_replacement: new_sep,
        maximum_component_length: new_comp_len,
        maximum_path_length: new_path_len,
        unicode_normalization: new_unicode,
        extension_case: new_ext_case,
        windows_legacy_path_limit: new_win_legacy,
    } = new_compat;

    DriftKind::Harmless
        .combine(bool_disable_narrows(*old_rename, *new_rename))
        .combine(bool_disable_narrows(*old_move, *new_move))
        .combine(eq_or_widening(old_naming, new_naming))
        .combine(eq_or_widening(old_multi, new_multi))
        .combine(eq_or_widening(old_rules, new_rules))
        .combine(eq_or_widening(old_win, new_win))
        .combine(eq_or_widening(old_non_ascii, new_non_ascii))
        .combine(eq_or_widening(old_spaces, new_spaces))
        .combine(eq_or_widening(old_sep, new_sep))
        .combine(eq_or_widening(old_comp_len, new_comp_len))
        .combine(eq_or_widening(old_path_len, new_path_len))
        .combine(eq_or_widening(old_unicode, new_unicode))
        .combine(eq_or_widening(old_ext_case, new_ext_case))
        .combine(eq_or_widening(old_win_legacy, new_win_legacy))
        .combine(bool_disable_narrows(*old_move_sidecars, *new_move_sidecars))
        .combine(ordered_subset_drift(old_sidecars, new_sidecars))
}

fn classify_enrichment_drift(
    old: &EnrichmentManagementSettings,
    new: &EnrichmentManagementSettings,
) -> DriftKind {
    let EnrichmentManagementSettings {
        lyrics: old_lyrics,
        replaygain: old_rg,
    } = old;
    let EnrichmentManagementSettings {
        lyrics: new_lyrics,
        replaygain: new_rg,
    } = new;

    let LyricsManagementSettings {
        enabled: old_ly_en,
        write_plain: old_plain,
        write_synced: old_synced,
        preserve_existing: old_preserve,
        required: old_ly_req,
    } = old_lyrics;
    let LyricsManagementSettings {
        enabled: new_ly_en,
        write_plain: new_plain,
        write_synced: new_synced,
        preserve_existing: new_preserve,
        required: new_ly_req,
    } = new_lyrics;

    let ReplayGainManagementSettings {
        enabled: old_rg_en,
        mode: old_rg_mode,
        album_aware: old_album_aware,
        required: old_rg_req,
    } = old_rg;
    let ReplayGainManagementSettings {
        enabled: new_rg_en,
        mode: new_rg_mode,
        album_aware: new_album_aware,
        required: new_rg_req,
    } = new_rg;

    let rg_mode_drift =
        match replaygain_mode_rank(*new_rg_mode).cmp(&replaygain_mode_rank(*old_rg_mode)) {
            std::cmp::Ordering::Equal => DriftKind::Harmless,
            std::cmp::Ordering::Less => DriftKind::Narrowing,
            std::cmp::Ordering::Greater => DriftKind::Widening,
        };

    DriftKind::Harmless
        .combine(bool_disable_narrows(*old_ly_en, *new_ly_en))
        .combine(bool_disable_narrows(*old_plain, *new_plain))
        .combine(bool_disable_narrows(*old_synced, *new_synced))
        .combine(bool_enable_narrows(*old_preserve, *new_preserve))
        .combine(eq_or_widening(old_ly_req, new_ly_req))
        .combine(bool_disable_narrows(*old_rg_en, *new_rg_en))
        .combine(rg_mode_drift)
        .combine(eq_or_widening(old_album_aware, new_album_aware))
        .combine(eq_or_widening(old_rg_req, new_rg_req))
}

fn classify_identity_drift(
    old: &IdentityManagementSettings,
    new: &IdentityManagementSettings,
) -> DriftKind {
    let IdentityManagementSettings {
        automatic_edition_acceptance_enabled: old_auto_accept,
        unmatched_albums: old_unmatched,
    } = old;
    let IdentityManagementSettings {
        automatic_edition_acceptance_enabled: new_auto_accept,
        unmatched_albums: new_unmatched,
    } = new;

    let unmatched_drift = match (old_unmatched, new_unmatched) {
        (a, b) if a == b => DriftKind::Harmless,
        (UnmatchedAlbumsPolicy::LocalTags, UnmatchedAlbumsPolicy::Skip) => DriftKind::Narrowing,
        (UnmatchedAlbumsPolicy::Skip, UnmatchedAlbumsPolicy::LocalTags) => DriftKind::Widening,
        _ => DriftKind::Widening,
    };
    DriftKind::Harmless
        .combine(bool_disable_narrows(*old_auto_accept, *new_auto_accept))
        .combine(unmatched_drift)
}

/// Exhaustively classify write-scope drift between two effective
/// [`LibraryManagementProfile`] values. Every field of the profile and all of
/// its nested settings blocks is destructured with zero `..` wildcards so any
/// newly added field forces a deliberate classification decision at compile time.
pub fn classify_drift(
    old_profile: &LibraryManagementProfile,
    new_profile: &LibraryManagementProfile,
) -> DriftKind {
    let LibraryManagementProfile {
        id: _,
        name: _,
        description: _,
        preset_origin: _,
        preset_version: _,
        revision: _,
        metadata: old_metadata,
        genres: old_genres,
        artwork: old_artwork,
        organization: old_organization,
        enrichment: old_enrichment,
        identity: old_identity,
        notification:
            ProfileNotificationSettings {
                refresh_external_servers: _,
            },
    } = old_profile;
    let LibraryManagementProfile {
        id: _,
        name: _,
        description: _,
        preset_origin: _,
        preset_version: _,
        revision: _,
        metadata: new_metadata,
        genres: new_genres,
        artwork: new_artwork,
        organization: new_organization,
        enrichment: new_enrichment,
        identity: new_identity,
        notification:
            ProfileNotificationSettings {
                refresh_external_servers: _,
            },
    } = new_profile;

    DriftKind::Harmless
        .combine(classify_metadata_drift(old_metadata, new_metadata))
        .combine(classify_genres_drift(old_genres, new_genres))
        .combine(classify_artwork_drift(old_artwork, new_artwork))
        .combine(classify_organization_drift(
            old_organization,
            new_organization,
        ))
        .combine(classify_enrichment_drift(old_enrichment, new_enrichment))
        .combine(classify_identity_drift(old_identity, new_identity))
}

/// Exhaustively destructure every field of [`LibraryManagementRootOverrides`]
/// with zero `..` wildcards when classifying raw root-override drift directly.
pub fn classify_overrides_drift(
    old: Option<&LibraryManagementRootOverrides>,
    new: Option<&LibraryManagementRootOverrides>,
) -> DriftKind {
    let default_overrides = LibraryManagementRootOverrides::default();
    let LibraryManagementRootOverrides {
        metadata_enabled: old_meta,
        genres_enabled: old_genres,
        embedded_artwork_enabled: old_emb,
        external_artwork_enabled: old_ext,
        rename_enabled: old_rename,
        move_enabled: old_move,
        move_sidecars: old_sidecars,
        naming_script_id: old_naming,
        multi_disc_naming_mode: old_multi_mode,
        multi_disc_naming_script_id: old_multi_script,
    } = old.unwrap_or(&default_overrides);
    let LibraryManagementRootOverrides {
        metadata_enabled: new_meta,
        genres_enabled: new_genres,
        embedded_artwork_enabled: new_emb,
        external_artwork_enabled: new_ext,
        rename_enabled: new_rename,
        move_enabled: new_move,
        move_sidecars: new_sidecars,
        naming_script_id: new_naming,
        multi_disc_naming_mode: new_multi_mode,
        multi_disc_naming_script_id: new_multi_script,
    } = new.unwrap_or(&default_overrides);

    let opt_bool = |old_val: Option<bool>, new_val: Option<bool>| match (old_val, new_val) {
        (a, b) if a == b => DriftKind::Harmless,
        (Some(true) | None, Some(false)) => DriftKind::Narrowing,
        _ => DriftKind::Widening,
    };

    DriftKind::Harmless
        .combine(opt_bool(*old_meta, *new_meta))
        .combine(opt_bool(*old_genres, *new_genres))
        .combine(opt_bool(*old_emb, *new_emb))
        .combine(opt_bool(*old_ext, *new_ext))
        .combine(opt_bool(*old_rename, *new_rename))
        .combine(opt_bool(*old_move, *new_move))
        .combine(opt_bool(*old_sidecars, *new_sidecars))
        .combine(eq_or_widening(old_naming, new_naming))
        .combine(eq_or_widening(old_multi_mode, new_multi_mode))
        .combine(eq_or_widening(old_multi_script, new_multi_script))
}

/// Exhaustively classify drift for one root assignment between two settings
/// documents. Destructures EVERY field of [`LibraryManagementRootAssignment`]
/// and [`LibraryManagementRootOverrides`] with zero `..` wildcards, compares
/// the effective pinned profiles via [`classify_drift`], and checks naming and
/// tagging script content revisions.
pub fn classify_assignment_drift(
    old_settings: &LibraryManagement,
    old_assignment: &LibraryManagementRootAssignment,
    new_settings: &LibraryManagement,
    new_assignment: &LibraryManagementRootAssignment,
) -> DriftKind {
    let LibraryManagementRootAssignment {
        root_id: old_root_id,
        profile_id: _old_profile_id,
        overrides: old_overrides,
        enabled: old_enabled,
        automatic_acquisitions: old_acq,
        automatic_drop_imports: old_drop,
        automatic_scan_discovered: old_scan,
        automatic_custom_editions: old_custom,
        activation_profile_revision: _,
        activation_naming_policy_revision: _,
        activation_policy_revision: _,
        activation_settings_revision: _,
        activation_preview_token: _,
        activation_preview_hash: _,
        activation_confirmed_at: _,
        activation_confirmed_by: _,
    } = old_assignment;
    let LibraryManagementRootAssignment {
        root_id: new_root_id,
        profile_id: _new_profile_id,
        overrides: new_overrides,
        enabled: new_enabled,
        automatic_acquisitions: new_acq,
        automatic_drop_imports: new_drop,
        automatic_scan_discovered: new_scan,
        automatic_custom_editions: new_custom,
        activation_profile_revision: _,
        activation_naming_policy_revision: _,
        activation_policy_revision: _,
        activation_settings_revision: _,
        activation_preview_token: _,
        activation_preview_hash: _,
        activation_confirmed_at: _,
        activation_confirmed_by: _,
    } = new_assignment;

    if old_root_id != new_root_id {
        return DriftKind::Widening;
    }

    // Explicitly exercise exhaustive override destructuring so no override
    // field can ever be added silently without updating classification.
    let _overrides_checked =
        classify_overrides_drift(old_overrides.as_ref(), new_overrides.as_ref());

    let old_active = *old_enabled && (*old_acq || *old_drop || *old_scan);
    let new_active = *new_enabled && (*new_acq || *new_drop || *new_scan);
    if !old_active && new_active {
        return DriftKind::Widening;
    }
    if old_active && !new_active {
        return DriftKind::Narrowing;
    }
    if !old_active && !new_active {
        return DriftKind::Harmless;
    }

    let old_effective_custom = *old_enabled && *old_scan && *old_custom;
    let new_effective_custom = *new_enabled && *new_scan && *new_custom;
    let mut drift = bool_disable_narrows(old_effective_custom, new_effective_custom);

    // Disabling an automatic trigger narrows; enabling an additional trigger
    // on an already-active root with unchanged write profile stays harmless.
    let removed_trigger =
        (*old_acq && !*new_acq) || (*old_drop && !*new_drop) || (*old_scan && !*new_scan);
    if removed_trigger {
        drift = drift.combine(DriftKind::Narrowing);
    }

    let (Ok(old_profile), Ok(new_profile)) = (
        pin_profile(old_settings, old_assignment),
        pin_profile(new_settings, new_assignment),
    ) else {
        return DriftKind::Widening;
    };
    drift = drift.combine(classify_drift(&old_profile, &new_profile));

    // Script content revisions: if the naming policy or any pinned tagging
    // script source changed, treat as Widening so confirmation is required.
    let old_naming = pin_naming_scripts(old_settings, &old_profile)
        .ok()
        .map(|(s, m)| naming_policy_revision(&s, m.as_ref()));
    let new_naming = pin_naming_scripts(new_settings, &new_profile)
        .ok()
        .map(|(s, m)| naming_policy_revision(&s, m.as_ref()));
    if old_naming.is_none() || old_naming != new_naming {
        drift = drift.combine(DriftKind::Widening);
    }

    fn tagging_revs<'a>(
        settings: &'a LibraryManagement,
        profile: &LibraryManagementProfile,
    ) -> Vec<Option<&'a str>> {
        profile
            .metadata
            .tagging_script_ids
            .iter()
            .map(|id| {
                settings
                    .tagging_scripts
                    .iter()
                    .find(|script| &script.id == id)
                    .map(|script| script.revision.as_str())
            })
            .collect()
    }
    let old_tagging = tagging_revs(old_settings, &old_profile);
    let new_tagging = tagging_revs(new_settings, &new_profile);
    if old_tagging != new_tagging {
        drift = drift.combine(DriftKind::Widening);
    }

    drift
}

/// Classify per-root automatic write-scope drift between `current` and
/// `candidate` in deterministic sorted root-id order.
pub fn classify_roots_drift(
    current: &LibraryManagement,
    candidate: &LibraryManagement,
) -> Vec<crate::settings_models::RootDriftEntry> {
    let current_assignments: BTreeMap<&str, &LibraryManagementRootAssignment> = current
        .root_assignments
        .iter()
        .map(|assignment| (assignment.root_id.as_str(), assignment))
        .collect();
    let candidate_assignments: BTreeMap<&str, &LibraryManagementRootAssignment> = candidate
        .root_assignments
        .iter()
        .map(|assignment| (assignment.root_id.as_str(), assignment))
        .collect();
    let mut root_ids: BTreeSet<&str> = BTreeSet::new();
    root_ids.extend(current_assignments.keys().copied());
    root_ids.extend(candidate_assignments.keys().copied());

    root_ids
        .into_iter()
        .map(|root_id| {
            let old_assignment = current_assignments.get(root_id).copied();
            let new_assignment = candidate_assignments.get(root_id).copied();
            let old_active = active_automatic(old_assignment);
            let new_active = active_automatic(new_assignment);
            let drift = match (old_active, new_active) {
                (false, true) => DriftKind::Widening,
                (true, false) => DriftKind::Narrowing,
                (false, false) => DriftKind::Harmless,
                (true, true) => match (old_assignment, new_assignment) {
                    (Some(old_a), Some(new_a)) => {
                        classify_assignment_drift(current, old_a, candidate, new_a)
                    }
                    _ => DriftKind::Widening,
                },
            };
            crate::settings_models::RootDriftEntry {
                root_id: root_id.to_owned(),
                drift,
            }
        })
        .collect()
}

/// Impact verdict for a candidate: classification, preview requirement,
/// affected roots, and human reasons.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = LibraryManagementChangeImpact)]
pub struct ChangeImpact {
    /// Current stored revision.
    pub current_settings_revision: String,
    /// Normalized candidate revision.
    pub proposed_settings_revision: String,
    /// The caller's revision was already stale.
    pub stale: bool,
    /// `no_change`, `harmless`, `restrictive`, or `destructive`.
    pub classification: String,
    /// A current dry run must be confirmed before enabling.
    pub preview_required: bool,
    /// Affected root ids.
    pub affected_root_ids: Vec<String>,
    /// Human reasons.
    pub reasons: Vec<String>,
}

/// Classify a candidate against the current settings.
pub fn classify(
    current: &LibraryManagement,
    candidate: &LibraryManagement,
    expected_settings_revision: Option<&str>,
) -> ChangeImpact {
    let current_revision = settings_revision(current);
    let proposed_revision = settings_revision(candidate);
    let stale = expected_settings_revision.is_some_and(|expected| expected != current_revision);
    if current_revision == proposed_revision {
        return ChangeImpact {
            current_settings_revision: current_revision,
            proposed_settings_revision: proposed_revision,
            stale,
            classification: "no_change".to_owned(),
            preview_required: false,
            affected_root_ids: Vec::new(),
            reasons: Vec::new(),
        };
    }
    let current_assignments: BTreeMap<&str, &LibraryManagementRootAssignment> = current
        .root_assignments
        .iter()
        .map(|assignment| (assignment.root_id.as_str(), assignment))
        .collect();
    let candidate_assignments: BTreeMap<&str, &LibraryManagementRootAssignment> = candidate
        .root_assignments
        .iter()
        .map(|assignment| (assignment.root_id.as_str(), assignment))
        .collect();
    let mut roots: BTreeSet<&str> = BTreeSet::new();
    roots.extend(current_assignments.keys().copied());
    roots.extend(candidate_assignments.keys().copied());

    let mut destructive = Vec::new();
    let mut restrictive = Vec::new();
    let mut harmless = Vec::new();
    let mut affected = BTreeSet::new();
    for root_id in roots {
        let old_assignment = current_assignments.get(root_id).copied();
        let new_assignment = candidate_assignments.get(root_id).copied();
        let old_active = active_automatic(old_assignment);
        let new_active = active_automatic(new_assignment);
        if !old_active && new_active {
            destructive.push(format!(
                "Automatic Library Management is enabled for root {root_id}."
            ));
            affected.insert(root_id.to_owned());
            continue;
        }
        if old_active && !new_active {
            restrictive.push(format!(
                "Automatic Library Management is reduced for root {root_id}."
            ));
            affected.insert(root_id.to_owned());
            continue;
        }
        let (Some(old_assignment), Some(new_assignment)) = (old_assignment, new_assignment) else {
            continue;
        };
        if !old_active {
            continue;
        }
        let added_trigger = (new_assignment.automatic_acquisitions
            && !old_assignment.automatic_acquisitions)
            || (new_assignment.automatic_drop_imports && !old_assignment.automatic_drop_imports)
            || (new_assignment.automatic_scan_discovered
                && !old_assignment.automatic_scan_discovered);
        let removed_trigger = (old_assignment.automatic_acquisitions
            && !new_assignment.automatic_acquisitions)
            || (old_assignment.automatic_drop_imports && !new_assignment.automatic_drop_imports)
            || (old_assignment.automatic_scan_discovered
                && !new_assignment.automatic_scan_discovered);
        if added_trigger {
            harmless.push(format!(
                "An automatic trigger is enabled for root {root_id}; the authorized write profile is unchanged."
            ));
            affected.insert(root_id.to_owned());
        }
        let old_custom = old_assignment.enabled
            && old_assignment.automatic_scan_discovered
            && old_assignment.automatic_custom_editions;
        let new_custom = new_assignment.enabled
            && new_assignment.automatic_scan_discovered
            && new_assignment.automatic_custom_editions;
        if new_custom && !old_custom {
            destructive.push(format!(
                "Automatic Custom edition management is enabled for root {root_id}."
            ));
            affected.insert(root_id.to_owned());
        }
        let old_payload = scope_payload(current, old_assignment);
        let new_payload = scope_payload(candidate, new_assignment);
        if old_payload != new_payload {
            affected.insert(root_id.to_owned());
            match classify_assignment_drift(current, old_assignment, candidate, new_assignment) {
                DriftKind::Harmless | DriftKind::Narrowing => {
                    restrictive.push(format!(
                        "The effective profile is restricted for root {root_id}."
                    ));
                }
                DriftKind::Widening => {
                    destructive.push(format!(
                        "The effective profile changes write scope for root {root_id}."
                    ));
                }
            }
        } else if removed_trigger {
            restrictive.push(format!(
                "An automatic trigger is disabled for root {root_id}."
            ));
            affected.insert(root_id.to_owned());
        }
    }

    let (classification, reasons) = if destructive.is_empty() {
        if restrictive.is_empty() {
            (
                "harmless",
                if harmless.is_empty() {
                    vec!["No enabled automatic root gains file-writing scope.".to_owned()]
                } else {
                    harmless
                },
            )
        } else {
            restrictive.extend(harmless);
            ("restrictive", restrictive)
        }
    } else {
        destructive.extend(restrictive);
        ("destructive", destructive)
    };
    ChangeImpact {
        current_settings_revision: current_revision,
        proposed_settings_revision: proposed_revision,
        stale,
        classification: classification.to_owned(),
        preview_required: classification == "destructive",
        affected_root_ids: affected.into_iter().collect(),
        reasons,
    }
}
