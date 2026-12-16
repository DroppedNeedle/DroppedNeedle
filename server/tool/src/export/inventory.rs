//! What stays behind in v2: every table the export does not read that
//! still holds rows, with its row count and a plain reason, and every key
//! of v2's `config.json` the export does not carry, by name only (a value
//! left here may be a secret).
//!
//! The list rides in the export file, `validate` prints it and the import
//! report repeats it, so nothing is lost silently: the operator sees what
//! v3 will not have before anything is imported.

use std::collections::HashSet;

use rusqlite::Connection;
use serde_json::{Map, Value};

use crate::export::envelope::{LeftBehind, LeftBehindKind};
use crate::export::error::ExportError;
use crate::export::sql::{COUNT_ROWS_FROM, TABLE_NAMES};
use droppedneedle_kernel::config::deployment::{DEPLOYMENT_VARS, DROPPED_ENV_VARS};
use droppedneedle_kernel::db::statement::quoted_identifier;
use droppedneedle_kernel::runtime_config::DROPPED_SECTION_KEYS;

/// Older copies v2 kept from before its own library upgrade. v2 itself
/// reads the `library_*` tables the export carries instead.
const PRE_UPGRADE_COPIES: &[&str] = &[
    "album_release_pins",
    "cache_meta",
    "compat_bookmarks",
    "compat_id_map",
    "compat_play_queue_items",
    "compat_play_queues",
    "library_album_meta",
    "library_albums",
    "library_artists",
    "library_files",
    "manual_review_queue",
    "play_history",
    "playlist_tracks",
    "playlists",
    "user_favorites",
];

/// Tables derived from carried rows, so nothing is lost by leaving them:
/// v2's landed-release index only repeats the carried downloads, and v3
/// keeps no such index.
const DERIVED_FROM_CARRIED: &[&str] = &["download_landed_groups"];

/// Stand-ins for playlist entries whose track left the library. Each entry
/// is carried with its own names, and v3 reads nothing else.
const PLAYLIST_STAND_INS: &[&str] = &["library_reference_tombstones"];

/// Sign-in state: everyone signs in again on v3.
const SIGN_IN_STATE: &[&str] = &["auth_oidc_states", "auth_tokens", "spotify_oauth_states"];

/// Download and import job state; v3 starts with an empty queue.
const JOB_STATE: &[&str] = &[
    "acquisition_snapshot_backfill",
    "download_attempts",
    "download_attempts_new",
    "download_cleanup_reconciliation",
    "drop_import_items",
    "drop_import_jobs",
    "free_music_tasks",
    "search_jobs",
];

/// Lookups v3 fills again from the providers as it needs them.
const CACHES: &[&str] = &[
    "artist_event_check",
    "artist_genre_lookup",
    "artist_genres",
    "artist_release_check",
    "artist_skiddle_ids",
    "artist_skiddle_resolution",
    "artist_tm_attraction",
    "audio_fingerprint_outcomes",
    "canonical_redirect",
    "follow_due",
    "follow_inventory",
    "follow_inventory_pages",
    "follow_inventory_rows",
    "live_event_feed",
    "mbid_resolution_map",
    "processed_items",
    "recording_isrc",
    "release_to_rg",
    "sync_state",
];

/// Undo records of single v2 Library Management operations.
const OPERATION_UNDO: &[&str] = &[
    "library_automatic_edition_undo",
    "library_file_mutation_journal",
    "library_management_blob_references",
    "library_management_import_bundles",
    "library_management_import_journal",
    "library_management_operation_snapshots",
];

/// Identification history and queue, and evidence v3 gathers again.
const IDENTIFY_HISTORY: &[&str] = &[
    "library_artist_credit_proofs",
    "library_artist_reconciliation_state",
    "library_enqueue_sequence",
    "library_identification_attempts",
    "library_identification_evidence",
    "library_identification_jobs",
    "library_identity_repair_findings",
    "library_reidentification_snapshots",
];

/// Why one v2 table stays behind, and what to do about it.
#[must_use]
pub fn reason_for(table: &str) -> &'static str {
    if PRE_UPGRADE_COPIES.contains(&table) || table.contains("__") {
        "older copy from before v2's own library upgrade; v2 no longer reads it. Nothing \
         to do"
    } else if PLAYLIST_STAND_INS.contains(&table) {
        "stand-ins for playlist entries whose track left the library. Nothing to do: \
         each entry moves with its own names"
    } else if SIGN_IN_STATE.contains(&table) {
        "sign-in sessions. Nothing to do: everyone signs in again on v3"
    } else if JOB_STATE.contains(&table) || table.starts_with("download_activity_") {
        "download and import job state; v3 starts with an empty queue. Let downloads \
         finish in v2 before you export, or request what is missing again in v3"
    } else if CACHES.contains(&table)
        || table.starts_with("mb_")
        || table.starts_with("discovery_")
        || table.ends_with("_mbid_index")
    {
        "cache. Nothing to do: v3 fills it again"
    } else if OPERATION_UNDO.contains(&table) {
        "undo records of single v2 Library Management changes. Restoring a file's \
         original still works in v3; to undo one particular v2 change, do it in v2 \
         before upgrading"
    } else if IDENTIFY_HISTORY.contains(&table) {
        "identification history. Nothing to do: matches and decisions move, and v3 \
         identifies albums again when their files change"
    } else if table == "local_album_artwork" || table == "library_genre_artwork_revisions" {
        "album art. v3 reads it from your files again; a cover you picked by hand in \
         v2 has to be picked again on the album page"
    } else if table.starts_with("library_scan_")
        || table.starts_with("library_policy_")
        || table.starts_with("library_migration_")
    {
        "scan and housekeeping state. Nothing to do: v3 builds its own on its first \
         scan"
    } else if table.starts_with("local_") || table.starts_with("library_") {
        "Library Management job, preview and housekeeping history. Nothing to do: \
         let v2's management jobs finish before you export, and v3 keeps its own from \
         now on"
    } else {
        "a table this upgrade does not know, so it is not carried. Keep your v2 backup \
         if it holds something you need"
    }
}

