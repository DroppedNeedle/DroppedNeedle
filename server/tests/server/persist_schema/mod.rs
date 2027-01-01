//! Schema: the baseline and the runner, the schema conventions, the
//! declared statements, query plans, per-user views, and the forward-walk
//! migration upgrades.
//! The scratch databases live in memory, except where a test needs a file.

mod query_plans;
mod statements;
mod upgrades;
mod views;

use std::collections::BTreeMap;

use droppedneedle_kernel::db::migrate;
use droppedneedle_kernel::schema::{CHAIN, latest_version};
use rusqlite::Connection;

/// One row of `sqlite_master`: `(type, name, tbl_name, sql)`.
type SchemaRow = (String, String, String, Option<String>);

/// A fresh database from the baseline, in memory.
fn migrated() -> Connection {
    migrate(Connection::open_in_memory().unwrap(), &CHAIN).unwrap()
}

/// One number a statement answers.
fn scalar(connection: &Connection, sql: &str) -> i64 {
    connection.query_row(sql, [], |row| row.get(0)).unwrap()
}

/// The text values one column of a statement answers, in order.
fn texts(connection: &Connection, sql: &str, params: impl rusqlite::Params) -> Vec<String> {
    connection
        .prepare(sql)
        .unwrap()
        .query_map(params, |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn table_names(connection: &Connection) -> Vec<String> {
    texts(
        connection,
        "SELECT name FROM sqlite_master WHERE type = 'table' \
         AND name NOT LIKE 'sqlite_%' ORDER BY name",
        [],
    )
}

fn column_names(connection: &Connection, table: &str) -> Vec<String> {
    texts(
        connection,
        "SELECT name FROM pragma_table_info(?1) ORDER BY cid",
        [table],
    )
}

/// Every `sqlite_master` row, sorted.
fn schema_rows(connection: &Connection) -> Vec<SchemaRow> {
    connection
        .prepare("SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY 1, 2")
        .unwrap()
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// Every row of `table` as text, in rowid order, its columns as named.
fn table_rows(connection: &Connection, table: &str, columns: &str) -> Vec<String> {
    let mut statement = connection
        .prepare(&format!("SELECT {columns} FROM {table} ORDER BY rowid"))
        .unwrap();
    let count = statement.column_count();
    statement
        .query_map([], |row| {
            (0..count)
                .map(|at| Ok(format!("{:?}", row.get_ref(at)?)))
                .collect::<rusqlite::Result<Vec<_>>>()
                .map(|cells| cells.join("|"))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn query_plan_lines(connection: &Connection, sql: &str) -> Vec<String> {
    let mut stmt = connection
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .expect("statement prepares");
    let mut rows = stmt.raw_query();
    let mut lines = Vec::new();
    while let Some(row) = rows.next().expect("plan row reads") {
        lines.push(row.get::<_, String>(3).expect("plan detail reads"));
    }
    lines
}

/// A fresh database stamps the latest version and holds the singleton and
/// sentinel rows the services expect to exist. Running the migrations again
/// is a clean no-op: version stable, seeds single.
#[test]
fn fresh_migrate_marks_version_and_seeds() {
    let connection = migrated();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), latest_version());
    assert_eq!(table_names(&connection).len(), 250);
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger'"
        ),
        118
    );

    let catalog: (i64, i64) = connection
        .query_row(
            "SELECT singleton, value FROM library_catalog_revision",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(catalog, (1, 1));
    let watermark: (i64, i64, String) = connection
        .query_row(
            "SELECT singleton, identified_at, identified_job_id FROM library_repair_watermarks",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(watermark, (1, 0, String::new()));
    assert_eq!(
        texts(
            &connection,
            "SELECT id || ' ' || kind FROM local_artists ORDER BY id",
            []
        ),
        [
            "00000000-0000-4000-8000-000000000001 various_artists",
            "00000000-0000-4000-8000-000000000002 unknown",
        ]
    );
    for (table, want) in [
        ("library_event_stream_revisions", 3),
        ("download_activity_global_revision", 1),
    ] {
        assert_eq!(
            scalar(&connection, &format!("SELECT COUNT(*) FROM {table}")),
            want,
            "seed rows in {table}"
        );
    }

    let connection = migrate(connection, &CHAIN).unwrap();
    assert_eq!(
        scalar(&connection, "PRAGMA user_version"),
        latest_version(),
        "rerun"
    );
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM local_artists"),
        2,
        "rerun"
    );
}

/// Dropped tables stay dropped: no lidarr marker, no rebuild leftovers, no
/// legacy catalog tables, no transient swap tables, no `_sqlx_migrations`.
#[test]
fn legacy_and_swap_tables_are_absent() {
    let tables = table_names(&migrated());

    for name in [
        "_sqlx_migrations",
        "download_quarantine_legacy",
        "download_attempts_new",
        "youtube_links_old",
        "youtube_track_links_old",
        "ignored_releases_legacy",
        "catalog_ignored_releases",
        "cache_meta",
        "library_artists",
        "library_albums",
        "library_files",
        "manual_review_queue",
        "library_album_meta",
        "durable_loops",
    ] {
        assert!(!tables.contains(&name.to_owned()), "{name} must be absent");
    }
    for name in &tables {
        assert!(
            !name.ends_with("__management_v1")
                && !name.ends_with("__edition_tier_v1")
                && !name.ends_with("__resolved_v1")
                && !name.ends_with("_new"),
            "{name} is a transient rebuild name"
        );
    }
    assert!(
        !tables.iter().any(|name| name.contains("lidarr")),
        "no lidarr tombstone"
    );
}

/// Each dual-owner table exists once with the merged shape: the store side
/// won on auth FKs, CHECKs merged, ratchets folded in.
#[test]
fn dual_owner_tables_carry_the_merged_shape() {
    let connection = migrated();

    for (table, columns) in [
        (
            "catalog_playlists",
            vec!["source_ref", "user_id", "is_public"],
        ),
        ("auth_users", vec!["username", "username_display"]),
        ("auth_tokens", vec!["last_seen_at", "session_kind"]),
        ("local_albums", vec!["management_schedule_pending"]),
        (
            "local_tracks",
            vec!["release_type", "tag_album_title", "tag_album_artist_name"],
        ),
        (
            "library_identity_repair_findings",
            vec![
                "suggested_release_mbid",
                "suggested_release_group_mbid",
                "suggested_edition_json",
            ],
        ),
        (
            "library_scan_runs",
            vec!["phase_started_at", "phase_timings_json"],
        ),
        ("user_listening_prefs", vec!["auto_request_personal_mix"]),
        (
            "request_history",
            vec!["dispatch_authorized", "generation", "request_kind"],
        ),
    ] {
        let have = column_names(&connection, table);
        for column in columns {
            assert!(
                have.contains(&column.to_owned()),
                "{table}.{column} missing"
            );
        }
    }
    for table in [
        "local_album_external_identities",
        "local_track_external_identities",
    ] {
        assert!(
            column_names(&connection, table).contains(&"provider_base_url".to_owned()),
            "{table}.provider_base_url missing"
        );
    }

    // Store-side auth FKs won the merge.
    for table in ["compat_bookmarks", "compat_play_queues"] {
        let parents = texts(
            &connection,
            "SELECT \"table\" FROM pragma_foreign_key_list(?1)",
            [table],
        );
        assert!(
            parents.iter().any(|parent| parent == "auth_users"),
            "{table}.user_id must reference auth_users"
        );
    }

    // Merged revision row: discovery DEFAULT 0 plus native range CHECK.
    let default: Option<String> = connection
        .query_row(
            "SELECT dflt_value FROM pragma_table_info('library_catalog_revision') \
             WHERE name = 'value'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(default.as_deref(), Some("0"));
    let sql = &texts(
        &connection,
        "SELECT sql FROM sqlite_master WHERE name = 'library_catalog_revision'",
        [],
    )[0];
    assert!(sql.contains("BETWEEN 0 AND 9223372036854775807"), "{sql}");

    // Per-user playlist uniqueness survived the merge.
    let index_sql = &texts(
        &connection,
        "SELECT sql FROM sqlite_master WHERE name = 'idx_catalog_playlists_user_source_ref'",
        [],
    )[0];
    assert!(index_sql.contains("UNIQUE"), "{index_sql}");
}

/// Declared FKs bite under enforcement: orphans fail, cascades clean up.
#[test]
fn foreign_keys_bite_under_enforcement() {
    let connection = migrated();
    connection
        .execute_batch("PRAGMA foreign_keys = ON")
        .unwrap();

    let orphan = connection.execute(
        "INSERT INTO compat_bookmarks (user_id, file_id, position_ms, created_at, changed_at) \
         VALUES ('ghost', 'f1', 0, 1, 1)",
        [],
    );
    assert!(orphan.is_err(), "orphan row must fail with FKs on");

    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'T', 0);
             INSERT INTO compat_bookmarks (user_id, file_id, position_ms, created_at, changed_at)
                 VALUES ('u1', 'f1', 0, 1, 1);
             DELETE FROM auth_users WHERE id = 'u1';",
        )
        .unwrap();
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM compat_bookmarks"),
        0,
        "bookmarks cascade with their user"
    );
}

/// SQLite is built without its memory counters (`.cargo/config.toml`). Lost
/// silently, every parallel test queues on their one mutex.
#[test]
fn sqlite_is_built_without_memory_counters() {
    let connection = Connection::open_in_memory().unwrap();
    let options = texts(&connection, "PRAGMA compile_options", []);
    assert!(
        options.iter().any(|option| option == "DEFAULT_MEMSTATUS=0"),
        "{options:?}"
    );
}

/// SQLite is built without `SQLITE_ENABLE_STAT4` (`.cargo/config.toml`).
/// With STAT4 enabled, once `ANALYZE` populates `sqlite_stat4`, SQLite expires
/// and re-prepares cached statements on every bind against a non-unique
/// indexed column, recompiling table triggers on every execution.
#[test]
fn sqlite_is_built_without_stat4() {
    let connection = Connection::open_in_memory().unwrap();
    let options = texts(&connection, "PRAGMA compile_options", []);
    assert!(
        !options.iter().any(|option| option == "ENABLE_STAT4"),
        "{options:?}"
    );
}

/// Every foreign key and what deleting its parent does. A rebuild that
/// drops or changes a key's action, or adds a key, fails here: the list
/// changes in the same commit, on purpose.
#[rustfmt::skip]
const FOREIGN_KEYS: &[(&str, &str, &str, &str)] = &[
    ("acquire_album_waits", "user_id", "auth_users", "CASCADE"),
    ("acquire_discovery_batch_items", "batch_id", "acquire_discovery_batches", "CASCADE"),
    ("acquire_discovery_batches", "user_id", "auth_users", "CASCADE"),
    ("acquire_edition_acquires", "task_id", "download_tasks", "CASCADE"),
    ("acquire_followed_artists", "user_id", "auth_users", "CASCADE"),
    ("acquire_held_entries", "drop_item_id", "drop_import_items", "CASCADE"),
    ("acquire_held_entries", "user_id", "auth_users", "CASCADE"),
    ("acquire_held_files", "entry_id", "acquire_held_entries", "CASCADE"),
    ("acquire_playlist_syncs", "grant_reviewed_by_id", "auth_users", "SET NULL"),
    ("acquire_playlist_syncs", "playlist_id", "catalog_playlists", "CASCADE"),
    ("acquire_spotify_album_overrides", "user_id", "auth_users", "CASCADE"),
    ("acquire_unheld_songs", "local_track_id", "local_tracks", "CASCADE"),
    ("app_card_feeds", "updated_by_user_id", "auth_users", "SET NULL"),
    ("app_custom_card_state", "card_id", "app_custom_cards", "CASCADE"),
    ("app_custom_card_state", "user_id", "auth_users", "CASCADE"),
    ("app_custom_cards", "owner_user_id", "auth_users", "CASCADE"),
    ("app_custom_cards", "updated_by_user_id", "auth_users", "SET NULL"),
    ("app_css_themes", "user_id", "auth_users", "CASCADE"),
    ("app_custom_css_saves", "user_id", "auth_users", "CASCADE"),
    ("app_notification_outbox", "target_id", "app_notification_targets", "CASCADE"),
    ("app_notification_targets", "user_id", "auth_users", "CASCADE"),
    ("app_page_layouts", "user_id", "auth_users", "CASCADE"),
    ("app_section_prefs", "user_id", "auth_users", "CASCADE"),
    ("app_shared_page_layouts", "updated_by_user_id", "auth_users", "SET NULL"),
    ("app_user_appearances", "user_id", "auth_users", "CASCADE"),
    ("auth_api_keys", "user_id", "auth_users", "CASCADE"),
    ("auth_app_passwords", "user_id", "auth_users", "CASCADE"),
    ("auth_password_recovery_codes", "user_id", "auth_users", "CASCADE"),
    ("auth_providers", "user_id", "auth_users", "CASCADE"),
    ("auth_tokens", "user_id", "auth_users", "CASCADE"),
    ("auto_download_approvals", "reviewed_by_id", "auth_users", "SET NULL"),
    ("auto_download_approvals", "user_id", "auth_users", "CASCADE"),
    (
        "catalog_artist_event_source_ids",
        "source, artist_mbid_lower",
        "catalog_artist_event_resolutions",
        "CASCADE",
    ),
    ("catalog_cached_pages", "user_id", "auth_users", "CASCADE"),
    ("catalog_discover_activity", "user_id", "auth_users", "CASCADE"),
    ("catalog_discover_candidate_paths", "user_id", "auth_users", "CASCADE"),
    (
        "catalog_discover_candidate_paths",
        "user_id, release_group_mbid_lower",
        "catalog_discover_candidates",
        "CASCADE",
    ),
    ("catalog_discover_candidates", "user_id", "auth_users", "CASCADE"),
    ("catalog_discover_feedback", "user_id", "auth_users", "CASCADE"),
    ("catalog_discover_picks", "user_id", "auth_users", "CASCADE"),
    ("catalog_discover_pool_builds", "user_id", "auth_users", "CASCADE"),
    ("catalog_discover_prefs", "user_id", "auth_users", "CASCADE"),
    ("catalog_discover_tunings", "user_id", "auth_users", "CASCADE"),
    ("catalog_event_cities", "user_id", "auth_users", "CASCADE"),
    ("catalog_event_seen_marks", "user_id", "auth_users", "CASCADE"),
    ("catalog_known_release_groups", "user_id", "auth_users", "CASCADE"),
    ("catalog_jam_people", "jam_id", "catalog_jams", "CASCADE"),
    ("catalog_jam_people", "user_id", "auth_users", "CASCADE"),
    ("catalog_jam_songs", "added_by", "catalog_jam_people", "SET NULL"),
    ("catalog_jam_songs", "jam_id", "catalog_jams", "CASCADE"),
    ("catalog_jams", "host_user_id", "auth_users", "CASCADE"),
    ("catalog_later_albums", "user_id", "auth_users", "CASCADE"),
    ("catalog_mix_tracks", "mix_id", "catalog_mixes", "CASCADE"),
    ("catalog_mixes", "user_id", "auth_users", "CASCADE"),
    ("catalog_new_release_seen_marks", "user_id", "auth_users", "CASCADE"),
    ("catalog_playlist_covers", "playlist_id", "catalog_playlists", "CASCADE"),
    ("catalog_playlist_folders", "parent_id", "catalog_playlist_folders", "CASCADE"),
    ("catalog_playlist_folders", "user_id", "auth_users", "CASCADE"),
    ("catalog_playlist_placements", "folder_id", "catalog_playlist_folders", "CASCADE"),
    ("catalog_playlist_placements", "playlist_id", "catalog_playlists", "CASCADE"),
    ("catalog_playlist_placements", "user_id", "auth_users", "CASCADE"),
    ("catalog_playlist_members", "playlist_id", "catalog_playlists", "CASCADE"),
    ("catalog_playlist_members", "user_id", "auth_users", "CASCADE"),
    ("catalog_playlist_source_songs", "entry_id", "catalog_playlist_tracks", "SET NULL"),
    ("catalog_playlist_source_songs", "playlist_id", "catalog_playlists", "CASCADE"),
    ("catalog_playlist_tracks", "playlist_id", "catalog_playlists", "CASCADE"),
    ("catalog_playlists", "user_id", "auth_users", "CASCADE"),
    ("catalog_smart_playlist_creates", "user_id", "auth_users", "CASCADE"),
    ("catalog_smart_playlist_creates", "playlist_id", "catalog_smart_playlists", "SET NULL"),
    ("catalog_smart_playlists", "user_id", "auth_users", "CASCADE"),
    ("catalog_rating_sharing", "user_id", "auth_users", "CASCADE"),
    ("catalog_recording_ratings", "user_id", "catalog_rating_sharing", "CASCADE"),
    ("catalog_rotation_lists", "playlist_id", "catalog_playlists", "SET NULL"),
    ("catalog_rotation_lists", "user_id", "auth_users", "CASCADE"),
    ("catalog_rotation_prefs", "user_id", "auth_users", "CASCADE"),
    ("catalog_stated_artists", "user_id", "auth_users", "CASCADE"),
    ("catalog_taste_artists", "user_id", "auth_users", "CASCADE"),
    ("catalog_taste_builds", "user_id", "auth_users", "CASCADE"),
    ("catalog_taste_groups", "user_id", "auth_users", "CASCADE"),
    ("catalog_time_mix_tracks", "mix_id", "catalog_time_mixes", "CASCADE"),
    ("catalog_time_mixes", "user_id", "auth_users", "CASCADE"),
    ("catalog_user_favorite_names", "user_id, item_kind, item_id", "catalog_user_favorites", "CASCADE"),
    ("catalog_user_favorites", "user_id", "auth_users", "CASCADE"),
    ("catalog_user_play_marks", "local_track_id", "local_tracks", "CASCADE"),
    ("catalog_user_play_marks", "user_id", "auth_users", "CASCADE"),
    ("catalog_user_ratings", "user_id", "auth_users", "CASCADE"),
    ("catalog_weekly_set_picks", "user_id", "auth_users", "CASCADE"),
    ("catalog_weekly_set_picks", "user_id, week_start_at", "catalog_weekly_sets", "CASCADE"),
    ("catalog_weekly_sets", "user_id", "auth_users", "CASCADE"),
    ("compat_bookmarks", "user_id", "auth_users", "CASCADE"),
    ("compat_play_queue_items", "user_id", "compat_play_queues", "CASCADE"),
    ("compat_play_queues", "user_id", "auth_users", "CASCADE"),
    ("compat_share_tracks", "share_id", "compat_shares", "CASCADE"),
    ("compat_shares", "user_id", "auth_users", "CASCADE"),
    ("compat_user_settings", "user_id", "auth_users", "CASCADE"),
    ("download_idempotency_keys", "task_id", "download_tasks", "CASCADE"),
    ("download_import_decisions", "attempt_id", "download_attempts", "SET NULL"),
    ("download_import_decisions", "task_id", "download_tasks", "CASCADE"),
    ("download_tasks", "user_id", "auth_users", "CASCADE"),
    ("drop_import_items", "job_id", "drop_import_jobs", "CASCADE"),
    ("library_album_departures", "local_track_id", "local_tracks", "CASCADE"),
    ("library_album_departures", "previous_album_id", "local_albums", "CASCADE"),
    ("library_album_looks_wrong", "local_album_id", "local_albums", "CASCADE"),
    ("library_album_looks_wrong", "user_id", "auth_users", "CASCADE"),
    ("library_album_match_state", "local_album_id", "local_albums", "CASCADE"),
    ("library_album_takeovers", "local_album_id", "local_albums", "CASCADE"),
    ("library_artist_album_credits", "local_album_id", "local_albums", "CASCADE"),
    ("library_artist_album_credits", "local_artist_id", "local_artists", "CASCADE"),
    ("library_artist_counts", "local_artist_id", "local_artists", "CASCADE"),
    ("library_artist_credit_proofs", "local_album_id", "local_albums", "CASCADE"),
    ("library_artist_credit_proofs", "local_artist_id", "local_artists", "RESTRICT"),
    ("library_artist_credit_proofs", "local_track_id", "local_tracks", "CASCADE"),
    ("library_artist_credit_proofs", "source_local_artist_id", "local_artists", "RESTRICT"),
    ("library_artist_reconciliation_dismissals", "dismissed_by_user_id", "auth_users", "RESTRICT"),
    ("library_artist_reconciliation_dismissals", "left_artist_id", "local_artists", "RESTRICT"),
    ("library_artist_reconciliation_dismissals", "right_artist_id", "local_artists", "RESTRICT"),
    ("library_artist_reconciliation_state", "local_album_id", "local_albums", "CASCADE"),
    ("library_audio_fingerprint_outcomes", "local_track_id", "local_tracks", "RESTRICT"),
    ("library_audio_health_dismissals", "local_album_id", "local_albums", "CASCADE"),
    ("library_audio_health_dismissals", "local_track_id", "local_tracks", "CASCADE"),
    ("library_automatic_edition_undo", "job_id", "library_operation_jobs", "SET NULL"),
    ("library_automatic_edition_undo", "local_album_id", "local_albums", "CASCADE"),
    ("library_catalog_actions", "actor_user_id", "auth_users", "SET NULL"),
    ("library_catalog_actions", "local_album_id", "local_albums", "RESTRICT"),
    ("library_catalog_actions", "local_artist_id", "local_artists", "RESTRICT"),
    ("library_catalog_actions", "local_track_id", "local_tracks", "RESTRICT"),
    ("library_catalog_actions", "operation_job_id", "library_operation_jobs", "RESTRICT"),
    ("library_contribution_callback_tokens", "contribution_id", "library_contribution_drafts", "CASCADE"),
    ("library_contribution_callback_tokens", "requested_by_user_id", "auth_users", "CASCADE"),
    ("library_contribution_drafts", "created_by_user_id", "auth_users", "SET NULL"),
    ("library_contribution_drafts", "local_album_id", "local_albums", "RESTRICT"),
    ("library_contribution_drafts", "updated_by_user_id", "auth_users", "SET NULL"),
    ("library_custom_edition_active", "local_album_id", "local_albums", "RESTRICT"),
    ("library_custom_edition_active", "manifest_id", "library_custom_edition_manifests", "RESTRICT"),
    ("library_custom_edition_manifests", "local_album_id", "local_albums", "RESTRICT"),
    ("library_custom_edition_manifests", "sealed_by_user_id", "auth_users", "RESTRICT"),
    ("library_custom_edition_tracks", "local_track_id", "local_tracks", "RESTRICT"),
    ("library_custom_edition_tracks", "manifest_id", "library_custom_edition_manifests", "RESTRICT"),
    ("library_edition_choice_undo", "local_album_id", "local_albums", "CASCADE"),
    ("library_edition_remap_queue", "chosen_by_user_id", "auth_users", "SET NULL"),
    ("library_edition_remap_queue", "local_album_id", "local_albums", "CASCADE"),
    ("library_identification_attempts", "local_album_id", "local_albums", "RESTRICT"),
    ("library_identification_attempts", "local_track_id", "local_tracks", "RESTRICT"),
    ("library_identification_attempts", "requested_by_user_id", "auth_users", "SET NULL"),
    ("library_identify_jobs", "local_album_id", "local_albums", "CASCADE"),
    ("library_identify_jobs", "requested_by_user_id", "auth_users", "SET NULL"),
    ("library_identify_reviews", "local_album_id", "local_albums", "CASCADE"),
    ("library_identify_reviews", "resolved_by_user_id", "auth_users", "SET NULL"),
    ("library_identity_repair_findings", "job_id", "library_operation_jobs", "CASCADE"),
    ("library_identity_repair_findings", "local_album_id", "local_albums", "RESTRICT"),
    ("library_loudness_measurements", "local_track_id", "local_tracks", "CASCADE"),
    ("library_management_automatic_queue", "local_album_id", "local_albums", "CASCADE"),
    ("library_management_baseline_purges", "actor_user_id", "auth_users", "SET NULL"),
    ("library_management_baselines", "local_track_id", "local_tracks", "RESTRICT"),
    ("library_management_baselines", "semantic_snapshot_blob_sha256", "library_management_blobs", "RESTRICT"),
    ("library_management_exclusions", "excluded_by_user_id", "auth_users", "SET NULL"),
    ("library_management_exclusions", "local_album_id", "local_albums", "RESTRICT"),
    ("library_management_job_snapshots", "job_id", "library_operation_jobs", "CASCADE"),
    ("library_management_job_snapshots", "linked_operation_job_id", "library_operation_jobs", "SET NULL"),
    ("library_management_overrides", "actor_user_id", "auth_users", "SET NULL"),
    ("library_management_overrides", "local_album_id", "local_albums", "RESTRICT"),
    ("library_management_overrides", "local_track_id", "local_tracks", "RESTRICT"),
    ("library_management_plan_items", "job_id", "library_management_job_snapshots", "CASCADE"),
    ("library_management_plan_items", "local_album_id", "local_albums", "RESTRICT"),
    ("library_management_plan_items", "local_track_id", "local_tracks", "RESTRICT"),
    ("library_operation_control_idempotency", "job_id", "library_operation_jobs", "CASCADE"),
    ("library_operation_jobs", "requested_by_user_id", "auth_users", "SET NULL"),
    ("library_operation_work", "job_id", "library_operation_jobs", "CASCADE"),
    ("library_operation_work", "local_album_id", "local_albums", "RESTRICT"),
    ("library_operation_work", "local_track_id", "local_tracks", "RESTRICT"),
    ("library_play_history", "local_album_id", "local_albums", "RESTRICT"),
    ("library_play_history", "local_artist_id", "local_artists", "RESTRICT"),
    ("library_play_history", "local_track_id", "local_tracks", "RESTRICT"),
    ("library_play_history", "user_id", "auth_users", "CASCADE"),
    ("library_publish_created_folders", "bundle_id", "library_publish_operations", "CASCADE"),
    ("library_publish_operations", "applied_by_user_id", "auth_users", "SET NULL"),
    ("library_publish_outputs", "bundle_id", "library_publish_operations", "CASCADE"),
    ("library_publish_outputs", "journal_id", "library_publish_journal", "CASCADE"),
    ("library_publish_replacements", "journal_id", "library_publish_journal", "CASCADE"),
    ("library_publish_resolutions", "resolved_by_user_id", "auth_users", "SET NULL"),
    ("library_recycle_bin_empties", "actor_user_id", "auth_users", "SET NULL"),
    ("library_reidentification_snapshots", "job_id", "library_operation_jobs", "CASCADE"),
    ("library_reidentification_snapshots", "local_album_id", "local_albums", "RESTRICT"),
    ("library_repair_materialization", "job_id", "library_operation_jobs", "CASCADE"),
    ("library_repair_snapshots", "job_id", "library_operation_jobs", "CASCADE"),
    ("library_retag_pairs", "new_album_id", "local_albums", "CASCADE"),
    ("library_retag_pairs", "old_album_id", "local_albums", "CASCADE"),
    ("library_review_exclusions", "local_track_id", "local_tracks", "CASCADE"),
    ("library_review_exclusions", "review_id", "library_identify_reviews", "CASCADE"),
    ("library_scan_album_moves", "run_id", "library_scan_runs", "CASCADE"),
    ("library_scan_confirmed_scopes", "confirmed_by_user_id", "auth_users", "SET NULL"),
    ("library_scan_confirmed_scopes", "run_id", "library_scan_runs", "CASCADE"),
    ("library_scan_failures", "run_id", "library_scan_runs", "CASCADE"),
    ("library_scan_inventory", "local_track_id", "local_tracks", "RESTRICT"),
    ("library_scan_inventory", "run_id", "library_scan_runs", "CASCADE"),
    ("library_scan_run_scopes", "run_id", "library_scan_runs", "CASCADE"),
    ("library_scan_runs", "requested_by_user_id", "auth_users", "SET NULL"),
    ("library_scan_unjudged_tracks", "local_track_id", "local_tracks", "CASCADE"),
    ("library_sound_analyses", "local_track_id", "local_tracks", "CASCADE"),
    ("library_track_hand_matches", "local_track_id", "local_tracks", "CASCADE"),
    ("library_track_hand_matches", "matched_by_user_id", "auth_users", "SET NULL"),
    ("library_track_management_identity", "local_track_id", "local_tracks", "CASCADE"),
    ("library_track_management_state", "baseline_id", "library_management_baselines", "RESTRICT"),
    ("library_track_management_state", "last_operation_job_id", "library_operation_jobs", "RESTRICT"),
    ("library_track_management_state", "local_track_id", "local_tracks", "RESTRICT"),
    ("library_track_recordings", "local_track_id", "local_tracks", "CASCADE"),
    ("library_track_sound_tags", "local_track_id", "local_tracks", "CASCADE"),
    ("library_user_album_plays", "local_album_id", "local_albums", "CASCADE"),
    ("library_user_albums", "local_album_id", "local_albums", "CASCADE"),
    ("library_user_albums", "user_id", "auth_users", "CASCADE"),
    ("library_user_stats", "user_id", "auth_users", "CASCADE"),
    ("local_album_aliases", "local_album_id", "local_albums", "RESTRICT"),
    ("local_album_artists", "local_album_id", "local_albums", "RESTRICT"),
    ("local_album_artists", "local_artist_id", "local_artists", "RESTRICT"),
    ("local_album_artwork", "local_album_id", "local_albums", "RESTRICT"),
    ("local_album_artwork_checks", "local_album_id", "local_albums", "CASCADE"),
    ("local_album_external_identities", "attempt_id", "library_identification_attempts", "RESTRICT"),
    ("local_album_external_identities", "local_album_id", "local_albums", "RESTRICT"),
    ("local_album_external_identities", "selected_by_user_id", "auth_users", "SET NULL"),
    ("local_album_lyrics_checks", "local_album_id", "local_albums", "CASCADE"),
    ("local_albums", "album_artist_id", "local_artists", "RESTRICT"),
    ("local_albums", "retired_into_album_id", "local_albums", "RESTRICT"),
    ("local_artist_aliases", "local_artist_id", "local_artists", "RESTRICT"),
    ("local_artist_external_identities", "attempt_id", "library_identification_attempts", "RESTRICT"),
    ("local_artist_external_identities", "local_artist_id", "local_artists", "RESTRICT"),
    ("local_artist_external_identities", "selected_by_user_id", "auth_users", "SET NULL"),
    ("local_artist_merge_candidates", "left_artist_id", "local_artists", "RESTRICT"),
    ("local_artist_merge_candidates", "right_artist_id", "local_artists", "RESTRICT"),
    ("local_artists", "retired_into_artist_id", "local_artists", "RESTRICT"),
    ("local_entity_source_links", "local_album_id", "local_albums", "CASCADE"),
    ("local_entity_source_links", "local_artist_id", "local_artists", "CASCADE"),
    ("local_entity_source_links", "local_track_id", "local_tracks", "CASCADE"),
    ("local_entity_source_links", "selected_by_user_id", "auth_users", "SET NULL"),
    ("local_track_aliases", "alias", "local_tracks", "CASCADE"),
    ("local_track_aliases", "local_track_id", "local_tracks", "RESTRICT"),
    ("local_track_artists", "local_artist_id", "local_artists", "RESTRICT"),
    ("local_track_artists", "local_track_id", "local_tracks", "RESTRICT"),
    ("local_track_edition_tags", "local_track_id", "local_tracks", "CASCADE"),
    ("local_track_external_identities", "attempt_id", "library_identification_attempts", "RESTRICT"),
    ("local_track_external_identities", "local_track_id", "local_tracks", "RESTRICT"),
    ("local_track_genres", "local_track_id", "local_tracks", "CASCADE"),
    ("local_track_isrcs", "local_track_id", "local_tracks", "CASCADE"),
    ("local_track_lyrics", "local_track_id", "local_tracks", "CASCADE"),
    ("local_tracks", "local_album_id", "local_albums", "RESTRICT"),
    ("media_history_imports", "user_id", "auth_users", "CASCADE"),
    ("media_imported_listens", "user_id", "auth_users", "CASCADE"),
    ("media_navidrome_folder_preferences", "user_id", "auth_users", "CASCADE"),
    ("acquire_wait_origins", "request_key, user_id", "acquire_album_waits", "CASCADE"),
    ("library_track_moves", "local_track_id", "local_tracks", "CASCADE"),
    ("library_user_partial_albums", "local_album_id", "local_albums", "CASCADE"),
    ("library_user_partial_albums", "user_id", "auth_users", "CASCADE"),
    ("library_user_track_marks", "local_track_id", "local_tracks", "CASCADE"),
    ("library_user_track_marks", "user_id", "auth_users", "CASCADE"),
    ("media_playback_events", "user_id", "auth_users", "CASCADE"),
    ("media_scrobble_status", "user_id", "auth_users", "CASCADE"),
    ("media_scrobbler_links", "scrobbler_id", "media_scrobblers", "CASCADE"),
    ("media_scrobbler_links", "user_id", "auth_users", "CASCADE"),
    ("media_scrobbler_sends", "user_id, scrobbler_id", "media_scrobbler_links", "CASCADE"),
    ("personal_mix_approvals", "reviewed_by_id", "auth_users", "SET NULL"),
    ("personal_mix_approvals", "user_id", "auth_users", "CASCADE"),
    ("request_history", "reviewed_by_id", "auth_users", "SET NULL"),
    ("request_history", "user_id", "auth_users", "SET NULL"),
    ("request_history_dismissals", "musicbrainz_id_lower", "request_history", "CASCADE"),
    ("request_history_dismissals", "user_id", "auth_users", "CASCADE"),
    ("request_history_requesters", "musicbrainz_id_lower", "request_history", "CASCADE"),
    ("request_history_requesters", "user_id", "auth_users", "CASCADE"),
    ("search_jobs", "user_id", "auth_users", "CASCADE"),
    ("spotify_auth_requests", "user_id", "auth_users", "CASCADE"),
    ("user_connections", "user_id", "auth_users", "CASCADE"),
    ("user_listening_prefs", "user_id", "auth_users", "CASCADE"),
    ("user_quotas", "user_id", "auth_users", "CASCADE"),
    ("wanted_seen_candidates", "release_group_mbid_lower", "wanted_watches", "CASCADE"),
    ("wanted_watches", "user_id", "auth_users", "CASCADE"),
];

/// Every foreign key in the schema is listed in [`FOREIGN_KEYS`] with its
/// ON DELETE action, the list names no other key, and only the listed one
/// sets an ON UPDATE action.
#[test]
fn every_foreign_key_keeps_its_delete_action() {
    let connection = migrated();
    let mut found = Vec::new();
    for table in table_names(&connection) {
        let rows: Vec<(i64, String, String, String, String)> = connection
            .prepare(
                "SELECT id, \"table\", \"from\", on_update, on_delete \
                 FROM pragma_foreign_key_list(?1) ORDER BY id, seq",
            )
            .unwrap()
            .query_map([&table], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let mut keys: BTreeMap<i64, (String, Vec<String>, String, String)> = BTreeMap::new();
        for (id, parent, column, on_update, on_delete) in rows {
            keys.entry(id)
                .or_insert_with(|| (parent, Vec::new(), on_update, on_delete))
                .1
                .push(column);
        }
        for (parent, columns, on_update, on_delete) in keys.into_values() {
            // A wait's facts follow its key, which a Retry changes.
            let follows = table == "acquire_wait_origins" && parent == "acquire_album_waits";
            assert_eq!(
                on_update,
                if follows { "CASCADE" } else { "NO ACTION" },
                "{table}({}) sets ON UPDATE; list it here first",
                columns.join(", ")
            );
            found.push((table.clone(), columns.join(", "), parent, on_delete));
        }
    }
    found.sort();
    let mut listed: Vec<(String, String, String, String)> = FOREIGN_KEYS
        .iter()
        .map(|(table, columns, parent, action)| {
            (
                (*table).to_owned(),
                (*columns).to_owned(),
                (*parent).to_owned(),
                (*action).to_owned(),
            )
        })
        .collect();
    listed.sort();
    let missing: Vec<_> = found.iter().filter(|key| !listed.contains(key)).collect();
    let extra: Vec<_> = listed.iter().filter(|key| !found.contains(key)).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "in the schema, not listed: {missing:#?}\nlisted, not in the schema: {extra:#?}"
    );
}

/// The records a person relies on to undo or explain a decision cannot be
/// rewritten: each immutability trigger refuses its statement, and the row
/// stays as written.
#[test]
fn immutable_records_refuse_change() {
    let connection = migrated();
    // The rows stand alone: no album, track or user behind them.
    connection
        .execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO library_management_metadata_snapshots (id, provider, entity_kind,
                 entity_id, input_hash, canonical_payload_json, payload_sha256, fetched_at)
                 VALUES ('s1', 'musicbrainz', 'release', 'r1', printf('%064d', 0), '{}',
                 printf('%064d', 1), 1);
             INSERT INTO library_custom_edition_manifests (id, local_album_id, version,
                 release_group_mbid, album_title, album_artist_name, source_album_revision,
                 input_revision, content_hash, sealed_by_user_id, sealed_at)
                 VALUES ('m1', 'al1', 1, 'rg1', 'A', 'B', 1, 'i', 'h', 'u1', 1);
             INSERT INTO library_custom_edition_tracks (manifest_id, ordinal, local_track_id,
                 source_track_revision, stat_revision, tag_revision, title, artist_name,
                 album_title, album_artist_name, disc_number, track_number)
                 VALUES ('m1', 0, 't1', 1, 's', 't', 'T', 'B', 'A', 'B', 1, 1);
             INSERT INTO library_identification_attempts (id, local_album_id, trigger,
                 input_tag_revision, input_policy_revision, input_file_revision,
                 matcher_version, state, terminal_reason_code, started_at, completed_at)
                 VALUES ('a1', 'al1', 'scan', 't', 'p', 'f', 'm', 'identified', 'OK', 1, 2);",
        )
        .unwrap();
    for (statement, message) in [
        (
            "UPDATE library_management_metadata_snapshots SET fetched_at = 2",
            "management metadata snapshots are immutable",
        ),
        (
            "UPDATE library_custom_edition_manifests SET album_title = 'X'",
            "custom edition manifests are immutable",
        ),
        (
            "UPDATE library_custom_edition_tracks SET title = 'X'",
            "custom edition tracks are immutable",
        ),
        (
            "UPDATE library_identification_attempts SET terminal_reason_code = 'X'",
            "identification attempts are immutable",
        ),
    ] {
        let refused = connection.execute(statement, []).unwrap_err();
        assert!(
            refused.to_string().contains(message),
            "{statement}: {refused}"
        );
    }
    assert_eq!(
        texts(
            &connection,
            "SELECT (SELECT fetched_at FROM library_management_metadata_snapshots) || ' ' ||
                    (SELECT album_title FROM library_custom_edition_manifests) || ' ' ||
                    (SELECT title FROM library_custom_edition_tracks) || ' ' ||
                    (SELECT terminal_reason_code FROM library_identification_attempts)",
            []
        ),
        ["1 A T OK"]
    );
}

/// Each table in `server/table-owners.txt` with the area listed above it.
/// A table listed twice or an area nobody knows fails here.
fn table_owners() -> BTreeMap<&'static str, &'static str> {
    const AREAS: [&str; 10] = [
        "kernel", "auth", "plugins", "app", "compat", "media", "tool", "acquire", "catalog",
        "library",
    ];
    let mut owners = BTreeMap::new();
    let mut area = None;
    for line in include_str!("../../../table-owners.txt")
        .lines()
        .map(str::trim)
    {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            assert!(AREAS.contains(&name), "unknown area {name}");
            area = Some(name);
            continue;
        }
        let area = area.expect("every table is listed under an area");
        assert!(
            owners.insert(line, area).is_none(),
            "{line} is listed twice"
        );
    }
    owners
}

/// Every table in the migrated schema is listed once in
/// `server/table-owners.txt` under a known area, and the list names no
/// table the schema lacks.
#[test]
fn every_table_has_one_owner() {
    let owners = table_owners();

    // The search index keeps internal tables of its own under its name.
    let tables: Vec<String> = table_names(&migrated())
        .into_iter()
        .filter(|name| !name.starts_with("local_tracks_fts_"))
        .collect();
    let unowned: Vec<&String> = tables
        .iter()
        .filter(|name| !owners.contains_key(name.as_str()))
        .collect();
    assert!(
        unowned.is_empty(),
        "no owner in table-owners.txt: {unowned:?}"
    );
    let stale: Vec<&&str> = owners
        .keys()
        .filter(|name| !tables.iter().any(|table| table == *name))
        .collect();
    assert!(stale.is_empty(), "listed but not in the schema: {stale:?}");
}