/// Count the rows of every v2 table outside `carried`, keeping the ones
/// that hold any. Sorted by table name.
pub fn left_behind_tables(
    db: &Connection,
    carried: &HashSet<&str>,
) -> Result<Vec<LeftBehind>, ExportError> {
    let read_error = |error: rusqlite::Error| ExportError::V2Database {
        table: "sqlite_master".to_owned(),
        detail: error.to_string(),
    };
    let mut stmt = db.prepare(TABLE_NAMES.text()).map_err(read_error)?;
    let tables = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(read_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(read_error)?;
    let mut out = Vec::new();
    for table in tables {
        if carried.contains(table.as_str()) || DERIVED_FROM_CARRIED.contains(&table.as_str()) {
            continue;
        }
        let rows: i64 = db
            .query_row(
                &format!("{COUNT_ROWS_FROM}{}", quoted_identifier(&table)),
                [],
                |row| row.get(0),
            )
            .map_err(|error| ExportError::V2Database {
                table: table.clone(),
                detail: error.to_string(),
            })?;
        if rows > 0 {
            out.push(LeftBehind {
                reason: reason_for(&table).to_owned(),
                table,
                rows: u64::try_from(rows).unwrap_or(0),
                kind: LeftBehindKind::Table,
            });
        }
    }
    Ok(out)
}

/// v2 sections v3 has no place for, beyond the names the kernel lists.
const REMOVED_V2_SECTIONS: &[&str] = &["free_music", "home_settings"];

const NOT_USED: &str = "a v2 setting v3 no longer uses. Nothing to do";

/// Why one top-level v2 config key stays behind, and what to do about it.
fn setting_reason(key: &str) -> String {
    let named = |name: &str| name.eq_ignore_ascii_case(key);
    if key == "jellyfin_url" {
        "older copy of the Jellyfin address. Nothing to do: v3 keeps the one under \
         Settings > Services, Jellyfin"
            .to_owned()
    } else if key == "contact_email" {
        "v3 reads its contact address from CONTACT_EMAIL in the environment. If v2 had \
         your own address, a note says what to set"
            .to_owned()
    } else if key == "library_sync_settings" {
        "older library sync settings. Nothing to do: the schedule moves to the scan \
         schedule (pass --v2-config when you import by hand)"
            .to_owned()
    } else if let Some(var) = DEPLOYMENT_VARS.iter().find(|var| named(var.env_name)) {
        format!(
            "v3 reads this from {} in the environment. Set it there if you changed it in v2",
            var.env_name
        )
    } else if DROPPED_SECTION_KEYS.iter().any(|name| named(name))
        || DROPPED_ENV_VARS.iter().any(|var| named(var.env_name))
        || REMOVED_V2_SECTIONS.contains(&key)
    {
        NOT_USED.to_owned()
    } else {
        "a setting this upgrade does not know, so it is not carried. Keep your v2 backup \
         if it holds something you need"
            .to_owned()
    }
}

/// Every key of v2's config that `settings` (the sections the export holds)
/// does not carry: top-level keys, then fields a carried section left out.
/// The instance id travels on its own, and a Jellyfin address the section
/// holds has moved with it.
#[must_use]
pub fn left_behind_settings(
    config: &Map<String, Value>,
    settings: &Map<String, Value>,
) -> Vec<LeftBehind> {
    let setting = |table: String, reason: String| LeftBehind {
        table,
        rows: 1,
        reason,
        kind: LeftBehindKind::Setting,
    };
    let section_address = settings
        .get("jellyfin_settings")
        .and_then(|section| section.get("jellyfin_url"))
        .and_then(Value::as_str)
        .map(str::trim);
    let mut out = Vec::new();
    for (key, value) in config {
        if key == "instance_id"
            || (key == "jellyfin_url" && value.as_str().map(str::trim) == section_address)
        {
            continue;
        }
        let Some(carried) = settings.get(key) else {
            out.push(setting(key.clone(), setting_reason(key)));
            continue;
        };
        if let (Value::Object(fields), Value::Object(kept)) = (value, carried) {
            for field in fields.keys().filter(|field| !kept.contains_key(*field)) {
                out.push(setting(format!("{key}.{field}"), NOT_USED.to_owned()));
            }
        }
    }
    out
}