/// The auth enums are exactly what the auth tables' CHECKs list, in order.
#[test]
fn auth_checks_list_exactly_the_code_values() {
    use droppedneedle_auth::Role;
    use droppedneedle_auth::federated::password_import::HashScheme;
    use droppedneedle_auth::session::store::SessionKind;

    let connection = migrated();
    let mut schemas = BTreeMap::new();
    for table in ["auth_users", "auth_tokens", "auth_providers"] {
        let sql = texts(
            &connection,
            "SELECT sql FROM sqlite_master WHERE name = ?1",
            [table],
        );
        schemas.insert(table, sql[0].clone());
    }
    let listed = |table: &str, column: &str| -> Vec<String> {
        let sql = &schemas[table];
        let marker = format!("CHECK({column} IN (");
        let values = &sql[sql.find(&marker).expect("the column has a CHECK") + marker.len()..];
        values[..values.find(')').expect("the list ends")]
            .split(',')
            .map(|value| value.trim().trim_matches('\'').to_owned())
            .collect()
    };
    assert_eq!(
        listed("auth_users", "role"),
        Role::ALL.map(|role| role.as_str().to_owned())
    );
    assert_eq!(
        listed("auth_tokens", "session_kind"),
        SessionKind::ALL.map(|kind| kind.as_str().to_owned())
    );
    assert_eq!(
        listed("auth_providers", "hash_scheme"),
        HashScheme::ALL.map(|scheme| scheme.as_tag().to_owned())
    );
    for kind in SessionKind::ALL {
        assert_eq!(SessionKind::parse(kind.as_str()), Some(kind));
    }
    assert_eq!(SessionKind::parse("superuser"), None);
}

/// Every table is STRICT and every column named as a point in time holds
/// integer milliseconds. Only SQLite's own tables and the search index (a
/// virtual table and its shadow tables) are not STRICT.
#[test]
fn every_table_is_strict_and_every_time_is_an_integer() {
    let connection = migrated();
    let loose = texts(
        &connection,
        "SELECT name FROM pragma_table_list WHERE schema = 'main' AND type = 'table' \
         AND strict = 0 AND name NOT LIKE 'sqlite_%' ORDER BY name",
        [],
    );
    assert!(loose.is_empty(), "not STRICT: {loose:?}");
    let times = texts(
        &connection,
        "SELECT m.name || '.' || c.name || ' ' || c.type \
         FROM sqlite_master m, pragma_table_info(m.name) c \
         WHERE m.type = 'table' AND c.name LIKE '%!_at' ESCAPE '!' \
         AND upper(c.type) <> 'INTEGER' ORDER BY 1",
        [],
    );
    assert!(times.is_empty(), "times that are not integers: {times:?}");
}
