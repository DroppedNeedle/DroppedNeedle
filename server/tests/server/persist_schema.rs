//! Schema: the baseline and the runner, the schema conventions, the
//! declared statements, and the rule for rebuilding a referenced table.
//! The scratch databases live in memory, except where a test needs a file.

use std::collections::BTreeMap;
use std::time::Instant;

use droppedneedle_kernel::db::statement::{Declared, Schema, StatementFile};
use droppedneedle_kernel::db::{Chain, SchemaError, migrate, migrate_file};
use droppedneedle_kernel::schema::{BRIDGE_FROM, CHAIN, MIGRATIONS, latest_version};
use regex::Regex;
use rusqlite::Connection;

use crate::common::ScratchDir;
use crate::common::sources::{is_sql_file, split_literals, workspace_sources};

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
fn schema_rows(connection: &Connection) -> Vec<(String, String, String, Option<String>)> {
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

/// A fresh database stamps the latest version and holds the singleton and
/// sentinel rows the services expect to exist. Running the migrations again
/// is a clean no-op: version stable, seeds single.
#[test]
fn fresh_migrate_marks_version_and_seeds() {
    let connection = migrated();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), latest_version());
    assert_eq!(table_names(&connection).len(), 243);
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger'"
        ),
        112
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

/// The SHA-256 of every file in `server/migrations/`. A file on `main` is
/// never edited, renumbered or removed: a schema change is a new file, and
/// a new file adds its line here.
const SHIPPED: &[(&str, &str)] = &[
    (
        "0135_baseline.sql",
        "f6ce70cd4b72a35a9a63cd4703e7eee02223b1e698c90e486d70ede20bbe5e23",
    ),
    (
        "0136_acquire_held_reasons.sql",
        "52c71063cc661dc3c72195099a8c4ba31cfb430e3d25030a0ad12824483c30f0",
    ),
    (
        "0137_library_scan_indexes.sql",
        "5fe5a1867a748067bc2576d474c08c9eb87a587125d58f88e3f01a1fbfd31a84",
    ),
    (
        "0138_lookup_indexes.sql",
        "13b2851a45637374ae7110ac736df4af04c4df675c873ad71dbaad14b35bab5d",
    ),
    (
        "0139_library_album_listing_revision.sql",
        "69eb3c40823acb9fb3587426ccd6c5a5e488c80e1c92ee95d367e830ac24b085",
    ),
    (
        "0140_artist_join_undo.sql",
        "f3fc8b836d93a8189b46d92fd63eb010ec44d69dc084a0bebf1f498fd0d826c2",
    ),
    (
        "0141_import_folder.sql",
        "3153174e8569240731263a2052b291b19b758dd6e32bb633c6658fb7bbc96473",
    ),
    (
        "0142_management_applied_release.sql",
        "d4c8cd38822f03c2845a8ebd8a5ac0e2d2d100380aa34b7c9c690b81cb389663",
    ),
    (
        "0143_appearance.sql",
        "d46dde6a7c8cb71c45698a7daa1e27dfe9f86dbbbbc465492d964060da2512c4",
    ),
    (
        "0144_v3_cover_paths.sql",
        "930574621d42b5857f928daec93146f506e6a14b900d3f825d2215af010127f8",
    ),
    (
        "0145_v3_recycle_bin_marks.sql",
        "0f4d672ae37160275b52a9a7ef61945ba26f81042b2374566f2c49feab411cc1",
    ),
    (
        "0146_v2_recycle_bin_paths.sql",
        "209f36d809799bb4e7a8c80bdc39344f04aff470c4d275be1d57e99182224a26",
    ),
    (
        "0147_management_written_stat.sql",
        "416464a8803407293e0c21a3a3b3ba2c18e02dfd91158ce3bdb936ac9985ea19",
    ),
    (
        "0148_download_quarantine_reason.sql",
        "6dd9190f517b20a1ab8f3f6ac546ed1d70e9e29385f4f6e7c02f6967b610473e",
    ),
    (
        "0149_playlist_members.sql",
        "c6aaabe169099a26500fccae2ca5dc27ba14466a9cdbc75e50080b04fe0d1f73",
    ),
    (
        "0150_playlist_local_source.sql",
        "f55b5fe55aebab155d8114f61d0ef3e68bc9ee643651a7786b45676a4a798706",
    ),
    (
        "0151_auth_display_name_chosen.sql",
        "f3726ab1956bc587398b9b40fda101bf52d1c454386a9c7161d503008fb31409",
    ),
    (
        "0152_playlist_unlinked_entries.sql",
        "637f4833cb49e7c5678f31df2c463a0ed6ff4f8c6064df1d8327dd661d3c3ee5",
    ),
    (
        "0153_local_track_isrcs.sql",
        "cd4ddee023119ba0a705bee354c3d7234d978b8584de72949398354a2c863e8b",
    ),
    (
        "0154_library_scan_confirmed_scopes.sql",
        "41aee22cc7a19f69fefee51e79499455b480475502e0dff08c9ce5d41eb8e150",
    ),
    (
        "0155_library_loudness_measurements.sql",
        "6d53788e67ce93e42735f99e4cd5451a236b2005f8b261c75cf05f76ce304da6",
    ),
    (
        "0156_download_attempts_deezer.sql",
        "63ce857b68c35e1e4094de1cc92eac0d296b2dc34449dc3aed23b1a12c665abf",
    ),
    (
        "0157_media_playback_events.sql",
        "53b57f329b5c0eac69a90d7b9b3402da446bf3001ba517ef341b0ab5f22b9d95",
    ),
    (
        "0158_play_history_user_cascade.sql",
        "228a517b9f45ca71403476e314f5759f0731933576d9345c85cf918b31d3d58d",
    ),
    (
        "0159_discover_feedback.sql",
        "171fb0511674ef464e9e6d883bb199dd2c031c90814a2e8fad82b5d9cf1f9b05",
    ),
    (
        "0160_discover_picks.sql",
        "d938a966ff6114bfb93eb6928843b05196ca5937b0aa69adf3e752712547be78",
    ),
    (
        "0161_listening_history.sql",
        "8320c7052fc7186cdcab1cf30426d3aeaf694678a9f1a84b1ad0f1edca921a5b",
    ),
    (
        "0162_kept_facts.sql",
        "9266c0f45ccb7b2d2ca23d70029b3f48b5f2eab8530bac60ecc9ebdc030ae7a5",
    ),
    (
        "0163_taste_groups.sql",
        "f0b4bf32802c8e684b081146b4de3ece1a255fb18b267c942584a0133ba704d8",
    ),
    (
        "0164_discover_pool.sql",
        "001749c613ff6b85165b3889ad81875e607f1ff26c78b10aec992a80d45d20d8",
    ),
    (
        "0165_discover_tunings.sql",
        "7152b80406102ccecfca548fda7a0a69c2bd3fb0f5c12c546462dd40e3661af2",
    ),
    (
        "0166_playlist_entry_isrcs.sql",
        "f922b00f2c3648386c251061d5d6a97c062da5c99897a366f6052ea30bf44247",
    ),
    (
        "0167_request_batch_sources.sql",
        "077e5773856ebe6c8e02fa7997a9d6a09f3192076a6cdf3a96b4eb71623f9c0a",
    ),
    (
        "0168_later_albums.sql",
        "4f9aa6692cc7024c8fc2a0ae39b485de626cb4297844c77a26d0b43cc567f80e",
    ),
    (
        "0169_playlist_source_songs.sql",
        "b8cf02e4357a3c34d3041f2824dc89bd98ae21d5a4666e4a37ec48bf8e6836f3",
    ),
    (
        "0170_playlist_syncs.sql",
        "b20ac5bcccd90548022449d986bf89a8d9f28fe740f5e2a295e8fb474edfb509",
    ),
    (
        "0171_app_connect_sessions.sql",
        "45ac54c0a284d83543aa4461071aed1a25b3e1d23e7a976fcd18b5352ac266fd",
    ),
    (
        "0172_weekly_sets.sql",
        "2e0175f71ab051a9d139be0c8d4250d091179552c786a738496b524071f68f86",
    ),
    (
        "0173_drop_durable_loops.sql",
        "1a4ae17eb87b07c6c66a9c7ac256e7623a13a52d41ccf979c65403f514396aeb",
    ),
    (
        "0174_album_primary_format.sql",
        "63e2a6a2d00f042e46f40e2a999c5f875b4e003add30e654caf11717a7733feb",
    ),
    (
        "0175_loudness_edges.sql",
        "e378e687719d946eb8fb84c7565ce818754b56e4aeb2d484b9c3113e5e6abdde",
    ),
    (
        "0176_rotation_lists.sql",
        "50d97def1285f6d22d736f10aeac057815816ff725a2b13bef80d505325a1174",
    ),
    (
        "0177_stated_artists.sql",
        "85f708b264e0467d214f294671edceae3401d87c217eae98132c68646bc1a5a5",
    ),
    (
        "0178_cached_page_kinds.sql",
        "171e4d7b6009d00b27acfe012a244cf89aff77d47bea3ec7f2d795660c7c020a",
    ),
    (
        "0179_section_switches.sql",
        "3d6fe4f8d8784b9d58f87554ce4252a4377b982ca80c52cb6e909a05aaa72df6",
    ),
    (
        "0180_tuning_statements.sql",
        "5be94c62f5adee547e372b77983123bd6fbae88c9fa95a735b4b1a10a0cd4555",
    ),
    (
        "0181_band_links.sql",
        "2c428dfdaba9a07d89da84511d8ecff53037389a53e4ce96d01632dc120027c4",
    ),
    (
        "0182_discover_depth.sql",
        "55f852492e310599672bb3b172ad1c38bacd8c83cb1a35d0cc42cdc4098dc97a",
    ),
    (
        "0183_library_sound_analyses.sql",
        "4500e209fc37c4f063ff0482460ec9b9b356c312cdd797ce65c2be2b983e90ee",
    ),
    (
        "0184_daily_mixes.sql",
        "4966b349ce02691b4531ecd62d5ead95d4fd9ea5c041749ba71fa00f08892e28",
    ),
    (
        "0185_discover_app_playlists.sql",
        "3240dd59344c8bc45687d104e938badc25ed7bfd84b7495a26f9fc7b058c1095",
    ),
    (
        "0186_efficiency_indexes.sql",
        "e533d65d291d90201300d201f3b2f36beacfa61af633c52dd167db1821fd7054",
    ),
    (
        "0187_forget_empty_album_custom_editions.sql",
        "3c16a93b9cebb4c2af6130c1bdd65d2f1fc74a715967cc95377170fa0a4b8d04",
    ),
    (
        "0188_sidebar_expanded.sql",
        "43ea5ee54d6c654600eed93d64bee7320f53f2c16698c59df5eaecc69b4acb7f",
    ),
    (
        "0189_metadata_snapshots_expiry_index.sql",
        "850ba64e471bb415cbfbbb233bfc1851b406bb851ed6f4d206ec0da6739b24d3",
    ),
    (
        "0190_lastfm_scrobbling_only.sql",
        "ce2f3878941389a98265f22ee6a6dcb96a49e51e7746d4e12ad8f0f744057618",
    ),
    (
        "0191_media_scrobble_status.sql",
        "be5948801a3d0ecf341f0e36cb883671682ad20d1f7c863b56bcba5a82c430e2",
    ),
    (
        "0192_api_keys.sql",
        "f96b0c4b1ae116e40c17af4e45d079cc4864e8e80c2cc8936574fdfe056f0349",
    ),
    (
        "0193_library_publish_swaps_and_sidecars.sql",
        "8c8d40ec1ac74a862d3c115c133614b41d9b3a64f04ea5a39d26691f8a70b653",
    ),
    (
        "0194_compat_shares.sql",
        "0a9905923c6c6a98c3f9e3fdd6f5d5518b8a5d9aa9f676c2cb46ff0f54b83ed4",
    ),
    (
        "0195_needle_drop_list.sql",
        "7234db8815b3c036a10c665d20e900b81574445e11c66685a1029f563383851d",
    ),
    (
        "0196_year_review_include_listens.sql",
        "72f4f70d88b621b2f021d43d58c7522098aa4341fd158cfee815ba10b4bd9055",
    ),
    (
        "0197_playlist_folders.sql",
        "4aa8fc164ad39728ba292defcdbf947474d27aedefaefba8bf23b638817816e1",
    ),
    (
        "0198_smart_playlists.sql",
        "52ebf57cc6e6ad2f468a1b4ea8cb52e3832ab29bc05d53c9121e9678c72eaad5",
    ),
    (
        "0199_track_popularity_appearance.sql",
        "c0d08cce536ca0c6b431f5f32888d2b0b89e7b9b7a98a92892688c16abd06b28",
    ),
    (
        "0200_play_history_user_artist.sql",
        "14f4cfe6ef6ff5c0d2fc3c03a524b3504bed471a8eda1fcabe887da37f4d329a",
    ),
    (
        "0201_multi_album_artist_ownership.sql",
        "f6e1230ad6cc9ac2fcc20bc08985d1d05dd032d3da9178a8db5d687891bab09b",
    ),
    (
        "0202_download_tasks_cleared_at.sql",
        "28817c9f4f981afa6e2a386d34eadf485f8f4edf788609dcd3aa3b2b6ae0ed84",
    ),
    (
        "0203_scan_inventory_scope_index.sql",
        "8c9bcbcd053e733d840fae7a9ef5f097829d0db0001305885f4c1fc34cf68bdc",
    ),
    (
        "0204_page_layouts.sql",
        "56cbe5bc1795fa80609d5d75804614b7b7c4fa6c30b55beb4b4486df19810e26",
    ),
    (
        "0205_format_stats_codec.sql",
        "8a7fa7d8ddce36287e6a193e5d6e204dcf9af3d511619cc2fd3cb53811e9d297",
    ),
    (
        "0206_track_management_artwork.sql",
        "3fb4d0ba1161743568b338d624535803a63ea997c78eb71ab412a7625d53ad2e",
    ),
    (
        "0207_custom_cards.sql",
        "10ad100756b1743481364c47750b145a4ebf45f93854c5816f2870b38a6802f8",
    ),
    (
        "0208_efficiency_indexes_wave.sql",
        "2c99b0c009f90e0b3b76eff65d5b0f3f3db76c6d72027bdfccc3a55b6f1eee50",
    ),
    (
        "0209_trigger_guards_and_perf.sql",
        "6184e7ef69637faa6ea248f11db65e886dc194b65872f2efc73fa0046c1910ef",
    ),
    (
        "0210_local_track_isrcs.sql",
        "0d330b86563a4056366cf822647f4824fd11dadfca320e34d62e28bebd74a84e",
    ),
    (
        "0211_album_original_sort_date.sql",
        "3df94bf42f5153cac46947f9d8c6918c05d4ca9543a4ede104e8f94c0fe7edeb",
    ),
    (
        "0212_server_play_counts.sql",
        "3dc640b6237e2d9597a32eef0947dad2103665baf17de706db759fe444f042a1",
    ),
    (
        "0213_direct_track_order.sql",
        "8b6387603ae1ba37d96d6c4def41002498b2624aef46572d48b1c9d9df56cbba",
    ),
    (
        "0214_compat_share_kind.sql",
        "d1ae36a02aafe7cac39271573e68432c37a39610bde3ac9fc3b8cc4b211ad144",
    ),
    (
        "0215_catalog_jams.sql",
        "07c4bd3545a044c417903b8ddb209cdc1873075c06ade29230982ad4f4ce39bc",
    ),
    (
        "0216_catalog_jam_guests.sql",
        "51260741ec1274d11a285db9d6b6bf93791e4961ad73cbde8eaae76da2fe2a85",
    ),
    (
        "0217_jam_members_steer.sql",
        "a1b6ffb2c54903e892e7a04c426f6ec800257cc1b67901fee87e83bcba64f155",
    ),
    (
        "0218_split_joined_genres.sql",
        "018e7a1be870e99ad412ac6cec87ef9a2c4178c5560c14f75b654ea15def7d25",
    ),
    (
        "0219_smart_playlist_sync.sql",
        "4cb8f56a7fd3a93cae11cce82d431fa851fbd92162aec1a8bb67890e5411f221",
    ),
    (
        "0220_smart_playlist_rules.sql",
        "5f36c784605a05f2cccac07d360a06ffd6af79f5395f63df2e013cc68e5db5f2",
    ),
    (
        "0221_live_event_providers.sql",
        "ef4e8648ca0c5a63fdc1e920ed778fe8314c8ed5d8fbb1d78ebe1ce25f597486",
    ),
    (
        "0222_verified_recordings.sql",
        "15f02c850d9e8f33bdf56f8403020a518b7084ad4871d267e8abf0fee8ee6619",
    ),
    (
        "0223_shared_recording_ratings.sql",
        "9d9e9ac4ee0dec81fa48f429f9fa8d111a9b8ec6ec204573002f6a062b880c68",
    ),
    (
        "0224_app_connect_in_app_approval.sql",
        "9648aa7d8abdd4196109a016424bbcc7d98e6ca6307b59c7c02c4bbd4d05f1a4",
    ),
    (
        "0225_identify_backlog_and_root_top_indexes.sql",
        "a2e3e163bbb365501e57f1017047591b144810864fa11bc7a4810a80a11c1d51",
    ),
    (
        "0226_identify_claim_order_index.sql",
        "bc7ac8b58da251b6919c9c650a8fbe22342ce9c4f4b833009087959e20aa52de",
    ),
    (
        "0227_local_tracks_root_depth_index.sql",
        "6ecffae7b9ec88dc0d117fecf81ba829a948cfeb5215d9edbd197f90a5d44aaf",
    ),
    (
        "0228_drop_identification_pause_switch.sql",
        "7cc65e9ccaad205c3bdd7c37fb138f49ff66e209087b8214b4d0fd7dafc106f7",
    ),
    (
        "0229_per_user_libraries.sql",
        "60da45d12fbb7d11872a96c3466b8e1b910bc2add36d17f8357de3e3d4d08854",
    ),
    (
        "0230_holdings_write_perf.sql",
        "dbac190fba177400a94422babdb9e87f30025533a3b91868a2d3785c5ee524d1",
    ),
    (
        "0231_library_user_stats.sql",
        "c9b5a3a5a7418e8f8d9c703ad8d5b022eb0548ac3370648e44496e212605a7db",
    ),
    (
        "0232_album_indexed_track_count.sql",
        "efacb7ed38fe135b628ef19432cd0c584856c96d62da8fd1b8973b76b56b7cb0",
    ),
    (
        "0233_scrobble_servers.sql",
        "57385350d2cf6c2474feb6b00a09278e92072c8e0b28c28fd7a3c5f3b9246a81",
    ),
    (
        "0234_smart_playlist_sorts.sql",
        "5f63cc24c87e7e95bb6ccfcac119dad72165dff298160bc24ea6f60af9815402",
    ),
    (
        "0235_compat_smart_playlists_switch.sql",
        "ba427ce0640d1caca2d1bf131e9ae5a0a1c25db153c75fd6bb160faac74a8ed9",
    ),
    (
        "0236_css_themes.sql",
        "8a82097fcd5c815a5527c34ce62eeb380fb1a09f08cb806b2cabff214225c2ea",
    ),
    (
        "0237_css_theme_sharing.sql",
        "e5e115b7201c52a41b4bad29f47320776642058c2e2c780b0468d65720f3bce4",
    ),
    (
        "0238_playlist_track_batches.sql",
        "2e9a55cca1d41a91d963530a0c693c54a038e6d86945fe45cb14bea8008f1794",
    ),
    (
        "0239_acquire_held_audio_specs.sql",
        "06de7740cd3bf737323f4dcb829ae31cb79aecc8dadee2a588af65e7326e264d",
    ),
    (
        "0240_notifications.sql",
        "bb3514aaa63132de7ab8c1709e2aed7cad5350706e2f9a1ba9ab4b18b6ee8e90",
    ),
    (
        "0241_acquire_held_tags_unsupported.sql",
        "97f5fbb12b236b30be2341f6ea0c8843eaaaebf7d0bd6e1b33290cf9bcacb9fe",
    ),
    (
        "0242_playlist_missing_album_index.sql",
        "dfa08680ec8494f54ffcf71aa3f174c75ede4b3e036808b67de3f2abf4811a27",
    ),
    (
        "0243_import_request_batches.sql",
        "bd4d648abac98b67147566be826c8c761ee6eea9f56838011b4b328144e79558",
    ),
    (
        "0244_sound_engine_unleashed.sql",
        "967505fa146c21b277af2dfdab19af4df6403e4b284529782a1ad86fcb9df1aa",
    ),
];

/// 0232 adds `local_albums.indexed_track_count`, backfills it from indexed
/// tracks, and keeps it and `has_indexed_track` equal to recomputed source
/// counts inside `trg_user_album_plays_track_{insert,delete,update}` with zero
/// new tables or triggers.
#[test]
fn album_indexed_track_count_upgrade_and_triggers_match_tracks() {
    let dir = ScratchDir::new("album-indexed-track-count-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 232)
        .expect("migration 232");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    let album = |id: &str| {
        format!(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_id, grouping_source, created_at, updated_at)
             VALUES ('{id}', 'r', '{id}', 'A', 'a', '00000000-0000-4000-8000-000000000002',
                 'automatic', 1, 1);"
        )
    };
    let track = |id: &str, album_id: &str, availability: &str| {
        format!(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path,
                 relative_path, path_hash, file_size_bytes, file_mtime_ns,
                 stat_revision, title, title_folded, album_title, album_title_folded,
                 file_format, availability, ingest_source, imported_at, membership_source)
             VALUES ('{id}', '{album_id}', 'r', '/m/{id}.flac', '{id}.flac', 'h-{id}',
                 1000, 1, '1:1', '{id}', '{id}', 'A', 'a', 'flac', '{availability}',
                 'scan', 1, 'automatic');"
        )
    };
    connection
        .execute_batch(&format!(
            "{} {} {} {} {} {} {}
             UPDATE local_albums SET has_indexed_track = 1 WHERE id = 'a3';",
            album("a1"),
            album("a2"),
            album("a3"),
            track("t1", "a1", "indexed"),
            track("t2", "a1", "indexed"),
            track("t3", "a1", "missing"),
            track("t4", "a2", "indexed"),
        ))
        .unwrap();
    let before_schema = schema_rows(&connection);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 232);
    let after_schema = schema_rows(&connection);
    let object_names = |rows: &[(String, String, String, Option<String>)]| -> Vec<String> {
        rows.iter()
            .map(|(kind, name, _, _)| format!("{kind} {name}"))
            .collect()
    };
    assert_eq!(
        object_names(&after_schema),
        object_names(&before_schema),
        "0232 adds no new tables, indexes, or triggers"
    );
    let mismatches: i64 = scalar(
        &connection,
        "SELECT COUNT(*) FROM local_albums a
         WHERE a.indexed_track_count IS NOT (
             SELECT COUNT(*) FROM local_tracks t
             WHERE t.local_album_id = a.id AND t.availability = 'indexed'
         ) OR a.has_indexed_track IS NOT (a.indexed_track_count > 0)",
    );
    assert_eq!(
        mismatches, 0,
        "0232 backfill sets indexed_track_count and re-derives has_indexed_track"
    );
}

/// 0233 adds the admin-listed scrobble servers, each person's link to one,
/// and the counted plays waiting for them: all empty, STRICT, with the CHECKs
/// and cascades the delivery pipeline relies on.
#[test]
fn scrobble_servers_upgrade_adds_three_empty_tables() {
    let dir = ScratchDir::new("scrobble-servers-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 233)
        .expect("migration 233");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 232);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) \
             VALUES ('u1', 'One', 1), ('u2', 'Two', 1);",
        )
        .unwrap();
    let before_schema = schema_rows(&connection);
    let users = table_rows(&connection, "auth_users", "rowid, *");
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 233);
    assert_eq!(table_rows(&connection, "auth_users", "rowid, *"), users);
    let mut after_schema = schema_rows(&connection);
    let added_tables = [
        "media_scrobblers",
        "media_scrobbler_links",
        "media_scrobbler_sends",
    ];
    for table in added_tables {
        let sql = after_schema
            .iter()
            .find(|(kind, name, _, _)| kind == "table" && name == table)
            .and_then(|(_, _, _, sql)| sql.clone());
        assert!(
            sql.as_deref().is_some_and(|sql| sql.contains("STRICT")),
            "{table}: {sql:?}"
        );
        if table != "media_scrobblers" {
            assert!(
                sql.as_deref()
                    .is_some_and(|sql| sql.ends_with("WITHOUT ROWID")),
                "{table} is WITHOUT ROWID: {sql:?}"
            );
        }
        assert_eq!(
            scalar(&connection, &format!("SELECT COUNT(*) FROM {table}")),
            0,
            "{table} starts empty"
        );
    }
    for table in added_tables {
        after_schema.retain(|(_, name, _, _)| name != table);
    }
    for index in [
        "media_scrobblers_name",
        "media_scrobbler_links_scrobbler",
        "sqlite_autoindex_media_scrobblers_1",
    ] {
        assert!(
            after_schema
                .iter()
                .any(|(kind, name, _, _)| kind == "index" && name == index),
            "index {index}"
        );
        after_schema.retain(|(_, name, _, _)| name != index);
    }
    let mut expected = before_schema;
    expected.sort();
    assert_eq!(after_schema, expected, "nothing else changes");

    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             INSERT INTO media_scrobblers (id, name, base_url, enabled, created_at, updated_at)
             VALUES ('s1', 'Koito', 'https://koito.example/apis/listenbrainz', 1, 1, 1),
                    ('s2', 'Maloja', 'http://maloja:42010/apis/listenbrainz', 1, 1, 1);
             INSERT INTO media_scrobbler_links
                 (user_id, scrobbler_id, token_sealed, enabled, confirmed, problem, problem_at,
                  created_at, updated_at)
             VALUES ('u1', 's1', 'v3:token', 1, 1, NULL, NULL, 1, 1),
                    ('u1', 's2', NULL, 0, 0, 'address_changed', 2, 1, 2),
                    ('u2', 's1', 'v3:other', 1, 0, 'unreachable', 3, 1, 3);
             INSERT INTO media_scrobbler_sends (user_id, scrobbler_id, played_at, play_id)
             VALUES ('u1', 's1', 1000, 'play-1');",
        )
        .unwrap();
    for bad in [
        "INSERT INTO media_scrobblers (id, name, base_url, created_at, updated_at) \
             VALUES ('x', '  ', 'https://x.example', 1, 1)",
        "INSERT INTO media_scrobblers (id, name, base_url, created_at, updated_at) \
             VALUES ('x', 'K lip', 'ftp://x.example', 1, 1)",
        "INSERT INTO media_scrobblers (id, name, base_url, created_at, updated_at) \
             VALUES ('x', 'koito', 'https://x.example', 1, 1)",
        "INSERT INTO media_scrobblers (id, name, base_url, enabled, created_at, updated_at) \
             VALUES ('x', 'Other', 'https://x.example', 2, 1, 1)",
        "INSERT INTO media_scrobbler_links \
             (user_id, scrobbler_id, enabled, created_at, updated_at) \
             VALUES ('u2', 's2', 2, 1, 1)",
        "INSERT INTO media_scrobbler_links \
             (user_id, scrobbler_id, enabled, problem, problem_at, created_at, updated_at) \
             VALUES ('u2', 's2', 1, 'nope', 1, 1, 1)",
        "INSERT INTO media_scrobbler_links \
             (user_id, scrobbler_id, enabled, problem, created_at, updated_at) \
             VALUES ('u2', 's2', 1, 'token_refused', 1, 1)",
        "INSERT INTO media_scrobbler_sends (user_id, scrobbler_id, played_at, play_id) \
             VALUES ('u2', 's2', 1000, 'play-x')",
    ] {
        assert!(connection.execute(bad, []).is_err(), "{bad}");
    }
    connection
        .execute("DELETE FROM auth_users WHERE id = 'u1'", [])
        .unwrap();
    assert_eq!(
        texts(
            &connection,
            "SELECT user_id || ':' || scrobbler_id FROM media_scrobbler_links ORDER BY 1",
            []
        ),
        ["u2:s1"],
        "links cascade with the account"
    );
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM media_scrobbler_sends"),
        0,
        "sends cascade with the link"
    );
    connection
        .execute("DELETE FROM media_scrobblers WHERE id = 's1'", [])
        .unwrap();
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM media_scrobbler_links"),
        0,
        "links cascade with the server"
    );
}

/// 0231 adds `idx_library_user_albums_removed` and `library_user_stats`,
/// backfills it from `library_user_albums`, keeps its revision advancing,
/// and stays in exact parity across real `holdings` writers (including
/// set-based `LAND_MANY` matching single-row `LAND`).
#[test]
fn library_user_stats_upgrade_and_triggers_match_holdings() {
    use droppedneedle_auth::{LibraryMode, LibrarySetting, Principal, Role};
    use droppedneedle_library::holdings::{self, Holder};

    let dir = ScratchDir::new("library-user-stats-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 231)
        .expect("migration 231");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    let album = |id: &str| {
        format!(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_id, grouping_source, created_at, updated_at)
             VALUES ('{id}', 'r', '{id}', 'A', 'a', '00000000-0000-4000-8000-000000000002',
                 'automatic', 1, 1);"
        )
    };
    let track = |id: &str, album_id: &str| {
        format!(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path,
                 relative_path, path_hash, file_size_bytes, file_mtime_ns,
                 stat_revision, title, title_folded, album_title, album_title_folded,
                 file_format, availability, ingest_source, imported_at, membership_source)
             VALUES ('{id}', '{album_id}', 'r', '/m/{id}.flac', '{id}.flac', 'h-{id}',
                 1000, 1, '1:1', '{id}', '{id}', 'A', 'a', 'flac', 'indexed',
                 'scan', 1, 'automatic');"
        )
    };
    connection
        .execute_batch(&format!(
            "INSERT INTO auth_users (id, display_name, created_at, library_mode, adds_need_approval) VALUES
                 ('u1', 'One', 1, 'whole', 0),
                 ('u2', 'Two', 1, 'own', 1),
                 ('u3', 'Three', 1, 'own', 0),
                 ('u4', 'Four', 1, 'own', 0);
             {} {} {} {} {} {} {}
             INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) VALUES
                 ('u1', 'a1', 'added', 100),
                 ('u1', 'a2', 'asked', 200),
                 ('u1', 'a3', 'removed', 150),
                 ('u2', 'a1', 'added', 50);",
            album("a1"),
            album("a2"),
            album("a3"),
            album("a4"),
            album("a5"),
            track("t4", "a4"),
            track("t5", "a5"),
        ))
        .unwrap();
    let before_schema = schema_rows(&connection);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 231);
    let after_schema = schema_rows(&connection);
    let changed = |rows: &[(String, String, String, Option<String>)],
                   others: &[(String, String, String, Option<String>)]| {
        rows.iter()
            .filter(|row| !others.contains(row))
            .map(|(kind, name, _, _)| format!("{kind} {name}"))
            .collect::<Vec<_>>()
    };
    assert!(
        changed(&before_schema, &after_schema).is_empty(),
        "0231 changes no existing schema object"
    );
    assert_eq!(
        changed(&after_schema, &before_schema),
        [
            "index idx_library_user_albums_removed",
            "table library_user_stats",
            "trigger trg_library_user_stats_delete",
            "trigger trg_library_user_stats_insert",
            "trigger trg_library_user_stats_update",
        ]
    );

    let revision_of = |conn: &Connection, user_id: &str| -> Option<i64> {
        conn.query_row(
            "SELECT revision FROM library_user_stats WHERE user_id = ?1",
            [user_id],
            |row| row.get(0),
        )
        .ok()
    };
    let check_parity = |conn: &Connection, step: &str| {
        let query_counts = |sql: &str| -> Vec<(String, i64, i64, i64)> {
            let mut statement = conn.prepare(sql).unwrap();
            statement
                .query_map([], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        assert_eq!(
            query_counts(
                "SELECT user_id, added_rows, asked_rows, removed_rows
                 FROM library_user_stats
                 WHERE added_rows + asked_rows + removed_rows > 0 ORDER BY user_id",
            ),
            query_counts(
                "SELECT user_id,
                        COALESCE(SUM(state = 'added'), 0),
                        COALESCE(SUM(state = 'asked'), 0),
                        COALESCE(SUM(state = 'removed'), 0)
                 FROM library_user_albums GROUP BY user_id ORDER BY user_id",
            ),
            "library_user_stats parity after {step}"
        );
        assert_eq!(
            scalar(
                conn,
                "SELECT COUNT(*) FROM library_user_stats s
                 WHERE s.added_rows = 0 AND s.asked_rows = 0 AND s.removed_rows = 0
                   AND EXISTS (SELECT 1 FROM library_user_albums a WHERE a.user_id = s.user_id)",
            ),
            0,
            "zero-count stats match empty holdings after {step}"
        );
    };

    check_parity(&connection, "backfill");
    assert_eq!(revision_of(&connection, "u1"), Some(1));
    assert_eq!(revision_of(&connection, "u3"), None);

    // Real holdings writers: single-row LAND, set-based LAND_MANY (verified
    // identical to looping single-row LAND across added/asked/old-removed/new-removed),
    // from_playlist, follow_moved_albums, follow_album, and account cascade delete.
    connection.execute("PRAGMA foreign_keys = ON", []).unwrap();
    connection
        .execute_batch(
            "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) VALUES
                 ('u3', 'a1', 'added', 100),
                 ('u3', 'a2', 'asked', 100),
                 ('u3', 'a3', 'removed', 100),
                 ('u3', 'a4', 'removed', 500),
                 ('u4', 'a1', 'added', 100),
                 ('u4', 'a2', 'asked', 100),
                 ('u4', 'a3', 'removed', 100),
                 ('u4', 'a4', 'removed', 500);",
        )
        .unwrap();
    let batch = ["a1", "a2", "a3", "a4", "a5"].map(str::to_owned);
    let u3_holder = [Holder {
        user_id: "u3".to_owned(),
        approval: true,
        asked_at: 300,
    }];
    let u4_holder = [Holder {
        user_id: "u4".to_owned(),
        approval: true,
        asked_at: 300,
    }];
    // Single-row loop on u3 vs set-based LAND_MANY on u4.
    let u3_rev = revision_of(&connection, "u3").unwrap();
    for album_id in &batch {
        holdings::land(&connection, std::slice::from_ref(album_id), &u3_holder, 600).unwrap();
    }
    holdings::land(&connection, &batch, &u4_holder, 600).unwrap();
    assert!(revision_of(&connection, "u3").unwrap() > u3_rev);
    let states_of = |uid: &str| {
        texts(
            &connection,
            "SELECT local_album_id || ' ' || state FROM library_user_albums
             WHERE user_id = ?1 ORDER BY local_album_id",
            [uid],
        )
    };
    assert_eq!(
        states_of("u4"),
        states_of("u3"),
        "set-based LAND_MANY writes the exact same album states as single-row LAND"
    );
    check_parity(&connection, "land single and batch");

    let u2 = Principal::acting_for(
        "u2".to_owned(),
        Role::User,
        LibrarySetting::from_stored(LibraryMode::Own, true),
        None,
    );
    holdings::from_playlist(
        &connection,
        &u2,
        &["t4".to_owned(), "t5".to_owned()],
        false,
        700,
    )
    .unwrap();
    check_parity(&connection, "from_playlist");

    holdings::follow_moved_albums(&connection, [("a1", "a5")]).unwrap();
    check_parity(&connection, "follow_moved_albums");

    holdings::follow_album(&connection, "a4", "a5").unwrap();
    check_parity(&connection, "follow_album");

    let u2_rev = revision_of(&connection, "u2").unwrap();
    connection
        .execute(
            "DELETE FROM library_user_albums WHERE user_id = 'u2' AND local_album_id = 'a1'",
            [],
        )
        .unwrap();
    assert_eq!(revision_of(&connection, "u2").unwrap(), u2_rev + 1);
    check_parity(&connection, "delete");

    connection
        .execute("DELETE FROM auth_users WHERE id = 'u1'", [])
        .unwrap();
    assert_eq!(revision_of(&connection, "u1"), None);
    check_parity(&connection, "account cascade delete");
}

/// 0229 gives every account the whole library with adds never waiting, has
/// everyone on a request still to be met and each watching watch's owner
/// wait for it as of their own ask (`acquire_album_waits`), and adds each
/// person's library (`library_user_albums`) empty, with its three
/// indexes and the trigger that carries `added` rows along with a song
/// moving to another album.
/// The trigger never writes over a removal and never carries an ask; rows
/// go with their account and their album; a bad mode, flag or state is
/// refused.
#[test]
fn per_user_libraries_upgrade_keeps_everyone_whole_and_follows_songs() {
    let dir = ScratchDir::new("per-user-libraries-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 229)
        .expect("migration 229");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    let album = |id: &str| {
        format!(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_id, grouping_source, created_at, updated_at)
             VALUES ('{id}', 'r', '{id}', 'A', 'a', '00000000-0000-4000-8000-000000000002',
                 'automatic', 1, 1);"
        )
    };
    let track = |id: &str, album: &str| {
        format!(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path,
                 relative_path, path_hash, file_size_bytes, file_mtime_ns,
                 stat_revision, title, title_folded, album_title, album_title_folded,
                 file_format, ingest_source, imported_at, membership_source)
             VALUES ('{id}', '{album}', 'r', '/m/{id}', '{id}', '{id}', 1, 1, '1:1', 'T', 't',
                 'A', 'a', 'flac', 'scan', 1, 'automatic');"
        )
    };
    connection
        .execute_batch(&format!(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1);
             INSERT INTO auth_users (id, display_name, role, created_at)
                 VALUES ('u2', 'Two', 'admin', 1);
             {} {} {} {} {}
             INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id, is_public)
                 VALUES ('p1', 'Road Trip', 1, 1, 'u1', 0);
             INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name,
                 artist_name, album_name, source_type, created_at, library_file_id)
                 VALUES ('e1', 'p1', 0, 'T', 'A', 'L', 'local', 1, 't1');
             INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, artist_name,
                 album_title, requested_at, status, user_id)
                 VALUES ('rg', 'rg', 'A', 'L', 1, 'imported', 'u1');
             INSERT INTO request_history_requesters (user_id, musicbrainz_id_lower,
                 requested_at) VALUES ('u1', 'rg', 1), ('u2', 'rg', 2);
             INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, artist_name,
                 album_title, requested_at, status, user_id)
                 SELECT 'rg-' || value, 'rg', 'A', 'L', 1, value, 'u1' FROM json_each('[\"pending\",
                 \"queued\", \"downloading\", \"awaiting_approval\", \"failed\", \"incomplete\",
                 \"cancelling\", \"cancelled\", \"rejected\"]');
             INSERT INTO request_history_requesters (user_id, musicbrainz_id_lower,
                 requested_at) SELECT 'u1', musicbrainz_id_lower, 3 FROM request_history
                 WHERE musicbrainz_id_lower <> 'rg';
             INSERT INTO request_history_requesters (user_id, musicbrainz_id_lower,
                 requested_at) VALUES ('u2', 'rg-failed', 4);
             INSERT INTO wanted_watches (release_group_mbid_lower, release_group_mbid, user_id,
                 artist_name, album_title, kind, state, created_at, next_check_at) VALUES
                 ('rg-failed', 'rg', 'u1', 'A', 'L', 'missing', 'watching', 9, 9),
                 ('rg-watched', 'rg', 'u2', 'A', 'L', 'missing', 'watching', 5, 9),
                 ('rg-stopped', 'rg', 'u2', 'A', 'L', 'missing', 'stopped', 5, 9);
             INSERT INTO download_tasks (id, user_id, release_group_mbid, artist_name,
                 album_title, created_at, updated_at) VALUES ('task', 'u1', 'rg', 'A', 'L', 1, 1);",
            album("a"),
            album("b"),
            album("c"),
            track("t1", "a"),
            track("t2", "a"),
        ))
        .unwrap();
    let tracks = table_rows(&connection, "local_tracks", "rowid, *");
    let before = schema_rows(&connection);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 229);
    let after = schema_rows(&connection);
    let changed = |rows: &[(String, String, String, Option<String>)],
                   others: &[(String, String, String, Option<String>)]| {
        rows.iter()
            .filter(|row| !others.contains(row))
            .map(|(kind, name, _, _)| format!("{kind} {name}"))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        changed(&before, &after),
        ["table auth_users"],
        "only the table gaining columns changes"
    );
    assert_eq!(
        changed(&after, &before),
        [
            "index idx_acquire_album_waits_user",
            "index idx_library_user_albums_album",
            "index idx_library_user_albums_asked",
            "index idx_library_user_albums_changed",
            "table acquire_album_waits",
            "table auth_users",
            "table library_user_albums",
            "trigger trg_library_user_albums_follow_tracks",
        ]
    );
    assert_eq!(table_rows(&connection, "local_tracks", "rowid, *"), tracks);
    assert_eq!(
        texts(
            &connection,
            "SELECT id || ' ' || library_mode || ' ' || adds_need_approval FROM auth_users \
             ORDER BY id",
            [],
        ),
        ["u1 whole 0", "u2 whole 0"],
        "everyone keeps the whole library"
    );
    assert_eq!(
        texts(
            &connection,
            "SELECT request_key || ' ' || user_id || ' ' || approved || ' ' || asked_at \
             FROM acquire_album_waits ORDER BY 1",
            [],
        ),
        [
            "rg-awaiting_approval u1 0 3",
            "rg-cancelling u1 0 3",
            "rg-downloading u1 0 3",
            "rg-failed u1 0 3",
            "rg-failed u2 0 4",
            "rg-incomplete u1 0 3",
            "rg-pending u1 0 3",
            "rg-queued u1 0 3",
            "rg-watched u2 0 5",
        ],
        "nobody waits for an imported, cancelled or rejected request"
    );
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM library_user_albums"),
        0,
        "nothing is filled in, not even from a request or a playlist"
    );

    let rows = |connection: &Connection| {
        texts(
            connection,
            "SELECT user_id || ' ' || local_album_id || ' ' || state || ' ' || changed_at \
             FROM library_user_albums ORDER BY user_id, local_album_id",
            [],
        )
    };
    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at)
             VALUES ('u1', 'a', 'added', 5), ('u2', 'a', 'asked', 6), ('u1', 'b', 'removed', 7);
             INSERT INTO acquire_album_waits (request_key, user_id, approved,
                 asked_at) VALUES ('rg', 'u1', 0, 5), ('rg', 'u2', 1, 6);
             UPDATE local_tracks SET local_album_id = 'b' WHERE id = 't1';
             UPDATE local_tracks SET local_album_id = 'c' WHERE id = 't2';
             UPDATE local_tracks SET title = 'Other' WHERE id = 't2';",
        )
        .unwrap();
    assert_eq!(
        rows(&connection),
        [
            "u1 a added 5",
            "u1 b removed 7",
            "u1 c added 5",
            "u2 a asked 6"
        ],
        "only added follows a song, never over a removal"
    );

    connection
        .execute_batch(
            "DELETE FROM local_tracks WHERE id = 't2';
             DELETE FROM local_albums WHERE id = 'c';
             DELETE FROM auth_users WHERE id = 'u2';",
        )
        .unwrap();
    assert_eq!(
        rows(&connection),
        ["u1 a added 5", "u1 b removed 7"],
        "rows go with their album and their account"
    );
    assert_eq!(
        texts(
            &connection,
            "SELECT DISTINCT user_id FROM acquire_album_waits",
            []
        ),
        ["u1"]
    );
    for refused in [
        "UPDATE auth_users SET library_mode = 'mine' WHERE id = 'u1'",
        "UPDATE auth_users SET adds_need_approval = 2 WHERE id = 'u1'",
        "UPDATE acquire_album_waits SET approved = 2",
        "UPDATE acquire_album_waits SET request_key = ''",
        "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
         VALUES ('u1', 'c', 'kept', 1)",
        "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
         VALUES ('u1', 'gone', 'added', 1)",
    ] {
        assert!(connection.execute(refused, []).is_err(), "{refused}");
    }
}

/// 0230 drops the per-track holdings follow trigger (replaced by
/// statement-level calls in library code) and widens
/// `idx_library_user_albums_album` to `(local_album_id, state, user_id,
/// changed_at)` so album moves and merges read only the covering index.
#[test]
fn holdings_write_perf_upgrade_drops_trigger_and_widens_album_index() {
    let dir = ScratchDir::new("holdings-write-perf-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 230)
        .expect("migration 230");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, username, role, created_at)
             VALUES ('u1', 'One', 'one', 'user', 1);
             INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
             VALUES ('ar1', 'Art', 'art', 'person', 1, 1);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                album_artist_name, album_artist_name_folded, album_artist_id, grouping_source,
                created_at, updated_at)
             VALUES ('a', 'r1', 'a', 'A', 'a', 'Art', 'art', 'ar1', 'automatic', 1, 1),
                    ('b', 'r1', 'b', 'B', 'b', 'Art', 'art', 'ar1', 'automatic', 1, 1);
             INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at)
             VALUES ('u1', 'a', 'added', 5);",
        )
        .unwrap();
    let connection = migrate(connection, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();

    assert_eq!(scalar(&connection, "PRAGMA user_version"), 230);
    assert!(
        texts(
            &connection,
            "SELECT name FROM sqlite_master WHERE type = 'trigger' AND name = 'trg_library_user_albums_follow_tracks'",
            [],
        )
        .is_empty(),
        "0230 must drop trg_library_user_albums_follow_tracks"
    );
    let cols = texts(
        &connection,
        "SELECT name FROM pragma_index_info('idx_library_user_albums_album') ORDER BY seqno",
        [],
    );
    assert_eq!(
        cols,
        ["local_album_id", "state", "user_id", "changed_at"],
        "idx_library_user_albums_album must cover changed_at"
    );
    let follow_sql = droppedneedle_library::test_support::statement_files()
        .into_iter()
        .flat_map(|file| file.declared)
        .find_map(|declared| match declared {
            Declared::Statement(one)
                if one.name() == "droppedneedle_library::holdings::sql::FOLLOW_MOVED_ALBUM" =>
            {
                Some(one.text().to_owned())
            }
            _ => None,
        })
        .expect("FOLLOW_MOVED_ALBUM must be registered");
    let plan: Vec<String> = connection
        .prepare(&format!("EXPLAIN QUERY PLAN {follow_sql}"))
        .unwrap()
        .query_map(rusqlite::params!["a", "b"], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(
        plan.iter()
            .any(|line| line.contains("COVERING INDEX idx_library_user_albums_album")),
        "FOLLOW_MOVED_ALBUM must use covering index: {plan:?}"
    );
    let kept = texts(
        &connection,
        "SELECT user_id || ' ' || local_album_id || ' ' || state || ' ' || changed_at
         FROM library_user_albums",
        [],
    );
    assert_eq!(kept, ["u1 a added 5"]);
}

/// 0224 adds `approved_by` and its partial index on `auth_tokens`: existing
/// sessions keep `approved_by = NULL`, the CHECK constraint rejects setting
/// `approved_by` on non-App-Connect or self-referencing rows, and revoking a
/// session's children uses `idx_auth_tokens_approved_by` with no table scan.
#[test]
fn app_connect_in_app_approval_upgrade_keeps_sessions_and_indexes_children() {
    let at = MIGRATIONS
        .iter()
        .position(|m| m.version == 224)
        .expect("migration 224");
    let conn = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    conn.execute_batch(
        "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u', 'Listener', 1);
         INSERT INTO auth_tokens
             (id, user_id, token_hash, issued_at, expires_at, last_seen_at, session_kind, label, app_connect_key)
         VALUES ('browser', 'u', 'browser-hash', 1, 100, 1, 'standard', NULL, NULL),
                ('manual',  'u', 'manual-hash',  1, 100, 1, 'companion', 'Script', NULL),
                ('phone',   'u', 'phone-hash',   1, 100, 1, 'companion', 'App · Phone', 'app/Phone');",
    )
    .unwrap();

    let conn = migrate(conn, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(scalar(&conn, "PRAGMA user_version"), 224);
    assert_eq!(
        texts(
            &conn,
            "SELECT id FROM auth_tokens WHERE approved_by IS NULL ORDER BY id",
            []
        ),
        ["browser", "manual", "phone"]
    );

    // Valid child row: App Connect companion approved by another session.
    conn.execute(
        "INSERT INTO auth_tokens
             (id, user_id, token_hash, issued_at, expires_at, last_seen_at, session_kind, label, app_connect_key, approved_by)
         VALUES ('tv', 'u', 'tv-hash', 2, 200, 2, 'companion', 'App · TV', 'app/TV', 'phone')",
        [],
    )
    .expect("App Connect child row accepted");

    // CHECK refuses approved_by without app_connect_key or pointing at itself.
    for (id, kind, key, approver) in [
        ("bad-standard", "standard", None, "phone"),
        ("bad-manual", "companion", None, "phone"),
        ("bad-self", "companion", Some("app/Self"), "bad-self"),
    ] {
        assert!(
            conn.execute(
                "INSERT INTO auth_tokens
                     (id, user_id, token_hash, issued_at, expires_at, last_seen_at, session_kind, app_connect_key, approved_by)
                 VALUES (?1, 'u', ?2, 2, 200, 2, ?3, ?4, ?5)",
                rusqlite::params![id, format!("{id}-hash"), kind, key, approver],
            )
            .is_err(),
            "CHECK must reject {id}"
        );
    }

    let plan: Vec<String> = conn
        .prepare(
            "EXPLAIN QUERY PLAN
             UPDATE auth_tokens SET revoked = 1
             WHERE user_id = ?1 AND approved_by = ?2 AND revoked = 0",
        )
        .unwrap()
        .query_map(rusqlite::params!["u", "phone"], |row| {
            row.get::<_, String>(3)
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(
        plan.iter()
            .any(|step| step.contains("idx_auth_tokens_approved_by")),
        "REVOKE_APPROVED_CHILDREN must use idx_auth_tokens_approved_by, got {plan:?}"
    );
    assert!(
        !plan.iter().any(|step| step.contains("SCAN")),
        "REVOKE_APPROVED_CHILDREN must not SCAN, got {plan:?}"
    );
}

/// 0221 keys live-event cursors and resolutions by source and admits
/// 'jambase' across all four source-keyed tables in one pass: existing
/// cursors copy only to sources that already held resolution or feed data
/// for that artist, TM and Skiddle resolutions fold into the unified pair,
/// old tables drop, foreign keys stay clean, and both feed indexes survive.
#[test]
fn live_event_providers_upgrade_keys_cursor_and_resolutions_by_source() {
    let at = MIGRATIONS
        .iter()
        .position(|m| m.version == 221)
        .expect("migration 221");
    let conn = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    conn.execute_batch(
        "INSERT INTO catalog_artist_event_checks (artist_mbid_lower, last_checked_at, last_status, last_error)
             VALUES ('a', 10, 'ok', NULL),
                    ('only_tm', 11, 'error', 'tm down'),
                    ('orphan_err', 12, 'error', 'stale');
         INSERT INTO catalog_artist_tm_attractions (artist_mbid_lower, attraction_id, match_basis, resolved_at)
             VALUES ('a', 'K1', 'mbid', 20), ('b', NULL, 'none', 21), ('only_tm', 'K2', 'exact_name', 22);
         INSERT INTO catalog_artist_skiddle_resolutions (artist_mbid_lower, resolved_at)
             VALUES ('a', 30), ('b', 31);
         INSERT INTO catalog_artist_skiddle_ids (artist_mbid_lower, skiddle_artistid)
             VALUES ('a', '55'), ('a', '56'), ('orphan', '99');
         INSERT INTO catalog_live_event_feed (source, source_event_id, artist_mbid_lower,
             artist_name, event_name, local_date, match_confidence, discovered_at, updated_at)
             VALUES ('skiddle', 'e1', 'a', 'A', 'Gig', '2027-01-01', 'name', 1, 2);",
    )
    .unwrap();

    let conn = migrate(conn, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let rows = |sql: &str| -> Vec<String> {
        conn.prepare(sql)
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    // Cursors copy only to sources that actually held data for that artist.
    assert_eq!(
        rows(
            "SELECT source || ':' || artist_mbid_lower || ':' || last_checked_at || ':' || last_status \
              FROM catalog_artist_event_checks ORDER BY 1"
        ),
        [
            "skiddle:a:10:ok",
            "ticketmaster:a:10:ok",
            "ticketmaster:only_tm:11:error"
        ]
    );
    assert_eq!(
        rows(
            "SELECT source || ':' || artist_mbid_lower || ':' || match_basis || ':' || resolved_at \
              FROM catalog_artist_event_resolutions ORDER BY 1"
        ),
        [
            "skiddle:a:exact_name:30",
            "skiddle:b:none:31",
            "ticketmaster:a:mbid:20",
            "ticketmaster:b:none:21",
            "ticketmaster:only_tm:exact_name:22"
        ]
    );
    assert_eq!(
        rows(
            "SELECT source || ':' || artist_mbid_lower || ':' || source_artist_id \
              FROM catalog_artist_event_source_ids ORDER BY 1"
        ),
        [
            "skiddle:a:55",
            "skiddle:a:56",
            "ticketmaster:a:K1",
            "ticketmaster:only_tm:K2"
        ]
    );
    assert_eq!(
        scalar(
            &conn,
            "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('catalog_artist_tm_attractions', \
             'catalog_artist_skiddle_ids', 'catalog_artist_skiddle_resolutions')"
        ),
        0
    );
    assert_eq!(
        rows("SELECT source || ':' || source_event_id FROM catalog_live_event_feed"),
        ["skiddle:e1"]
    );
    // Both feed indexes survive the rebuild.
    assert_eq!(
        rows(
            "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'catalog_live_event_feed' \
              AND name NOT LIKE 'sqlite_autoindex_%' ORDER BY name"
        ),
        [
            "idx_catalog_live_event_feed_artist",
            "idx_catalog_live_event_feed_date"
        ]
    );
    // Foreign keys stay clean after the migration.
    assert!(
        rows(
            "SELECT table_name FROM (SELECT \"table\" AS table_name FROM pragma_foreign_key_check)"
        )
        .is_empty(),
        "PRAGMA foreign_key_check must return 0 rows"
    );
    // 'jambase' is accepted by all four source-keyed tables.
    conn.execute_batch(
        "INSERT INTO catalog_artist_event_checks (source, artist_mbid_lower) VALUES ('jambase', 'a');
         INSERT INTO catalog_artist_event_resolutions (source, artist_mbid_lower, match_basis, resolved_at)
             VALUES ('jambase', 'a', 'mbid', 40);
         INSERT INTO catalog_artist_event_source_ids (source, artist_mbid_lower, source_artist_id)
             VALUES ('jambase', 'a', 'jambase:1');
         INSERT INTO catalog_live_event_feed (source, source_event_id, artist_mbid_lower,
             artist_name, event_name, local_date, match_confidence, discovered_at, updated_at)
             VALUES ('jambase', 'e2', 'a', 'A', 'Gig', '2027-01-01', 'mbid', 1, 2);",
    )
    .expect("0221 lets jambase through");
}

/// 0222 places downloaded tracks on their album's release and keeps
/// `library_track_recordings` equal to the strict rule: an accepted album
/// (the identity crate's own `accepted!`) on a live album, and the track
/// placed on that release with a release track and a well-formed recording.
/// Every write kind the triggers follow keeps it equal, and writes that
/// cannot change it (an availability flip, a reseal, a refresh of an
/// unchanged album) write no map row.
#[test]
fn track_recordings_upgrade_follows_the_rule() {
    const REC_A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
    const REC_B: &str = "AAAAAAAA-0000-4000-8000-000000000002";
    const REC_C: &str = "aaaaaaaa-0000-4000-8000-000000000003";
    let at = MIGRATIONS
        .iter()
        .position(|m| m.version == 222)
        .expect("migration 222");
    let conn = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    let albums = [
        "ok", "land", "detached", "unsure", "custom", "retired", "tags", "new",
    ];
    for album in albums {
        conn.execute(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_id, grouping_source, created_at, updated_at)
             VALUES (?1, 'r', ?1, ?1, ?1, '00000000-0000-4000-8000-000000000002',
                 'automatic', 1, 1)",
            [album],
        )
        .unwrap();
    }
    // (track, album, recording, release, release track, decision source);
    // an empty recording means no identity row, only a tag.
    let tracks = [
        ("t-ok", "ok", REC_A, "R1", "rt", "automatic"),
        ("t-upper", "ok", REC_B, " r1 ", "rt", "manual"),
        ("t-unplaced", "ok", REC_C, "R1", " ", "automatic"),
        ("t-other", "ok", REC_C, "R9", "rt", "automatic"),
        ("t-badrec", "ok", "not-a-recording", "R1", "rt", "automatic"),
        ("t-land", "land", REC_A, "", "rt", "automatic"),
        ("t-land-person", "land", REC_C, "", "rt", "manual"),
        ("t-detached", "detached", REC_A, "R1", "rt", "automatic"),
        ("t-unsure", "unsure", REC_A, "R1", "rt", "automatic"),
        ("t-custom", "custom", REC_A, "R1", "rt", "automatic"),
        ("t-retired", "retired", REC_A, "R1", "rt", "automatic"),
        ("t-tags", "tags", "", "", "", ""),
        ("t-new", "new", REC_C, "R5", "rt", "automatic"),
    ];
    for (track, album, recording, release, release_track, source) in tracks {
        conn.execute(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path,
                 relative_path, path_hash, file_size_bytes, file_mtime_ns,
                 stat_revision, title, title_folded, album_title, album_title_folded,
                 file_format, ingest_source, imported_at, membership_source,
                 availability, embedded_recording_mbid)
             VALUES (?1, ?2, 'r', '/m/' || ?1, ?1, ?1, 1, 1, 's', 'T', 't', 'A', 'a',
                 'flac', 'scan', 1, 'automatic', 'indexed', ?3)",
            [track, album, REC_A],
        )
        .unwrap();
        if recording.is_empty() {
            continue;
        }
        conn.execute(
            "INSERT INTO local_track_external_identities (local_track_id, provider,
                 recording_mbid, release_mbid, release_track_mbid, decision_source,
                 selected_at)
             VALUES (?1, 'musicbrainz', ?2, NULLIF(?3, ''), ?4, ?5, 1)",
            [track, recording, release, release_track, source],
        )
        .unwrap();
    }
    conn.execute_batch(
        "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'Admin', 1);
         INSERT INTO local_album_external_identities (local_album_id, provider,
             release_group_mbid, release_mbid, decision_source, selected_at)
         VALUES ('ok', 'musicbrainz', 'G', 'R1', 'automatic', 1),
                ('land', 'musicbrainz', 'G', 'R2', 'automatic', 1),
                ('detached', 'musicbrainz', 'G', 'R1', 'manual', 1),
                ('unsure', 'musicbrainz', 'G', 'R1', 'automatic', 1),
                ('custom', 'musicbrainz', 'G', 'R1', 'manual', 1),
                ('retired', 'musicbrainz', 'G', 'R1', 'automatic', 1);
         INSERT INTO library_album_match_state (local_album_id, state, reason_code, updated_at)
         VALUES ('detached', 'unmatched', 'DETACHED_BY_PERSON', 1),
                ('unsure', 'unconfirmed', 'UNCONFIRMED_MATCH', 1);
         INSERT INTO library_custom_edition_manifests (id, local_album_id, version,
             release_group_mbid, album_title, album_artist_name, source_album_revision,
             input_revision, content_hash, sealed_by_user_id, sealed_at)
         VALUES ('m1', 'custom', 1, 'G', 'A', 'Artist', 1, 'i', 'h', 'u1', 1);
         INSERT INTO library_custom_edition_active (local_album_id, manifest_id, activated_at)
         VALUES ('custom', 'm1', 1);
         UPDATE local_albums SET retired_into_album_id = 'ok' WHERE id = 'retired';",
    )
    .unwrap();

    let conn = migrate(conn, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(scalar(&conn, "PRAGMA user_version"), 222);
    let map = |conn: &Connection| {
        texts(
            conn,
            "SELECT local_track_id || ' ' || recording_mbid FROM library_track_recordings
             ORDER BY 1",
            [],
        )
    };
    let oracle_sql = concat!(
        "SELECT ti.local_track_id || ' ' || lower(ti.recording_mbid) \
         FROM local_track_external_identities ti \
         JOIN local_tracks t ON t.id = ti.local_track_id \
         JOIN local_albums a ON a.id = t.local_album_id \
         JOIN local_album_external_identities ae \
           ON ae.local_album_id = t.local_album_id AND ae.provider = 'musicbrainz' \
         WHERE ti.provider = 'musicbrainz' AND a.retired_into_album_id IS NULL AND ",
        droppedneedle_library::accepted!("ae"),
        " AND lower(ti.recording_mbid) GLOB '",
        droppedneedle_library::mbid_shape!(),
        "' AND trim(COALESCE(ti.release_track_mbid, '')) <> '' \
         AND lower(trim(COALESCE(ti.release_mbid, ''))) \
           = lower(trim(COALESCE(ae.release_mbid, ''))) \
         ORDER BY 1"
    );
    let oracle = |conn: &Connection| texts(conn, oracle_sql, []);
    let lower_b = REC_B.to_lowercase();
    assert_eq!(
        map(&conn),
        [
            format!("t-land {REC_A}"),
            format!("t-ok {REC_A}"),
            format!("t-upper {lower_b}"),
        ],
        "a landed track maps; flagged, custom, retired, unplaced, mismatched \
         and tags-only tracks do not"
    );
    assert_eq!(map(&conn), oracle(&conn));
    assert_eq!(
        texts(
            &conn,
            "SELECT local_track_id || ' ' || COALESCE(release_mbid, '-')
             FROM local_track_external_identities WHERE local_track_id LIKE 't-land%'
             ORDER BY 1",
            [],
        ),
        ["t-land R2", "t-land-person -"],
        "only automatic landed rows take the album's release"
    );

    // Every write kind the triggers follow, checked against the oracle.
    for (step, sql) in [
        (
            "track identity insert",
            "INSERT INTO local_track_external_identities (local_track_id, provider,
                 recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at)
             VALUES ('t-tags', 'musicbrainz', 'aaaaaaaa-0000-4000-8000-000000000003', 'R1',
                 'rt', 'automatic', 1);
             UPDATE local_tracks SET local_album_id = 'ok' WHERE id = 't-tags';",
        ),
        (
            "track identity release",
            "UPDATE local_track_external_identities SET release_mbid = 'R1'
             WHERE local_track_id = 't-other'",
        ),
        (
            "track identity recording",
            "UPDATE local_track_external_identities
             SET recording_mbid = 'aaaaaaaa-0000-4000-8000-000000000009'
             WHERE local_track_id = 't-ok'",
        ),
        (
            "track identity unplaced",
            "UPDATE local_track_external_identities SET release_track_mbid = NULL
             WHERE local_track_id = 't-other'",
        ),
        (
            "track identity delete",
            "DELETE FROM local_track_external_identities WHERE local_track_id = 't-upper'",
        ),
        (
            "track moves",
            "UPDATE local_tracks SET local_album_id = 'ok' WHERE id = 't-detached';
             UPDATE local_tracks SET local_album_id = 'custom' WHERE id = 't-ok';",
        ),
        (
            "album retired",
            "UPDATE local_albums SET retired_into_album_id = 'ok' WHERE id = 'land'",
        ),
        (
            "album back",
            "UPDATE local_albums SET retired_into_album_id = NULL WHERE id = 'retired'",
        ),
        (
            "album identity insert",
            "INSERT INTO local_album_external_identities (local_album_id, provider,
                 release_group_mbid, release_mbid, decision_source, selected_at)
             VALUES ('new', 'musicbrainz', 'G', 'R5', 'automatic', 1)",
        ),
        (
            "album identity release",
            "UPDATE local_album_external_identities SET release_mbid = 'R6'
             WHERE local_album_id = 'new'",
        ),
        (
            "album identity release back",
            "UPDATE local_album_external_identities SET release_mbid = 'r5'
             WHERE local_album_id = 'new'",
        ),
        (
            "album identity delete",
            "DELETE FROM local_album_external_identities WHERE local_album_id = 'new'",
        ),
        (
            "flag insert",
            "INSERT INTO library_album_match_state (local_album_id, state, reason_code,
                 updated_at) VALUES ('ok', 'unconfirmed', 'UNCONFIRMED_MATCH', 1)",
        ),
        (
            "flag moves",
            "UPDATE library_album_match_state SET local_album_id = 'new'
             WHERE local_album_id = 'ok'",
        ),
        (
            "flag delete",
            "DELETE FROM library_album_match_state WHERE local_album_id IN ('new', 'unsure')",
        ),
        (
            "custom edition delete",
            "DELETE FROM library_custom_edition_active WHERE local_album_id = 'custom'",
        ),
        (
            "custom edition insert",
            "INSERT INTO library_custom_edition_active (local_album_id, manifest_id,
                 activated_at) VALUES ('ok', 'm1', 1)",
        ),
        (
            "custom edition moves",
            "UPDATE library_custom_edition_active SET local_album_id = 'unsure'
             WHERE local_album_id = 'ok'",
        ),
    ] {
        let before = map(&conn);
        conn.execute_batch(sql).unwrap();
        assert_ne!(map(&conn), before, "{step} changes the map");
        assert_eq!(map(&conn), oracle(&conn), "{step}");
    }

    // Writes that cannot change the map write none of its rows.
    conn.execute_batch(
        "CREATE TEMP TABLE map_writes (n INTEGER);
         CREATE TEMP TRIGGER map_insert AFTER INSERT ON main.library_track_recordings
         BEGIN INSERT INTO map_writes VALUES (1); END;
         CREATE TEMP TRIGGER map_update AFTER UPDATE ON main.library_track_recordings
         BEGIN INSERT INTO map_writes VALUES (1); END;
         CREATE TEMP TRIGGER map_delete AFTER DELETE ON main.library_track_recordings
         BEGIN INSERT INTO map_writes VALUES (1); END;",
    )
    .unwrap();
    for (step, sql) in [
        (
            "availability flip",
            "UPDATE local_tracks SET availability = 'missing' WHERE local_album_id = 'ok';
             UPDATE local_tracks SET availability = 'indexed' WHERE local_album_id = 'ok';",
        ),
        (
            "reseal",
            "UPDATE local_track_external_identities
             SET row_revision = row_revision + 1, recording_mbid = recording_mbid,
                 release_mbid = release_mbid, decision_source = 'manual'",
        ),
        (
            "album reseal",
            "UPDATE local_album_external_identities
             SET row_revision = row_revision + 1, release_mbid = release_mbid",
        ),
        (
            "album refresh",
            "INSERT INTO library_track_recordings_refresh VALUES (NULL, 'ok')",
        ),
    ] {
        let before = map(&conn);
        assert!(!before.is_empty());
        conn.execute_batch(sql).unwrap();
        assert_eq!(map(&conn), before, "{step}");
        assert_eq!(
            scalar(&conn, "SELECT COUNT(*) FROM map_writes"),
            0,
            "{step}"
        );
    }
}

/// 0223 shares a person's track ratings across verified copies. Existing
/// ratings stay direct. Then, step by step: converge keeps the most
/// recently rated copy (the higher rating on a tie, negative times too),
/// fan-out keeps a displaced direct rating, a copy that stops being the
/// recording gets it back (or loses a shared-only row), a re-identified
/// copy never carries one recording's stars to another, a new verified
/// copy gets the saved rating even after the last copy went, opt-out keeps
/// stars as direct, a stale converge writes nothing, and deleting the
/// account leaves foreign keys clean. The invariant holds after each step.
#[test]
fn shared_recording_ratings_upgrade_keeps_the_invariant() {
    const A: &str = "aaaaaaaa-0000-4000-8000-00000000000a";
    const B: &str = "aaaaaaaa-0000-4000-8000-00000000000b";
    const C: &str = "aaaaaaaa-0000-4000-8000-00000000000c";
    const D: &str = "aaaaaaaa-0000-4000-8000-00000000000d";
    const E: &str = "aaaaaaaa-0000-4000-8000-00000000000e";
    const X: &str = "aaaaaaaa-0000-4000-8000-00000000000f";
    let at = MIGRATIONS
        .iter()
        .position(|m| m.version == 223)
        .expect("migration 223");
    let conn = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    // (album, release); "new", "two" and "later" are matched later on.
    for (album, release) in [
        ("ok", "R1"),
        ("nok", "R2"),
        ("new", "R3"),
        ("two", "R5"),
        ("later", "R6"),
    ] {
        conn.execute(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_id, grouping_source, created_at, updated_at)
             VALUES (?1, 'r', ?1, ?1, ?1, '00000000-0000-4000-8000-000000000002',
                 'automatic', 1, 1)",
            [album],
        )
        .unwrap();
        if matches!(album, "ok" | "nok") {
            conn.execute(
                "INSERT INTO local_album_external_identities (local_album_id, provider,
                     release_group_mbid, release_mbid, decision_source, selected_at)
                 VALUES (?1, 'musicbrainz', 'G', ?2, 'automatic', 1)",
                [album, release],
            )
            .unwrap();
        }
    }
    for (track, album, recording, release) in [
        ("a1", "ok", A, "R1"),
        ("a2", "nok", A, "R2"),
        ("a3", "new", A, "R3"),
        ("b1", "ok", B, "R1"),
        ("b2", "nok", B, "R2"),
        ("c1", "ok", C, "R1"),
        ("c2", "nok", C, "R2"),
        ("e1", "two", E, "R5"),
        ("e2", "two", E, "R5"),
        ("x1", "ok", X, "R1"),
        ("x2", "later", X, "R6"),
    ] {
        conn.execute(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path,
                 relative_path, path_hash, file_size_bytes, file_mtime_ns,
                 stat_revision, title, title_folded, album_title, album_title_folded,
                 file_format, ingest_source, imported_at, membership_source, availability)
             VALUES (?1, ?2, 'r', '/m/' || ?1, ?1, ?1, 1, 1, 's', 'T', 't', 'A', 'a',
                 'flac', 'scan', 1, 'automatic', 'indexed')",
            [track, album],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO local_track_external_identities (local_track_id, provider,
                 recording_mbid, release_mbid, release_track_mbid, decision_source,
                 selected_at)
             VALUES (?1, 'musicbrainz', ?2, ?3, 'rt', 'automatic', 1)",
            [track, recording, release],
        )
        .unwrap();
    }
    conn.execute_batch(
        "INSERT INTO auth_users (id, display_name, created_at)
         VALUES ('u1', 'Rater', 1), ('u2', 'Other', 1);
         INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at)
         VALUES ('u1', 'track', 'a1', 3, 100), ('u1', 'track', 'a2', 5, 200),
                ('u1', 'track', 'b1', 2, 300), ('u1', 'track', 'b2', 4, 300),
                ('u1', 'track', 'c1', 1, -5), ('u1', 'track', 'c2', 2, -10),
                ('u1', 'track', 'e1', 3, 10), ('u1', 'track', 'e2', 4, 20),
                ('u1', 'track', 'x1', 5, 50), ('u1', 'album', 'ok', 4, 1),
                ('u2', 'track', 'a2', 1, 60);",
    )
    .unwrap();

    let conn = migrate(conn, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
    assert_eq!(scalar(&conn, "PRAGMA user_version"), 223);
    // Every row a person's stars: item rating@at, then (shared, own) when
    // sharing wrote it.
    let rows = |conn: &Connection| {
        texts(
            conn,
            "SELECT user_id || ' ' || item_id || ' ' || rating || '@' || rated_at
                 || CASE WHEN shared = 1
                         THEN ' shared ' || COALESCE(own_rating || '@' || own_rated_at, '-')
                         ELSE '' END
             FROM catalog_user_ratings ORDER BY user_id, item_kind, item_id",
            [],
        )
    };
    let recordings = |conn: &Connection| {
        texts(
            conn,
            "SELECT substr(recording_mbid, 36) || ' ' || rating || '@' || rated_at
             FROM catalog_recording_ratings ORDER BY recording_mbid",
            [],
        )
    };
    let check = |conn: &Connection, step: &str| {
        assert_eq!(
            scalar(
                conn,
                "SELECT COUNT(*) FROM catalog_user_ratings r WHERE r.shared = 1 AND (
                     r.item_kind <> 'track'
                     OR NOT EXISTS (SELECT 1 FROM library_track_recordings m
                                    WHERE m.local_track_id = r.item_id)
                     OR NOT EXISTS (SELECT 1 FROM catalog_rating_sharing s
                                    WHERE s.user_id = r.user_id))"
            ),
            0,
            "invariant after {step}"
        );
    };
    // The job's two statements: the recordings rated, then one chunk.
    let converge = |conn: &Connection, enabled_at: i64| {
        let listed: String = conn
            .query_row(
                "SELECT json_group_array(recording_mbid) FROM (
                     SELECT DISTINCT m.recording_mbid FROM catalog_user_ratings r
                     CROSS JOIN library_track_recordings m ON m.local_track_id = r.item_id
                     WHERE r.user_id = 'u1' AND r.item_kind = 'track' ORDER BY 1)",
                [],
                |row| row.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO catalog_recording_ratings_converge (user_id, recording_mbid)
             SELECT 'u1', value FROM json_each(?1) WHERE EXISTS (SELECT 1
             FROM catalog_rating_sharing WHERE user_id = 'u1' AND enabled_at = ?2)",
            rusqlite::params![listed, enabled_at],
        )
        .unwrap();
    };
    let run = |conn: &Connection, step: &str, sql: &str| {
        conn.execute_batch(sql)
            .unwrap_or_else(|error| panic!("{step}: {error}"));
        check(conn, step);
    };

    check(&conn, "upgrade");
    assert_eq!(
        scalar(
            &conn,
            "SELECT COUNT(*) FROM catalog_user_ratings
             WHERE shared <> 0 OR own_rating IS NOT NULL OR own_rated_at IS NOT NULL"
        ),
        0,
        "existing ratings stay direct"
    );

    run(
        &conn,
        "sharing on",
        "INSERT INTO catalog_rating_sharing (user_id, enabled_at) VALUES ('u1', 1000)",
    );
    converge(&conn, 1000);
    check(&conn, "converge");
    let converged = [
        "u1 ok 4@1",
        "u1 a1 5@200 shared 3@100",
        "u1 a2 5@200",
        "u1 b1 4@300 shared 2@300",
        "u1 b2 4@300",
        "u1 c1 1@-5",
        "u1 c2 1@-5 shared 2@-10",
        "u1 e1 3@10",
        "u1 e2 4@20",
        "u1 x1 5@50",
        "u2 a2 1@60",
    ];
    assert_eq!(
        rows(&conn),
        converged,
        "newest copy wins, ties go to the higher rating"
    );
    assert_eq!(
        recordings(&conn),
        ["a 5@200", "b 4@300", "c 1@-5", "f 5@50"]
    );
    converge(&conn, 1000);
    assert_eq!(rows(&conn), converged, "converging again changes nothing");

    run(
        &conn,
        "rate while sharing",
        &format!(
            "INSERT INTO catalog_recording_ratings (user_id, recording_mbid, rating, rated_at)
             VALUES ('u1', '{A}', 2, 400) ON CONFLICT (user_id, recording_mbid)
             DO UPDATE SET rating = excluded.rating, rated_at = excluded.rated_at;
             UPDATE catalog_user_ratings SET shared = 0, own_rating = NULL, own_rated_at = NULL
             WHERE user_id = 'u1' AND item_kind = 'track' AND item_id = 'a1' AND shared = 1;"
        ),
    );
    let rated = rows(&conn);
    assert_eq!(rated[1..3], ["u1 a1 2@400", "u1 a2 2@400 shared 5@200"]);

    // A copy that stops being the recording gets its direct rating back,
    // and comes back to the shared one when it is again.
    for (step, off, on) in [
        (
            "detach",
            "INSERT INTO library_album_match_state (local_album_id, state, reason_code, updated_at)
             VALUES ('nok', 'unmatched', 'DETACHED_BY_PERSON', 1)",
            "DELETE FROM library_album_match_state WHERE local_album_id = 'nok'",
        ),
        (
            "custom edition",
            "INSERT INTO library_custom_edition_manifests (id, local_album_id, version,
                 release_group_mbid, album_title, album_artist_name, source_album_revision,
                 input_revision, content_hash, sealed_by_user_id, sealed_at)
             VALUES ('m1', 'nok', 1, 'G', 'A', 'Artist', 1, 'i', 'h', 'u2', 1);
             INSERT INTO library_custom_edition_active (local_album_id, manifest_id, activated_at)
             VALUES ('nok', 'm1', 1);",
            "DELETE FROM library_custom_edition_active WHERE local_album_id = 'nok'",
        ),
        (
            "unplace",
            "UPDATE local_track_external_identities SET release_track_mbid = NULL
             WHERE local_track_id IN ('a2', 'c2')",
            "UPDATE local_track_external_identities SET release_track_mbid = 'rt'
             WHERE local_track_id IN ('a2', 'c2')",
        ),
    ] {
        run(&conn, step, off);
        let put_back = rows(&conn);
        assert_eq!(
            put_back[2], "u1 a2 5@200",
            "{step} puts the direct rating back"
        );
        assert_eq!(put_back[6], "u1 c2 2@-10", "{step}");
        run(&conn, step, on);
        assert_eq!(rows(&conn), rated, "undoing {step}");
    }

    run(
        &conn,
        "new verified copy",
        "INSERT INTO local_album_external_identities (local_album_id, provider,
             release_group_mbid, release_mbid, decision_source, selected_at)
         VALUES ('new', 'musicbrainz', 'G', 'R3', 'automatic', 1)",
    );
    assert!(rows(&conn).contains(&"u1 a3 2@400 shared -".to_owned()));
    run(
        &conn,
        "re-identify a shared-only copy",
        &format!(
            "UPDATE local_track_external_identities SET recording_mbid = '{D}'
             WHERE local_track_id = 'a3'"
        ),
    );
    assert!(!rows(&conn).iter().any(|row| row.starts_with("u1 a3")));
    assert_eq!(
        recordings(&conn),
        ["a 2@400", "b 4@300", "c 1@-5", "f 5@50"],
        "no stars cross to another recording"
    );
    run(
        &conn,
        "re-identify a copy with its own rating",
        &format!(
            "UPDATE local_track_external_identities SET recording_mbid = '{D}'
             WHERE local_track_id = 'a2'"
        ),
    );
    assert_eq!(
        recordings(&conn),
        ["a 2@400", "b 4@300", "c 1@-5", "d 5@200", "f 5@50"],
        "the direct rating it got back converges the new recording"
    );
    assert!(rows(&conn).contains(&"u1 a3 5@200 shared -".to_owned()));
    run(
        &conn,
        "detach a shared-only copy",
        "INSERT INTO library_album_match_state (local_album_id, state, reason_code, updated_at)
         VALUES ('new', 'unmatched', 'DETACHED_BY_PERSON', 1)",
    );
    assert!(!rows(&conn).iter().any(|row| row.starts_with("u1 a3")));

    run(
        &conn,
        "two copies on one album",
        "INSERT INTO local_album_external_identities (local_album_id, provider,
             release_group_mbid, release_mbid, decision_source, selected_at)
         VALUES ('two', 'musicbrainz', 'G', 'R5', 'automatic', 1)",
    );
    let both = rows(&conn);
    assert!(
        both.contains(&"u1 e1 4@20 shared 3@10".to_owned()),
        "{both:?}"
    );
    assert!(both.contains(&"u1 e2 4@20".to_owned()), "{both:?}");

    let before = (rows(&conn), recordings(&conn));
    run(
        &conn,
        "sibling release",
        "BEGIN;
         UPDATE local_album_external_identities SET release_mbid = 'R9'
         WHERE local_album_id = 'ok';
         UPDATE local_track_external_identities SET release_mbid = 'R9'
         WHERE local_track_id IN ('a1', 'b1', 'c1', 'x1');
         COMMIT;",
    );
    assert_eq!((rows(&conn), recordings(&conn)), before, "sibling release");

    run(
        &conn,
        "last copy forgotten",
        "DELETE FROM local_track_external_identities WHERE local_track_id = 'x1';
         DELETE FROM catalog_user_ratings WHERE item_kind = 'track' AND item_id = 'x1';",
    );
    assert!(recordings(&conn).contains(&"f 5@50".to_owned()));
    run(
        &conn,
        "a copy comes back",
        "INSERT INTO local_album_external_identities (local_album_id, provider,
             release_group_mbid, release_mbid, decision_source, selected_at)
         VALUES ('later', 'musicbrainz', 'G', 'R6', 'automatic', 1)",
    );
    assert!(rows(&conn).contains(&"u1 x2 5@50 shared -".to_owned()));

    let stars = |conn: &Connection| {
        texts(
            conn,
            "SELECT user_id || ' ' || item_id || ' ' || rating || '@' || rated_at
             FROM catalog_user_ratings ORDER BY user_id, item_kind, item_id",
            [],
        )
    };
    let kept = stars(&conn);
    run(
        &conn,
        "sharing off",
        "UPDATE catalog_user_ratings SET shared = 0, own_rating = NULL, own_rated_at = NULL
         WHERE user_id = 'u1' AND item_kind = 'track' AND shared = 1;
         DELETE FROM catalog_rating_sharing WHERE user_id = 'u1';",
    );
    assert_eq!(stars(&conn), kept, "opt-out keeps every copy's stars");
    assert_eq!(rows(&conn), kept, "as direct ratings");
    assert!(
        recordings(&conn).is_empty(),
        "recording ratings cascade away"
    );

    run(
        &conn,
        "off, rate, on",
        "INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at)
         VALUES ('u1', 'track', 'a1', 1, 900) ON CONFLICT (user_id, item_kind, item_id)
         DO UPDATE SET rating = excluded.rating, rated_at = excluded.rated_at;
         DELETE FROM catalog_user_ratings WHERE user_id = 'u1' AND item_id = 'b1';
         INSERT INTO catalog_rating_sharing (user_id, enabled_at) VALUES ('u1', 2000);",
    );
    converge(&conn, 1000);
    assert!(recordings(&conn).is_empty(), "a stale chunk writes nothing");
    converge(&conn, 2000);
    check(&conn, "converge again");
    assert_eq!(
        recordings(&conn),
        [
            "a 1@900", "b 4@300", "c 1@-5", "d 5@200", "e 4@20", "f 5@50"
        ],
        "only today's ratings count; nothing from before opt-out comes back"
    );

    run(
        &conn,
        "account delete",
        "DELETE FROM auth_users WHERE id = 'u1'",
    );
    assert_eq!(
        scalar(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"),
        0
    );
    assert_eq!(rows(&conn), ["u2 a2 1@60"]);
    assert!(recordings(&conn).is_empty());
    assert_eq!(
        scalar(&conn, "SELECT COUNT(*) FROM catalog_rating_sharing"),
        0
    );
}

/// 0219 adds optimistic revision tracking and time-bounded create-retry
/// receipts: existing smart playlists keep their rows at revision 1, deleted
/// playlists leave tombstones via ON DELETE SET NULL, and pruning uses the
/// partial expiry index.
#[test]
fn smart_playlist_sync_upgrade_keeps_rules_and_indexes_tombstones() {
    let at = MIGRATIONS
        .iter()
        .position(|m| m.version == 219)
        .expect("migration 219");
    let conn = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    conn.execute_batch(
        "INSERT INTO auth_users (id, display_name, role, created_at) VALUES ('u', 'Listener', 'trusted', 1);
         INSERT INTO catalog_smart_playlists (id, user_id, name, min_rating) VALUES ('p', 'u', 'Liked', 4);",
    )
    .unwrap();

    let conn = migrate(conn, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
    assert_eq!(scalar(&conn, "PRAGMA user_version"), 219);
    assert_eq!(
        scalar(
            &conn,
            "SELECT count(*) FROM catalog_smart_playlists WHERE id = 'p' AND name = 'Liked' AND min_rating = 4 AND revision = 1"
        ),
        1
    );
    assert_eq!(
        scalar(&conn, "SELECT count(*) FROM catalog_smart_playlist_creates"),
        0
    );
    assert!(
        conn.execute(
            "UPDATE catalog_smart_playlists SET revision = 0 WHERE id = 'p'",
            [],
        )
        .is_err(),
        "revision CHECK rejects values below 1"
    );
    assert!(
        conn.execute(
            "INSERT INTO catalog_smart_playlist_creates (user_id, idempotency_key, request_hash, playlist_id, created_at)
             VALUES ('u', '   ', 'abc', 'p', 1000)",
            [],
        )
        .is_err(),
        "idempotency_key CHECK rejects blank keys"
    );

    conn.execute(
        "INSERT INTO catalog_smart_playlist_creates (user_id, idempotency_key, request_hash, playlist_id, created_at)
         VALUES ('u', '11111111-1111-4111-8111-111111111111', 'deadbeef', 'p', 1000)",
        [],
    )
    .unwrap();
    conn.execute("DELETE FROM catalog_smart_playlists WHERE id = 'p'", [])
        .unwrap();
    assert_eq!(
        scalar(
            &conn,
            "SELECT count(*) FROM catalog_smart_playlist_creates
             WHERE user_id = 'u' AND idempotency_key = '11111111-1111-4111-8111-111111111111'
               AND playlist_id IS NULL AND request_hash = 'deadbeef' AND created_at = 1000"
        ),
        1,
        "deleting a smart playlist preserves its tombstone with playlist_id = NULL"
    );

    let plan: Vec<String> = conn
        .prepare(
            "EXPLAIN QUERY PLAN
             DELETE FROM catalog_smart_playlist_creates
             WHERE user_id = ?1 AND playlist_id IS NULL AND created_at <= ?2",
        )
        .unwrap()
        .query_map(rusqlite::params!["u", 2000_i64], |row| {
            row.get::<_, String>(3)
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(
        plan.iter()
            .any(|step| step.contains("idx_smart_playlist_creates_deleted_expiry")),
        "tombstone prune must use idx_smart_playlist_creates_deleted_expiry, got {plan:?}"
    );

    conn.execute("DELETE FROM auth_users WHERE id = 'u'", [])
        .unwrap();
    assert_eq!(
        scalar(&conn, "SELECT count(*) FROM catalog_smart_playlist_creates"),
        0,
        "deleting the user cascades to create receipts"
    );
}

/// 0220 replaces rating-only `catalog_smart_playlists` with rule groups, sort,
/// sort_order, and item_limit while preserving rowid, revision, and 0219's
/// `catalog_smart_playlist_creates.playlist_id` foreign keys, sanitizing blank
/// names to `'Smart playlist'`, and adding two covering indexes (0 new tables,
/// 0 new triggers).
#[test]
fn smart_playlist_rules_upgrade_preserves_fks_and_converts_min_rating() {
    let at = MIGRATIONS
        .iter()
        .position(|m| m.version == 220)
        .expect("migration 220");
    let conn = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         INSERT INTO auth_users (id, display_name, role, created_at) VALUES ('u', 'Listener', 'trusted', 1);
         INSERT INTO catalog_smart_playlists (rowid, id, user_id, name, min_rating, revision)
         VALUES
             (42, 'p1', 'u', 'Liked', 4, 5),
             (43, 'p2', 'u', '   ', 5, 2);
         INSERT INTO catalog_smart_playlist_creates (user_id, idempotency_key, request_hash, playlist_id, created_at)
         VALUES ('u', '11111111-1111-4111-8111-111111111111', 'legacyhash', 'p1', 1000);",
    )
    .unwrap();

    let tables_before = scalar(
        &conn,
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
    );
    let triggers_before = scalar(
        &conn,
        "SELECT count(*) FROM sqlite_master WHERE type = 'trigger'",
    );

    let conn = migrate(conn, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
    assert_eq!(scalar(&conn, "PRAGMA user_version"), 220);

    let tables_after = scalar(
        &conn,
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
    );
    let triggers_after = scalar(
        &conn,
        "SELECT count(*) FROM sqlite_master WHERE type = 'trigger'",
    );
    assert_eq!(tables_after, tables_before, "0220 adds 0 new tables");
    assert_eq!(tables_after, 230, "expected 230 tables after 0220");
    assert_eq!(triggers_after, triggers_before, "0220 adds 0 new triggers");
    assert_eq!(triggers_after, 86, "expected 86 triggers after 0220");

    let (rowid, name, revision, rules_json, sort, sort_order, item_limit): (
        i64,
        String,
        i64,
        String,
        String,
        String,
        Option<i64>,
    ) = conn
        .query_row(
            "SELECT rowid, name, revision, rules_json, sort, sort_order, item_limit
             FROM catalog_smart_playlists WHERE id = 'p1'",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(rowid, 42);
    assert_eq!(name, "Liked");
    assert_eq!(revision, 5);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&rules_json).unwrap(),
        serde_json::json!({
            "match": "all",
            "rules": [{"field": "rating", "op": "at_least", "value": 4}]
        })
    );
    assert_eq!(sort, "title");
    assert_eq!(sort_order, "asc");
    assert_eq!(item_limit, None);

    let (blank_rowid, blank_name, blank_rev): (i64, String, i64) = conn
        .query_row(
            "SELECT rowid, name, revision FROM catalog_smart_playlists WHERE id = 'p2'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(blank_rowid, 43);
    assert_eq!(blank_name, "Smart playlist");
    assert_eq!(blank_rev, 2);

    // 0219 create receipt keeps its non-NULL playlist_id FK intact across the rebuild.
    let receipt_playlist_id: Option<String> = conn
        .query_row(
            "SELECT playlist_id FROM catalog_smart_playlist_creates
             WHERE user_id = 'u' AND idempotency_key = '11111111-1111-4111-8111-111111111111'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(receipt_playlist_id.as_deref(), Some("p1"));

    // CHECK constraints enforce valid sort, sort_order, item_limit, rules_json, and name.
    for bad_sql in [
        "UPDATE catalog_smart_playlists SET sort = 'random' WHERE id = 'p1'",
        "UPDATE catalog_smart_playlists SET sort_order = 'up' WHERE id = 'p1'",
        "UPDATE catalog_smart_playlists SET item_limit = 0 WHERE id = 'p1'",
        "UPDATE catalog_smart_playlists SET item_limit = 10001 WHERE id = 'p1'",
        "UPDATE catalog_smart_playlists SET rules_json = 'not-json' WHERE id = 'p1'",
        "UPDATE catalog_smart_playlists SET name = '   ' WHERE id = 'p1'",
    ] {
        assert!(
            conn.execute(bad_sql, []).is_err(),
            "expected failure: {bad_sql}"
        );
    }

    // Both new covering indexes exist.
    for idx in [
        "idx_catalog_smart_playlists_owner",
        "idx_catalog_user_ratings_user_kind_rating",
        "idx_play_history_user_played_track",
    ] {
        assert_eq!(
            scalar(
                &conn,
                &format!(
                    "SELECT count(*) FROM sqlite_master WHERE type = 'index' AND name = '{idx}'"
                )
            ),
            1,
            "missing index {idx}"
        );
    }
    assert_eq!(
        scalar(&conn, "SELECT count(*) FROM pragma_foreign_key_check"),
        0
    );
}

/// 0235 adds `include_smart_playlists`: a saved choice keeps its public
/// switch and reads on (1); any value outside 0..=1 is refused.
#[test]
fn compat_smart_playlists_switch_upgrade_defaults_on_and_checks_bool() {
    let at = MIGRATIONS
        .iter()
        .position(|m| m.version == 235)
        .expect("migration 235");
    let conn = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    conn.execute_batch(
        "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'U', 1);
         INSERT INTO compat_user_settings (user_id, include_public_playlists) VALUES ('u1', 1);",
    )
    .unwrap();
    let conn = migrate(conn, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(scalar(&conn, "PRAGMA user_version"), 235);
    assert_eq!(
        scalar(
            &conn,
            "SELECT include_public_playlists FROM compat_user_settings WHERE user_id = 'u1'"
        ),
        1
    );
    assert_eq!(
        scalar(
            &conn,
            "SELECT include_smart_playlists FROM compat_user_settings WHERE user_id = 'u1'"
        ),
        1
    );
    let refused = conn
        .execute(
            "UPDATE compat_user_settings SET include_smart_playlists = 2 WHERE user_id = 'u1'",
            [],
        )
        .unwrap_err()
        .to_string();
    assert!(refused.contains("CHECK"), "{refused}");
    conn.execute(
        "UPDATE compat_user_settings SET include_smart_playlists = 0 WHERE user_id = 'u1'",
        [],
    )
    .unwrap();
}

/// 0236 adds `app_css_themes`, empty: appearance and CSS-save rows carried
/// from 0235 stay as they were, empty sheets and revision 0 are refused,
/// one person cannot hold two themes under one folded name (another can),
/// and a person's themes go with their account.
#[test]
fn css_themes_upgrade_keeps_appearance_rows() {
    let at = MIGRATIONS
        .iter()
        .position(|m| m.version == 236)
        .expect("migration 236");
    let conn = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&conn, "PRAGMA user_version"), 235);
    conn.execute_batch(
        "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'U', 1);
         INSERT INTO auth_users (id, display_name, created_at) VALUES ('u2', 'V', 2);
         INSERT INTO app_user_appearances (user_id, theme, custom_css, updated_at)
             VALUES ('u1', 'dark', 'a { color: red; }', 3);
         INSERT INTO app_custom_css_saves (user_id, css, saved_at)
             VALUES ('u1', 'a { color: red; }', 4);",
    )
    .unwrap();
    let conn = migrate(conn, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(scalar(&conn, "PRAGMA user_version"), 236);
    assert_eq!(
        texts(
            &conn,
            "SELECT theme || ':' || custom_css FROM app_user_appearances WHERE user_id = 'u1'",
            []
        ),
        ["dark:a { color: red; }"],
        "the appearance row is unchanged"
    );
    assert_eq!(
        texts(
            &conn,
            "SELECT css FROM app_custom_css_saves WHERE user_id = 'u1'",
            []
        ),
        ["a { color: red; }"],
        "the CSS save row is unchanged"
    );
    assert_eq!(
        scalar(&conn, "SELECT COUNT(*) FROM app_css_themes"),
        0,
        "the new table starts empty"
    );
    let insert_theme = |id: &str, user: &str, folded: &str, css: &str, revision: i64| {
        conn.execute(
            "INSERT INTO app_css_themes \
             (id, user_id, name, name_folded, css, revision, content_hash, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'hash', 5, 5)",
            rusqlite::params![id, user, folded, folded, css, revision],
        )
    };
    assert!(insert_theme("t1", "u1", "cafe", "a {}", 1).is_ok());
    assert!(
        insert_theme("t2", "u1", "cafe", "b {}", 1).is_err(),
        "one folded name per person"
    );
    assert!(
        insert_theme("t3", "u2", "cafe", "b {}", 1).is_ok(),
        "another person may hold the same folded name"
    );
    assert!(
        insert_theme("t4", "u1", "empty", "", 1).is_err(),
        "an empty sheet is refused"
    );
    assert!(
        insert_theme("t5", "u1", "rev0", "a {}", 0).is_err(),
        "revision 0 is refused"
    );
    assert_eq!(
        scalar(&conn, "SELECT COUNT(*) FROM app_css_themes"),
        2,
        "only the two valid themes landed"
    );
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         DELETE FROM auth_users WHERE id = 'u1';",
    )
    .unwrap();
    assert_eq!(
        texts(
            &conn,
            "SELECT id || ':' || user_id FROM app_css_themes ORDER BY id",
            []
        ),
        ["t3:u2"],
        "a person's themes go with their account"
    );
}

/// 0237 adds `visibility` and `disabled_at` to `app_css_themes`: Phase 1
/// rows at 0236 carry over private and not disabled, appearance and CSS-save
/// rows stay, the CHECK refuses a visibility outside the enum's, and the
/// shared-browse index lands.
#[test]
fn css_theme_sharing_upgrade_keeps_phase_one_themes_private() {
    let at = MIGRATIONS
        .iter()
        .position(|m| m.version == 237)
        .expect("migration 237");
    let conn = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&conn, "PRAGMA user_version"), 236);
    conn.execute_batch(
        "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'U', 1);
         INSERT INTO app_user_appearances (user_id, theme, custom_css, updated_at)
             VALUES ('u1', 'dark', 'a { color: red; }', 3);
         INSERT INTO app_custom_css_saves (user_id, css, saved_at)
             VALUES ('u1', 'a { color: red; }', 4);
         INSERT INTO app_css_themes \
             (id, user_id, name, name_folded, css, revision, content_hash, created_at, updated_at) \
             VALUES ('t1', 'u1', 'Café', 'cafe', 'a { color: red; }', 2, 'hash', 5, 6);",
    )
    .unwrap();
    let conn = migrate(conn, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(scalar(&conn, "PRAGMA user_version"), 237);
    assert_eq!(
        texts(
            &conn,
            "SELECT theme || ':' || custom_css FROM app_user_appearances WHERE user_id = 'u1'",
            []
        ),
        ["dark:a { color: red; }"],
        "the appearance row is unchanged"
    );
    assert_eq!(
        texts(
            &conn,
            "SELECT css FROM app_custom_css_saves WHERE user_id = 'u1'",
            []
        ),
        ["a { color: red; }"],
        "the CSS save row is unchanged"
    );
    assert_eq!(
        texts(
            &conn,
            "SELECT name || ':' || revision || ':' || visibility || ':' || \
             CASE WHEN disabled_at IS NULL THEN 'enabled' ELSE 'disabled' END \
             FROM app_css_themes WHERE id = 't1'",
            []
        ),
        ["Café:2:private:enabled"],
        "the Phase 1 theme carries over private and not disabled"
    );
    let refused = conn
        .execute(
            "UPDATE app_css_themes SET visibility = 'everyone' WHERE id = 't1'",
            [],
        )
        .unwrap_err()
        .to_string();
    assert!(refused.contains("CHECK"), "{refused}");
    conn.execute(
        "UPDATE app_css_themes SET visibility = 'shared', disabled_at = 7 WHERE id = 't1'",
        [],
    )
    .unwrap();
    assert_eq!(
        texts(
            &conn,
            "SELECT visibility || ':' || disabled_at FROM app_css_themes WHERE id = 't1'",
            []
        ),
        ["shared:7"]
    );
    let index_sql: Vec<String> = texts(
        &conn,
        "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = 'app_css_themes_shared'",
        [],
    );
    let index_sql = index_sql[0]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(
        index_sql,
        "CREATE INDEX app_css_themes_shared ON app_css_themes (name_folded, id) WHERE visibility = 'shared'",
        "the partial shared-browse index lands"
    );
}

/// 0238 adds `request_kind` to `acquire_discovery_batches` and rebuilds
/// `acquire_discovery_batch_items` keyed on `(batch_id, item_key)` so track
/// batches can store multiple songs from the same album while existing album
/// rows carry over with `item_key = lower(release_group_mbid)` and preserved
/// rowids.
#[test]
fn playlist_track_batches_upgrade_rebuilds_items_and_keeps_rows() {
    let at = MIGRATIONS
        .iter()
        .position(|m| m.version == 238)
        .expect("migration 238");
    let conn = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&conn, "PRAGMA user_version"), 237);
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         INSERT INTO auth_users (id, display_name, role, created_at) VALUES ('u1', 'Ada', 'user', 1);
         INSERT INTO acquire_discovery_batches (id, user_id, name, source_section, created_at, source)
             VALUES ('b1', 'u1', 'Road Trip', '', 1000, 'playlist');
         INSERT INTO acquire_discovery_batch_items
             (rowid, batch_id, release_group_mbid, artist_mbid, album_name, artist_name, outcome,
              added_at, song_count, request_generation)
         VALUES
             (17, 'b1', 'A0000000-0000-4000-8000-000000000001', 'ar1', 'Harbour Lights',
              'Willow Fen', 'requested', 1000, 2, 3);",
    )
    .unwrap();

    let conn = migrate(conn, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
    assert_eq!(scalar(&conn, "PRAGMA user_version"), 238);

    let fresh = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..=at], None),
    )
    .unwrap();
    assert_eq!(
        schema_rows(&conn),
        schema_rows(&fresh),
        "upgrade schema equals fresh schema"
    );

    assert_eq!(
        texts(
            &conn,
            "SELECT request_kind FROM acquire_discovery_batches WHERE id = 'b1'",
            []
        ),
        ["album"],
        "existing batches default to album"
    );
    assert_eq!(
        texts(
            &conn,
            "SELECT rowid || ':' || item_key || ':' || release_group_mbid || ':' || \
             COALESCE(recording_mbid, 'null') || ':' || COALESCE(track_title, 'null') || ':' || \
             song_count || ':' || request_generation \
             FROM acquire_discovery_batch_items WHERE batch_id = 'b1'",
            []
        ),
        [
            "17:a0000000-0000-4000-8000-000000000001:A0000000-0000-4000-8000-000000000001:null:null:2:3"
        ],
        "existing album batch item preserves rowid and backfills lowercased item_key"
    );

    // Track batch allows two songs from the same release group.
    conn.execute_batch(
        "INSERT INTO acquire_discovery_batches (id, user_id, name, created_at, source, request_kind)
             VALUES ('b2', 'u1', 'Songs', 2000, 'playlist', 'track');
         INSERT INTO acquire_discovery_batch_items
             (batch_id, item_key, release_group_mbid, recording_mbid, album_name, artist_name,
              track_title, outcome, added_at, request_generation)
         VALUES
             ('b2', 'track:11111111-1111-4111-8111-111111111111',
              'a0000000-0000-4000-8000-000000000001',
              '11111111-1111-4111-8111-111111111111',
              'Harbour Lights', 'Willow Fen', 'Paper Lanterns', 'requested', 2000, 1),
             ('b2', 'track:22222222-2222-4222-8222-222222222222',
              'a0000000-0000-4000-8000-000000000001',
              '22222222-2222-4222-8222-222222222222',
              'Harbour Lights', 'Willow Fen', 'Salt Road', 'requested', 2000, 1);",
    )
    .unwrap();

    // CHECK constraints enforce closed values and lowercased non-empty item_key.
    for bad in [
        "UPDATE acquire_discovery_batches SET request_kind = 'artist' WHERE id = 'b2'",
        "INSERT INTO acquire_discovery_batch_items (batch_id, item_key, release_group_mbid, outcome, added_at) \
         VALUES ('b2', '', 'rg', 'requested', 1)",
        "INSERT INTO acquire_discovery_batch_items (batch_id, item_key, release_group_mbid, outcome, added_at) \
         VALUES ('b2', 'UPPER', 'rg', 'requested', 1)",
    ] {
        let err = conn.execute(bad, []).unwrap_err().to_string();
        assert!(err.contains("CHECK"), "{bad}: {err}");
    }

    // Cascade delete from auth_users cleans up both tables.
    conn.execute("DELETE FROM auth_users WHERE id = 'u1'", [])
        .unwrap();
    assert_eq!(
        scalar(&conn, "SELECT COUNT(*) FROM acquire_discovery_batches"),
        0
    );
    assert_eq!(
        scalar(&conn, "SELECT COUNT(*) FROM acquire_discovery_batch_items"),
        0
    );
}

/// 0234 widens `catalog_smart_playlists.sort` for random and personal
/// orders while preserving rows, rowids, revisions, rules JSON and 0219's
/// create receipts. The rebuilt schema matches a fresh migration and the
/// foreign-keys-off guard refuses running inside a transaction.
#[test]
fn smart_playlist_sorts_upgrade_keeps_rows_and_creates() {
    let at = MIGRATIONS
        .iter()
        .position(|m| m.version == 234)
        .expect("migration 234");
    let conn = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    let rules_a = r#"{"match":"all","rules":[{"field":"rating","op":"at_least","value":4}]}"#;
    let rules_b = r#"{"match":"any","rules":[{"field":"genre","op":"is","value":"Rock"}]}"#;
    conn.execute_batch(&format!(
        "PRAGMA foreign_keys = ON;
         INSERT INTO auth_users (id, display_name, role, created_at) VALUES ('u', 'Listener', 'trusted', 1);
         INSERT INTO catalog_smart_playlists
             (rowid, id, user_id, name, revision, rules_json, sort, sort_order, item_limit)
         VALUES
             (42, 'p1', 'u', 'Album order', 5, '{rules_a}', 'album', 'desc', 10),
             (43, 'p2', 'u', 'Limited', 2, '{rules_b}', 'artist', 'asc', NULL);
         INSERT INTO catalog_smart_playlist_creates
             (user_id, idempotency_key, request_hash, playlist_id, created_at)
         VALUES ('u', '11111111-1111-4111-8111-111111111111', 'legacyhash', 'p1', 1000);"
    ))
    .unwrap();

    let before = schema_rows(&conn);
    let conn = migrate(conn, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
    assert_eq!(scalar(&conn, "PRAGMA user_version"), 234);

    let after = schema_rows(&conn);
    let fresh = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..=at], None),
    )
    .unwrap();
    assert_eq!(
        after,
        schema_rows(&fresh),
        "upgrade schema equals fresh schema"
    );
    assert_eq!(
        before.len(),
        after.len(),
        "0234 adds or drops no schema row"
    );
    let changed: Vec<_> = before
        .iter()
        .zip(&after)
        .filter(|(old, new)| old != new)
        .collect();
    assert_eq!(changed.len(), 1, "only catalog_smart_playlists SQL changed");
    assert_eq!(changed[0].1.0, "table");
    assert_eq!(changed[0].1.1, "catalog_smart_playlists");
    assert!(
        !table_names(&conn)
            .iter()
            .any(|name| name.contains("smart_playlist_sorts")),
        "temporary guard tables are dropped"
    );

    let (rowid, revision, rules_json, sort, sort_order, item_limit): (
        i64,
        i64,
        String,
        String,
        String,
        Option<i64>,
    ) = conn
        .query_row(
            "SELECT rowid, revision, rules_json, sort, sort_order, item_limit
             FROM catalog_smart_playlists WHERE id = 'p1'",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(rowid, 42);
    assert_eq!(revision, 5);
    assert_eq!(rules_json, rules_a);
    assert_eq!(
        (sort.as_str(), sort_order.as_str(), item_limit),
        ("album", "desc", Some(10))
    );
    assert_eq!(
        scalar(
            &conn,
            "SELECT COUNT(*) FROM catalog_smart_playlist_creates
             WHERE playlist_id = 'p1' AND user_id = 'u'"
        ),
        1,
        "create receipt foreign key survives"
    );

    for sort in ["random", "play_count", "rating", "last_played"] {
        conn.execute(
            "UPDATE catalog_smart_playlists SET sort = ?1 WHERE id = 'p2'",
            [sort],
        )
        .unwrap_or_else(|error| panic!("sort {sort} must be accepted: {error}"));
    }
    for bad_sql in [
        "UPDATE catalog_smart_playlists SET sort = 'year' WHERE id = 'p1'",
        "UPDATE catalog_smart_playlists SET sort_order = 'up' WHERE id = 'p1'",
        "UPDATE catalog_smart_playlists SET item_limit = 0 WHERE id = 'p1'",
        "UPDATE catalog_smart_playlists SET item_limit = 10001 WHERE id = 'p1'",
        "UPDATE catalog_smart_playlists SET rules_json = 'not-json' WHERE id = 'p1'",
        "UPDATE catalog_smart_playlists SET name = '   ' WHERE id = 'p1'",
    ] {
        assert!(
            conn.execute(bad_sql, []).is_err(),
            "expected failure: {bad_sql}"
        );
    }
    assert_eq!(
        scalar(
            &conn,
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'index' AND name = 'idx_catalog_smart_playlists_owner'"
        ),
        1,
        "owner index recreated"
    );
    assert_eq!(
        scalar(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"),
        0
    );

    // Running the body inside an open transaction leaves foreign keys on, so
    // the guard refuses before touching the table.
    let guarded = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    guarded.execute_batch("BEGIN IMMEDIATE;").unwrap();
    let body = MIGRATIONS[at]
        .sql
        .replace("BEGIN IMMEDIATE;\n", "")
        .replace("COMMIT;\n", "");
    let error = guarded.execute_batch(&body).unwrap_err().to_string();
    assert!(
        error.contains("CHECK constraint failed"),
        "foreign-keys-on guard must refuse: {error}"
    );
    let _ = guarded.execute_batch("ROLLBACK;");
}

/// 0217 adds `members_steer`: a live Jam defaults to off (0) and any value
/// outside 0..=1 is refused.
#[test]
fn jam_members_steer_upgrade_defaults_off_and_checks_bool() {
    let at = MIGRATIONS
        .iter()
        .position(|m| m.version == 217)
        .expect("migration 217");
    let conn = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    conn.execute_batch(
        "INSERT INTO auth_users (id, display_name, created_at) VALUES ('host', 'Host', 1);
         INSERT INTO catalog_jams (id, host_user_id, name, playing_json, created_at, expires_at)
             VALUES ('j1', 'host', 'Party', '{}', 1, 100);",
    )
    .unwrap();

    let conn = migrate(conn, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(
        scalar(
            &conn,
            "SELECT members_steer FROM catalog_jams WHERE id = 'j1'"
        ),
        0
    );
    let refused = conn
        .execute(
            "UPDATE catalog_jams SET members_steer = 2 WHERE id = 'j1'",
            [],
        )
        .unwrap_err()
        .to_string();
    assert!(refused.contains("CHECK"), "value 2 refused: {refused}");
    conn.execute(
        "UPDATE catalog_jams SET members_steer = 1 WHERE id = 'j1'",
        [],
    )
    .unwrap();
    assert_eq!(
        scalar(
            &conn,
            "SELECT members_steer FROM catalog_jams WHERE id = 'j1'"
        ),
        1
    );
}

/// 0218 splits semicolon-joined local genre rows into separate rows in order,
/// trims and drops empties/duplicates, avoids colliding with non-local rows or
/// mismatched rows, refreshes genre artwork revisions for the split names, and
/// drops the legacy scalar update trigger and genre artwork track index.
#[test]
fn split_joined_genres_upgrade_splits_local_rows_and_drops_legacy_objects() {
    let at = MIGRATIONS
        .iter()
        .position(|m| m.version == 218)
        .expect("migration 218");
    let conn = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();

    assert_eq!(
        scalar(
            &conn,
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' \
             AND name = 'trg_normalized_genres_legacy_scalar_update'"
        ),
        1,
        "legacy trigger exists before 0218"
    );
    assert_eq!(
        scalar(
            &conn,
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' \
             AND name = 'idx_local_tracks_genre_artwork'"
        ),
        1,
        "legacy index exists before 0218"
    );

    conn.execute_batch(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
             VALUES ('ar1', 'Artist', 'artist', 'person', 1, 1);
         INSERT INTO local_albums (
             id, root_id, grouping_key, title, title_folded, album_artist_id,
             album_artist_name, album_artist_name_folded, primary_genre, grouping_source,
             created_at, updated_at
         ) VALUES (
             'al1', 'r1', 'gk1', 'Album', 'album', 'ar1', 'Artist', 'artist', 'Rock; Pop',
             'automatic', 1, 1
         );
         INSERT INTO local_tracks (
             id, local_album_id, root_id, relative_path, file_path, path_hash,
             file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
             artist_name, artist_name_folded, album_title, album_title_folded,
             disc_number, track_number, genre, genre_folded, file_format,
             availability, ingest_source, imported_at, membership_source
         ) VALUES
             ('t-joined', 'al1', 'r1', '1.flac', '/m/1.flac', 'h1', 100, 1, 's1', 'T1', 't1',
              'Artist', 'artist', 'Album', 'album', 1, 1, 'Rock; Pop', 'rock; pop', 'flac', 'indexed', 'scan', 1, 'automatic'),
             ('t-dup', 'al1', 'r1', '2.flac', '/m/2.flac', 'h2', 100, 1, 's2', 'T2', 't2',
              'Artist', 'artist', 'Album', 'album', 1, 2, 'Rock; Pop; Jazz', 'rock; pop; jazz', 'flac', 'indexed', 'scan', 1, 'automatic'),
             ('t-empties', 'al1', 'r1', '3.flac', '/m/3.flac', 'h3', 100, 1, 's3', 'T3', 't3',
              'Artist', 'artist', 'Album', 'album', 1, 3, 'A;;B; ', 'a;;b; ', 'flac', 'indexed', 'scan', 1, 'automatic'),
             ('t-mb', 'al1', 'r1', '4.flac', '/m/4.flac', 'h4', 100, 1, 's4', 'T4', 't4',
              'Artist', 'artist', 'Album', 'album', 1, 4, 'Rock; Pop', 'rock; pop', 'flac', 'indexed', 'scan', 1, 'automatic'),
             ('t-fw1', 'al1', 'r1', '5.flac', '/m/5.flac', 'h5', 100, 1, 's5', 'T5', 't5',
              'Artist', 'artist', 'Album', 'album', 1, 5, 'Jazz; Blues', 'jazz; blues', 'flac', 'indexed', 'scan', 1, 'automatic'),
             ('t-fw2', 'al1', 'r1', '5b.flac', '/m/5b.flac', 'h5b', 100, 1, 's5b', 'T5b', 't5b',
              'Artist', 'artist', 'Album', 'album', 1, 8, 'Rock; Blues', 'rock; blues', 'flac', 'indexed', 'scan', 1, 'automatic'),
             ('t-fw3', 'al1', 'r1', '5c.flac', '/m/5c.flac', 'h5c', 100, 1, 's5c', 'T5c', 't5c',
              'Artist', 'artist', 'Album', 'album', 1, 9, 'Jazz; Blues', 'jazz; blues', 'flac', 'indexed', 'scan', 1, 'automatic'),
             ('t-nbsp', 'al1', 'r1', '5d.flac', '/m/5d.flac', 'h5d', 100, 1, 's5d', 'T5d', 't5d',
              'Artist', 'artist', 'Album', 'album', 1, 10, 'Rock;\u{00A0}Pop;\u{3000}Soul', 'rock; pop; soul', 'flac', 'indexed', 'scan', 1, 'automatic'),
             ('t-mismatch', 'al1', 'r1', '6.flac', '/m/6.flac', 'h6', 100, 1, 's6', 'T6', 't6',
              'Artist', 'artist', 'Album', 'album', 1, 6, 'Odd; Name', 'odd name', 'flac', 'indexed', 'scan', 1, 'automatic'),
             ('t-plain', 'al1', 'r1', '7.flac', '/m/7.flac', 'h7', 100, 1, 's7', 'T7', 't7',
              'Artist', 'artist', 'Album', 'album', 1, 7, 'Hip-Hop/Rap', 'hip-hop/rap', 'flac', 'indexed', 'scan', 1, 'automatic');

         INSERT INTO local_track_genres (local_track_id, position, name, folded_name, source, source_document_revision) VALUES
             ('t-joined', 0, 'Rock; Pop', 'rock; pop', 'local', 'rev-1'),
             ('t-dup', 0, 'Rock', 'rock', 'local', 'rev-2'),
             ('t-dup', 1, 'Rock; Pop; Jazz', 'rock; pop; jazz', 'local', 'rev-2'),
             ('t-empties', 0, 'A;;B; ', 'a;;b; ', 'local', 'rev-3'),
             ('t-empties', 1, 'Rock; rock', 'rock; rock', 'local', 'rev-3'),
             ('t-mb', 0, 'Jazz; Funk', 'jazz; funk', 'musicbrainz', NULL),
             ('t-mb', 1, 'Rock; Pop', 'rock; pop', 'local', 'rev-4'),
             ('t-fw1', 0, 'Jazz; Blues', 'jazz; blues', 'local', 'rev-5a'),
             ('t-fw1', 1, 'Rock；Pop', 'rock;pop', 'local', 'rev-5a'),
             ('t-fw2', 0, 'Rock; Blues', 'rock; blues', 'local', 'rev-5b'),
             ('t-fw2', 1, 'Rock；Pop', 'rock;pop', 'local', 'rev-5b'),
             ('t-fw3', 0, 'Jazz; Blues', 'jazz; blues', 'local', 'rev-5c'),
             ('t-fw3', 1, '；Pop', ';pop', 'local', 'rev-5c'),
             ('t-nbsp', 0, 'Rock;\u{00A0}Pop;\u{3000}Soul', 'rock; pop; soul', 'local', 'rev-5d'),
             ('t-mismatch', 0, 'Odd; Name', 'odd name', 'local', 'rev-6'),
             ('t-plain', 0, 'Hip-Hop/Rap', 'hip-hop/rap', 'local', 'rev-7'),
             ('t-plain', 1, 'Folk, World, & Country', 'folk, world, & country', 'local', 'rev-7');

         DELETE FROM catalog_genre_artwork_revisions;",
    )
    .unwrap();

    let conn = migrate(conn, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();

    let rows_for = |track_id: &str| -> Vec<(i64, String, String, String)> {
        let mut stmt = conn
            .prepare(
                "SELECT position, name, folded_name, source FROM local_track_genres \
                 WHERE local_track_id = ?1 ORDER BY position",
            )
            .unwrap();
        stmt.query_map([track_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    };

    assert_eq!(
        rows_for("t-joined"),
        vec![
            (0, "Rock".to_owned(), "rock".to_owned(), "local".to_owned()),
            (1, "Pop".to_owned(), "pop".to_owned(), "local".to_owned()),
        ]
    );
    assert_eq!(
        rows_for("t-dup"),
        vec![
            (0, "Rock".to_owned(), "rock".to_owned(), "local".to_owned()),
            (1, "Pop".to_owned(), "pop".to_owned(), "local".to_owned()),
            (2, "Jazz".to_owned(), "jazz".to_owned(), "local".to_owned()),
        ]
    );
    assert_eq!(
        rows_for("t-empties"),
        vec![
            (0, "A".to_owned(), "a".to_owned(), "local".to_owned()),
            (1, "B".to_owned(), "b".to_owned(), "local".to_owned()),
            (2, "Rock".to_owned(), "rock".to_owned(), "local".to_owned()),
        ]
    );
    assert_eq!(
        rows_for("t-mb"),
        vec![
            (
                0,
                "Jazz; Funk".to_owned(),
                "jazz; funk".to_owned(),
                "musicbrainz".to_owned()
            ),
            (
                1,
                "Rock; Pop".to_owned(),
                "rock; pop".to_owned(),
                "local".to_owned()
            ),
        ],
        "track holding a non-local genre row is left alone entirely"
    );
    assert_eq!(
        rows_for("t-fw1"),
        vec![
            (0, "Jazz".to_owned(), "jazz".to_owned(), "local".to_owned()),
            (
                1,
                "Blues".to_owned(),
                "blues".to_owned(),
                "local".to_owned()
            ),
            (
                2,
                "Rock；Pop".to_owned(),
                "rock;pop".to_owned(),
                "local".to_owned()
            ),
        ],
        "full-width semicolon row keeps its whole folded_name when sibling row splits"
    );
    assert_eq!(
        rows_for("t-fw2"),
        vec![
            (0, "Rock".to_owned(), "rock".to_owned(), "local".to_owned()),
            (
                1,
                "Blues".to_owned(),
                "blues".to_owned(),
                "local".to_owned()
            ),
            (
                2,
                "Rock；Pop".to_owned(),
                "rock;pop".to_owned(),
                "local".to_owned()
            ),
        ],
        "full-width semicolon row is not dropped as a duplicate of split 'Rock'"
    );
    assert_eq!(
        rows_for("t-fw3"),
        vec![
            (0, "Jazz".to_owned(), "jazz".to_owned(), "local".to_owned()),
            (
                1,
                "Blues".to_owned(),
                "blues".to_owned(),
                "local".to_owned()
            ),
            (2, "；Pop".to_owned(), ";pop".to_owned(), "local".to_owned()),
        ],
        "leading full-width semicolon row is kept whole, never dropped as empty"
    );
    assert_eq!(
        rows_for("t-nbsp"),
        vec![
            (0, "Rock".to_owned(), "rock".to_owned(), "local".to_owned()),
            (1, "Pop".to_owned(), "pop".to_owned(), "local".to_owned()),
            (2, "Soul".to_owned(), "soul".to_owned(), "local".to_owned()),
        ],
        "no-break space and ideographic space are trimmed from split parts"
    );
    assert_eq!(
        rows_for("t-mismatch"),
        vec![(
            0,
            "Odd; Name".to_owned(),
            "odd name".to_owned(),
            "local".to_owned()
        )],
        "mismatched semicolon count row is left alone"
    );
    assert_eq!(
        rows_for("t-plain"),
        vec![
            (
                0,
                "Hip-Hop/Rap".to_owned(),
                "hip-hop/rap".to_owned(),
                "local".to_owned()
            ),
            (
                1,
                "Folk, World, & Country".to_owned(),
                "folk, world, & country".to_owned(),
                "local".to_owned()
            ),
        ],
        "plain rows with slash or comma stay untouched"
    );

    for genre in ["rock", "pop", "jazz", "a", "b", "soul"] {
        let rev: i64 = conn
            .query_row(
                "SELECT COALESCE((SELECT value FROM catalog_genre_artwork_revisions WHERE genre_folded = ?1), 0)",
                [genre],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            rev > 0,
            "split genre '{genre}' must get a positive artwork revision"
        );
    }

    assert_eq!(
        scalar(
            &conn,
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' \
             AND name = 'trg_normalized_genres_legacy_scalar_update'"
        ),
        0,
        "legacy trigger must be dropped"
    );
    assert_eq!(
        scalar(
            &conn,
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' \
             AND name = 'idx_local_tracks_genre_artwork'"
        ),
        0,
        "legacy index must be dropped"
    );
}

/// 0216 adds guest columns and the guest token index: a live Jam keeps its
/// people and songs, a person is an account or a guest (never both or
/// neither), a token is never used twice, and deleting the host leaves
/// nothing in the three tables.
#[test]
fn jam_guests_upgrade_keeps_live_jams_and_holds_guest_rules() {
    let at = MIGRATIONS.iter().position(|m| m.version == 216).unwrap();
    let conn = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    conn.execute_batch(
        "INSERT INTO auth_users (id, display_name, created_at)
             VALUES ('host', 'Host', 1), ('member', 'Member', 1);
         INSERT INTO catalog_jams (id, host_user_id, name, playing_json, created_at, expires_at)
             VALUES ('j1', 'host', 'Party', '{}', 1, 100);
         INSERT INTO catalog_jam_people (id, jam_id, user_id, state)
             VALUES (1, 'j1', 'host', 'joined'), (2, 'j1', 'member', 'joined');
         INSERT INTO catalog_jam_songs (jam_id, track_id, added_by, place)
             VALUES ('j1', 't1', 1, 1), ('j1', 't2', 2, NULL);",
    )
    .unwrap();

    let conn = migrate(conn, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(
        scalar(
            &conn,
            "SELECT COUNT(*) FROM catalog_jams \
             WHERE id = 'j1' AND guest_door IS NULL AND guest_misses = 0"
        ),
        1
    );
    assert_eq!(
        scalar(
            &conn,
            "SELECT COUNT(*) FROM catalog_jam_people \
             WHERE jam_id = 'j1' AND guest_name IS NULL AND guest_token IS NULL"
        ),
        2
    );
    assert_eq!(
        scalar(
            &conn,
            "SELECT COUNT(*) FROM catalog_jam_songs WHERE jam_id = 'j1'"
        ),
        2
    );

    // Many guests fit in one Jam, joined or waiting.
    conn.execute_batch(
        "INSERT INTO catalog_jam_people (jam_id, user_id, state, guest_name, guest_token)
             VALUES ('j1', NULL, 'joined', 'Kim', 'tok-1'),
                    ('j1', NULL, 'waiting', 'Pat', 'tok-2');",
    )
    .unwrap();

    for (sql, rule, kind) in [
        (
            "INSERT INTO catalog_jam_people (jam_id, user_id, state, guest_name, guest_token)
             VALUES ('j1', 'member', 'invited', 'Oops', 'tok-x')",
            "account with guest name",
            "CHECK",
        ),
        (
            "INSERT INTO catalog_jam_people (jam_id, user_id, state, guest_name, guest_token)
             VALUES ('j1', NULL, 'joined', NULL, NULL)",
            "neither account nor guest",
            "CHECK",
        ),
        (
            "INSERT INTO catalog_jam_people (jam_id, user_id, state, guest_name, guest_token)
             VALUES ('j1', NULL, 'joined', 'NoTok', NULL)",
            "guest without token",
            "CHECK",
        ),
        (
            "INSERT INTO catalog_jam_people (jam_id, user_id, state, guest_name, guest_token)
             VALUES ('j1', NULL, 'joined', 'Dup', 'tok-1')",
            "token used twice",
            "UNIQUE",
        ),
    ] {
        let refused = conn.execute(sql, []).unwrap_err().to_string();
        assert!(refused.contains(kind), "{rule}: {refused}");
    }

    conn.execute("DELETE FROM auth_users WHERE id = 'host'", [])
        .unwrap();
    for table in ["catalog_jams", "catalog_jam_people", "catalog_jam_songs"] {
        assert_eq!(
            scalar(&conn, &format!("SELECT COUNT(*) FROM {table}")),
            0,
            "deleting host clears {table}"
        );
    }
}

/// 0215 adds the Jam's three tables, empty. Two rules a write relies on are
/// in them: one Jam per host and one joined Jam per person, however many
/// invites.
#[test]
fn jams_upgrade_adds_empty_tables_that_hold_their_rules() {
    let at = MIGRATIONS.iter().position(|m| m.version == 215).unwrap();
    let conn = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    conn.execute_batch(
        "INSERT INTO auth_users (id, display_name, created_at) \
         VALUES ('host', 'Host', 1), ('guest', 'Guest', 1);",
    )
    .unwrap();
    let conn = migrate(conn, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    for table in ["catalog_jams", "catalog_jam_people", "catalog_jam_songs"] {
        let rows = scalar(&conn, &format!("SELECT COUNT(*) FROM {table}"));
        assert_eq!(rows, 0, "{table}");
    }
    conn.execute_batch(
        "INSERT INTO catalog_jams (id, host_user_id, name, playing_json, created_at, expires_at)
             VALUES ('a', 'host', 'A', '{}', 1, 2), ('b', 'guest', 'B', '{}', 1, 2);
         INSERT INTO catalog_jam_people (id, jam_id, user_id, state)
             VALUES (1, 'a', 'host', 'joined'), (2, 'b', 'host', 'invited');",
    )
    .unwrap();
    for (sql, rule) in [
        (
            "INSERT INTO catalog_jams (id, host_user_id, name, playing_json, created_at, \
             expires_at) VALUES ('c', 'host', 'C', '{}', 1, 2)",
            "one Jam per host",
        ),
        (
            "UPDATE catalog_jam_people SET state = 'joined' WHERE id = 2",
            "one joined Jam per person",
        ),
    ] {
        let refused = conn.execute(sql, []).unwrap_err().to_string();
        assert!(refused.contains("UNIQUE"), "{rule}: {refused}");
    }
}

/// 0214 adds the kind of thing a share was made from: a share made before
/// keeps its row and reads as songs picked in an app.
#[test]
fn share_kind_upgrade_keeps_shares_as_picked_songs() {
    let at = MIGRATIONS.iter().position(|m| m.version == 214).unwrap();
    let conn = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    conn.execute_batch(
        "INSERT INTO auth_users (id, display_name, role, created_at) \
             VALUES ('u1', 'One', 'trusted', 1); \
         INSERT INTO compat_shares (user_id, description, created_at, expires_at) \
             VALUES ('u1', 'Old', 1, 2)",
    )
    .unwrap();
    let conn = migrate(conn, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(
        scalar(
            &conn,
            "SELECT count(*) FROM compat_shares WHERE kind IS NULL AND description = 'Old'"
        ),
        1
    );
}

/// 0213 adds one unread column: a request asked before it keeps its task
/// and its ordinary place in the download queue.
#[test]
fn direct_track_order_upgrade_keeps_requests_in_order() {
    let at = MIGRATIONS.iter().position(|m| m.version == 213).unwrap();
    let conn = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    conn.execute_batch(
        "INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, artist_name, \
             album_title, requested_at, status, download_task_id, request_kind) \
         VALUES ('track:example', 'example', 'Example', 'Single', 0, 'downloading', \
             'existing', 'track')",
    )
    .unwrap();
    let conn = migrate(conn, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(
        scalar(
            &conn,
            "SELECT count(*) FROM request_history \
             WHERE direct_at IS NULL AND download_task_id = 'existing'"
        ),
        1
    );
}

/// Release-date indexes can be added to a populated library, normalizing
/// malformed month/day fragments and replacing `idx_local_albums_latest_release`.
#[test]
fn original_release_sort_upgrade_keeps_existing_album_dates() {
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 211)
        .unwrap();
    let conn = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&conn, "PRAGMA user_version"), 210);
    conn.execute_batch(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
             VALUES ('artist', 'Artist', 'artist', 'person', 1, 1);
         INSERT INTO local_albums
            (id, root_id, grouping_key, title, title_folded, year, original_release_date,
             album_artist_id, grouping_source, created_at, updated_at)
         VALUES ('album', 'root', 'album', 'Album', 'album', 2016, '1976-08-25',
                 'artist', 'automatic', 1, 1);",
    )
    .unwrap();
    let conn = migrate(conn, &Chain::new(MIGRATIONS, None)).unwrap();
    let original: (i64, String, String) = conn
        .query_row(
            "SELECT year, original_release_date, release_sort_date FROM local_albums WHERE id = 'album'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(original, (2016, "1976-08-25".into(), "1976-08-25".into()));

    let cases: &[(Option<i64>, Option<&str>, Option<&str>)] = &[
        (Some(2016), Some("1976-08-25"), Some("1976-08-25")),
        (Some(2016), Some("1976-08"), Some("1976-08")),
        (Some(2016), Some("1976"), Some("1976")),
        (Some(2016), Some("1998-00"), Some("1998")),
        (Some(2016), Some("1998-13"), Some("1998")),
        (Some(2016), Some("1998-99-99"), Some("1998")),
        (Some(2016), Some("1998-02-00"), Some("1998")),
        (Some(2016), Some("0000"), Some("2016")),
        (Some(2016), Some("unknown"), Some("2016")),
        (None, Some("0000"), None),
        (None, Some("unknown"), None),
        (None, None, None),
    ];
    for &(year, raw, want) in cases {
        conn.execute(
            "UPDATE local_albums SET year = ?1, original_release_date = ?2 WHERE id = 'album'",
            rusqlite::params![year, raw],
        )
        .unwrap();
        let got: Option<String> = conn
            .query_row(
                "SELECT release_sort_date FROM local_albums WHERE id = 'album'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            got.as_deref(),
            want,
            "year={year:?} original_release_date={raw:?}"
        );
    }

    let indexes = texts(
        &conn,
        "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'local_albums'",
        [],
    );
    assert!(
        !indexes
            .iter()
            .any(|name| name == "idx_local_albums_latest_release"),
        "0211 must drop replaced idx_local_albums_latest_release: {indexes:?}"
    );
    for added in [
        "idx_local_albums_release_sort_newest",
        "idx_local_albums_release_sort_oldest",
    ] {
        assert!(
            indexes.iter().any(|name| name == added),
            "0211 must create {added}: {indexes:?}"
        );
    }
}

/// Upgrading an instance keeps existing sessions valid and outside the
/// replacement namespace reserved for newly connected apps.
#[test]
fn app_connect_upgrade_preserves_existing_sessions() {
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 171)
        .unwrap();
    let conn = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    conn.execute_batch(
        "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u', 'Listener', 1);
         INSERT INTO auth_tokens
             (id, user_id, token_hash, issued_at, expires_at, last_seen_at, session_kind, label)
         VALUES ('browser', 'u', 'browser-hash', 1, 100, 1, 'standard', NULL),
                ('phone',   'u', 'phone-hash',   1, 100, 1, 'companion', 'My Player');",
    )
    .unwrap();
    let conn = migrate(conn, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(
        texts(
            &conn,
            "SELECT token_hash FROM auth_tokens WHERE revoked = 0 AND app_connect_key IS NULL ORDER BY id",
            []
        ),
        ["browser-hash", "phone-hash"]
    );
}

/// Upgrading through migration 187 drops the DELETE immutability triggers on
/// custom edition manifests and tracks so empty albums can be forgotten, while
/// keeping UPDATE immutability intact.
#[test]
fn forget_empty_album_custom_editions_allows_delete_keeps_update_immutable() {
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 187)
        .unwrap();
    let conn = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    conn.execute_batch(
        "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'Admin', 1);
         INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
             VALUES ('ar1', 'Artist', 'artist', 'person', 1, 1);
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
             album_artist_id, grouping_source, created_at, updated_at)
             VALUES ('al1', 'r1', 'g1', 'Album', 'album', 'ar1', 'automatic', 1, 1);
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
             album_title, album_title_folded, file_format, ingest_source, imported_at,
             membership_source, availability)
             VALUES ('t1', 'al1', 'r1', '/music/a.flac', 'a.flac', 'h1', 1, 0, 's',
                 'Track', 'track', 'Album', 'album', 'flac', 'scan', 1, 'automatic', 'missing');
         INSERT INTO library_custom_edition_manifests (id, local_album_id, version,
             release_group_mbid, album_title, album_artist_name, source_album_revision,
             input_revision, content_hash, sealed_by_user_id, sealed_at)
             VALUES ('m1', 'al1', 1, 'rg1', 'Album', 'Artist', 1, 'i', 'h', 'u1', 1);
         INSERT INTO library_custom_edition_tracks (manifest_id, ordinal, local_track_id,
             source_track_revision, stat_revision, tag_revision, title, artist_name,
             album_title, album_artist_name, disc_number, track_number)
             VALUES ('m1', 0, 't1', 1, 's', 't', 'Track', 'Artist', 'Album', 'Artist', 1, 1);",
    )
    .unwrap();
    let conn = migrate(conn, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    for (statement, message) in [
        (
            "UPDATE library_custom_edition_manifests SET album_title = 'X'",
            "custom edition manifests are immutable",
        ),
        (
            "UPDATE library_custom_edition_tracks SET title = 'X'",
            "custom edition tracks are immutable",
        ),
    ] {
        let refused = conn.execute(statement, []).unwrap_err();
        assert!(
            refused.to_string().contains(message),
            "{statement}: {refused}"
        );
    }
    conn.execute(
        "DELETE FROM library_custom_edition_tracks WHERE manifest_id = 'm1'",
        [],
    )
    .unwrap();
    conn.execute(
        "DELETE FROM library_custom_edition_manifests WHERE id = 'm1'",
        [],
    )
    .unwrap();
}

/// Saved rules start empty on upgrade and leave with their owner.
#[test]
fn smart_playlist_upgrade_preserves_ratings_and_cascades_rules() {
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 198)
        .unwrap();
    let conn = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    conn.execute_batch(
        "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u', 'Listener', 1);
         INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at)
         VALUES ('u', 'track', 'track-one', 5, 1);",
    )
    .unwrap();
    let conn = migrate(conn, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(scalar(&conn, "PRAGMA user_version"), 198);
    assert_eq!(
        scalar(&conn, "SELECT COUNT(*) FROM catalog_smart_playlists"),
        0
    );
    assert_eq!(
        scalar(
            &conn,
            "SELECT rating FROM catalog_user_ratings WHERE item_id='track-one'"
        ),
        5
    );
    conn.execute_batch(
        "PRAGMA foreign_keys=ON;
         INSERT INTO catalog_smart_playlists (id,user_id,name,min_rating) VALUES ('p','u','Stars',5);
         DELETE FROM auth_users WHERE id='u';",
    ).unwrap();
    assert_eq!(
        scalar(&conn, "SELECT COUNT(*) FROM catalog_smart_playlists"),
        0
    );
}

/// The files in `server/migrations/`, by name.
fn migration_files() -> Vec<(String, Vec<u8>)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut files: Vec<(String, Vec<u8>)> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, std::fs::read(&path).unwrap())
        })
        .collect();
    files.sort();
    files
}

/// Each shipped migration file still has the bytes it shipped with.
#[test]
fn shipped_migrations_keep_their_bytes() {
    use sha2::{Digest as _, Sha256};
    let found: Vec<(String, String)> = migration_files()
        .into_iter()
        .map(|(name, bytes)| {
            let digest = Sha256::digest(&bytes);
            let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
            (name, hex)
        })
        .collect();
    let pinned: Vec<(String, String)> = SHIPPED
        .iter()
        .map(|(name, hash)| ((*name).to_owned(), (*hash).to_owned()))
        .collect();
    assert_eq!(found, pinned);
}

/// Every file in `server/migrations/` is in the runner's list, in number
/// order, under its own number, and stamps that number, so applying them
/// in order on an empty database ends at the latest version.
#[test]
fn migrations_stamp_their_own_version_in_order() {
    let names: Vec<String> = migration_files()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    let listed: Vec<&str> = MIGRATIONS.iter().map(|migration| migration.name).collect();
    assert_eq!(names, listed, "the runner's list and the folder agree");
    let connection = Connection::open_in_memory().unwrap();
    let mut last = 0;
    for migration in MIGRATIONS {
        assert!(
            migration.version > last,
            "{} is out of order",
            migration.name
        );
        if last != 0 {
            assert_eq!(
                migration.version,
                last + 1,
                "{} skips a migration number after {last}",
                migration.name
            );
        }
        last = migration.version;
        assert_eq!(
            migration.name.split('_').next(),
            Some(format!("{:04}", migration.version).as_str()),
            "{} is listed under another number",
            migration.name
        );
        connection.execute_batch(migration.sql).unwrap();
        assert_eq!(
            scalar(&connection, "PRAGMA user_version"),
            migration.version,
            "{}",
            migration.name
        );
    }
    assert_eq!(last, latest_version());
}

/// Every stamp the runner can meet, on a copy of a fresh database restamped:
/// an empty file takes the baseline; a database the old chain left at its
/// last number (the baseline's schema) crosses the bridge, loses
/// `_sqlx_migrations`, takes the later files and ends equal to a fresh one;
/// an older stamp and one newer than the binary are refused with the file
/// unchanged; and a second run changes nothing.
#[test]
fn the_runner_takes_each_stamp_it_can_meet() {
    let dir = ScratchDir::new("runner-stamps");
    let fresh = dir.join("fresh.db");
    migrate_file(&fresh, &CHAIN).unwrap();
    let read = |path: &std::path::Path| Connection::open(path).unwrap();
    assert_eq!(
        scalar(&read(&fresh), "PRAGMA user_version"),
        latest_version(),
        "an empty file takes the baseline"
    );
    let fresh_schema = schema_rows(&read(&fresh));
    // The old chain's last schema is the baseline's.
    let baseline = dir.join("baseline.db");
    migrate_file(&baseline, &Chain::new(&MIGRATIONS[..1], None)).unwrap();

    let restamped = |name: &str, stamp: i64, bookkeeping: bool| {
        let path = dir.join(name);
        std::fs::copy(if bookkeeping { &baseline } else { &fresh }, &path).unwrap();
        let connection = read(&path);
        if bookkeeping {
            // The old chain's bookkeeping table `_sqlx_migrations`, as its
            // runner created it.
            connection
                .execute_batch(
                    "CREATE TABLE IF NOT EXISTS _sqlx_migrations (
                        version BIGINT PRIMARY KEY,
                        description TEXT NOT NULL,
                        installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
                        success BOOLEAN NOT NULL,
                        checksum BLOB NOT NULL,
                        execution_time BIGINT NOT NULL
                    );
                    INSERT INTO _sqlx_migrations (version, description, success, checksum,
                        execution_time) VALUES (134, 'loop states', TRUE, X'00', 1);",
                )
                .unwrap();
        }
        connection
            .pragma_update(None, "user_version", stamp)
            .unwrap();
        drop(connection);
        path
    };

    let bridged = restamped("bridged.db", BRIDGE_FROM, true);
    migrate_file(&bridged, &CHAIN).unwrap();
    let connection = read(&bridged);
    assert_eq!(scalar(&connection, "PRAGMA user_version"), latest_version());
    assert_eq!(
        schema_rows(&connection),
        fresh_schema,
        "the bridge drops `_sqlx_migrations` and leaves the schema of a fresh database"
    );
    drop(connection);

    for (name, stamp) in [
        ("older.db", BRIDGE_FROM - 1),
        ("newer.db", latest_version() + 1),
    ] {
        let path = restamped(name, stamp, false);
        let before = std::fs::read(&path).unwrap();
        let refused = migrate_file(&path, &CHAIN).unwrap_err();
        match (stamp > latest_version(), &refused) {
            (false, droppedneedle_kernel::db::DbError::Schema(SchemaError::TooOld { found })) => {
                assert_eq!(*found, stamp)
            }
            (
                true,
                droppedneedle_kernel::db::DbError::Schema(SchemaError::TooNew { found, latest }),
            ) => assert_eq!((*found, *latest), (stamp, latest_version())),
            _ => panic!("stamp {stamp}: {refused:?}"),
        }
        assert_eq!(std::fs::read(&path).unwrap(), before, "{name} is unchanged");
    }

    let before = std::fs::read(&fresh).unwrap();
    migrate_file(&fresh, &CHAIN).unwrap();
    assert_eq!(
        std::fs::read(&fresh).unwrap(),
        before,
        "a second run is a no-op"
    );
}

/// 0136 narrows the held-files reason list. A held row keeps its id and
/// every column, the rest of the schema is unchanged, and the narrowed list
/// refuses a download-only reason. A row holding a reason outside the list
/// is kept and reads as held by an earlier version.
#[test]
fn held_reasons_narrow_and_every_held_row_is_kept() {
    let dir = ScratchDir::new("held-reasons");
    let baseline = Chain::new(&MIGRATIONS[..1], None);
    let to_136 = Chain::new(&MIGRATIONS[..2], None);
    let held_at_135 = |name: &str, reason: &str| {
        let path = dir.join(name);
        let connection = migrate(Connection::open(&path).unwrap(), &baseline).unwrap();
        connection
            .execute_batch(
                "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'U', 1);
                 INSERT INTO acquire_held_entries (id, user_id, origin, group_key, state,
                     created_at, expires_at) VALUES (7, 'u1', 'download', 'album:rg', 'held',
                     1, 2);",
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO acquire_held_files (id, entry_id, root, path, original_name,
                     track_title, source, source_task_id, reason, reason_detail, state,
                     created_at) VALUES (42, 7, 'held', 'a/01.flac', '01.flac', 'One',
                     'soulseek', 't1', ?1, 'why', 'held', 1000)",
                [reason],
            )
            .unwrap();
        drop(connection);
        path
    };
    let row = |connection: &Connection| -> Vec<String> {
        connection
            .query_row(
                "SELECT id, entry_id, root, path, original_name, track_title, source,
                     source_task_id, reason, reason_detail, state, created_at
                 FROM acquire_held_files",
                [],
                |row| {
                    (0..12)
                        .map(|at| Ok(format!("{:?}", row.get_ref(at)?)))
                        .collect()
                },
            )
            .unwrap()
    };
    let others = |connection: &Connection| {
        let mut rows = schema_rows(connection);
        rows.retain(|(kind, name, _, _)| !(kind == "table" && name == "acquire_held_files"));
        rows
    };

    let kept = held_at_135("kept.db", "weak_match");
    let connection = Connection::open(&kept).unwrap();
    let (before_row, before_schema) = (row(&connection), others(&connection));
    drop(connection);
    migrate_file(&kept, &to_136).unwrap();
    let connection = Connection::open(&kept).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 136);
    assert_eq!(
        row(&connection),
        before_row,
        "the held row is kept as it was"
    );
    assert_eq!(
        others(&connection),
        before_schema,
        "indexes and triggers come back"
    );
    let refused = connection.execute(
        "UPDATE acquire_held_files SET reason = 'no_better_copy' WHERE id = 42",
        [],
    );
    assert!(refused.is_err(), "a download-only reason is no held reason");
    drop(connection);

    let outside = held_at_135("outside.db", "corrupt");
    migrate_file(&outside, &to_136).unwrap();
    let connection = Connection::open(&outside).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 136);
    assert_eq!(
        texts(
            &connection,
            "SELECT reason || ':' || path FROM acquire_held_files",
            []
        ),
        ["held_by_earlier_version:a/01.flac"]
    );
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

/// 0141 lets the import folder's work belong to no user: drop import jobs
/// gain their source (every carried job an upload), and a held entry may
/// have no owner and no expiry, a held file may sit in the import folder or
/// be held as unreadable. Every row keeps its id and rowid, no foreign key
/// breaks, the indexes come back, nothing else in the schema changes, and
/// the held triggers bump an owner's revision as before and no longer fail
/// on an entry of no user.
#[test]
fn import_folder_upgrade_keeps_every_row() {
    let dir = ScratchDir::new("import-folder-upgrade");
    let path = dir.join("app.db");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..6], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 140);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'U', 1);
             INSERT INTO drop_import_jobs (id, user_id, user_name, status, created_at,
                 upload_name, staging_dir, error)
                 VALUES ('j1', 'u1', 'U', 'completed', 5, 'Dummy.zip', '/imports/drop/j1', NULL);
             INSERT INTO drop_import_items (id, job_id, folder_name, status, updated_at,
                 staging_paths) VALUES (3, 'j1', 'Dummy', 'needs_review', 6, '[]');
             INSERT INTO acquire_held_entries (id, user_id, origin, group_key, drop_item_id,
                 state, created_at, expires_at, retry_tries, retry_at)
                 VALUES (7, 'u1', 'upload', 'upload:3', 3, 'held', 10, 20, 2, 30);
             INSERT INTO acquire_held_files (id, entry_id, root, path, original_name, source,
                 reason, state, created_at)
                 VALUES (42, 7, 'drop', 'j1/01.flac', '01.flac', 'upload', 'no_album_match',
                 'held', 11);",
        )
        .unwrap();
    let job_columns = "id, user_id, user_name, status, created_at, upload_name, staging_dir, error";
    let rows = |connection: &Connection| {
        (
            table_rows(
                connection,
                "drop_import_jobs",
                &format!("rowid, {job_columns}"),
            ),
            table_rows(connection, "drop_import_items", "rowid, *"),
            table_rows(connection, "acquire_held_entries", "rowid, *"),
            table_rows(
                connection,
                "acquire_held_files",
                "rowid, id, entry_id, root, path, original_name, release_mbid, \
                 release_track_mbid, recording_mbid, disc_number, track_number, track_title, \
                 file_format, duration_seconds, expected_duration_seconds, evidence_title, \
                 evidence_artist, evidence_score, source, source_task_id, reason, reason_detail, \
                 state, created_at, resolved_at",
            ),
        )
    };
    let rebuilt = [
        "drop_import_jobs",
        "acquire_held_entries",
        "acquire_held_files",
    ];
    let others = |connection: &Connection| {
        let mut rows = schema_rows(connection);
        rows.retain(|(kind, name, _, _)| {
            let rebuilt_table = kind == "table" && rebuilt.contains(&name.as_str());
            let held_trigger = kind == "trigger" && name.starts_with("download_activity_held_");
            !(rebuilt_table || held_trigger)
        });
        rows
    };
    let (before_rows, before_schema) = (rows(&connection), others(&connection));
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..7], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 141);
    assert_eq!(rows(&connection), before_rows, "every row as it was");
    assert_eq!(others(&connection), before_schema, "nothing else changes");
    assert_eq!(
        texts(&connection, "SELECT source FROM drop_import_jobs", []),
        ["upload"]
    );
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM pragma_foreign_key_check"),
        0
    );

    connection
        .execute_batch("PRAGMA foreign_keys = ON")
        .unwrap();
    let global = |connection: &Connection| {
        scalar(
            connection,
            "SELECT revision FROM download_activity_global_revision",
        )
    };
    let user = |connection: &Connection| {
        scalar(
            connection,
            "SELECT COALESCE((SELECT revision FROM download_activity_user_revisions \
             WHERE user_id = 'u1'), 0)",
        )
    };
    let (global_before, user_before) = (global(&connection), user(&connection));
    connection
        .execute_batch(
            "INSERT INTO drop_import_jobs (id, user_id, status, created_at, upload_name,
                 staging_dir, source)
                 VALUES ('j2', NULL, 'processing', 40, 'Import folder', '/import',
                 'import_folder');
             INSERT INTO drop_import_items (id, job_id, folder_name, status, updated_at)
                 VALUES (4, 'j2', 'Odds', 'needs_review', 41);
             INSERT INTO acquire_held_entries (id, user_id, origin, group_key, drop_item_id,
                 state, created_at, expires_at)
                 VALUES (8, NULL, 'import_folder', 'upload:4', 4, 'held', 42, NULL);
             INSERT INTO acquire_held_files (id, entry_id, root, path, original_name, source,
                 reason, state, created_at)
                 VALUES (43, 8, 'import', 'Odds/09.flac', 'Odds/09.flac', 'import_folder',
                 'corrupt', 'held', 43);
             UPDATE acquire_held_files SET state = 'discarded' WHERE id = 43;
             UPDATE acquire_held_entries SET state = 'resolved' WHERE id = 8;",
        )
        .expect("work of no user is written");
    assert_eq!(global(&connection), global_before + 4, "admins see it move");
    assert_eq!(user(&connection), user_before, "no user's revision moves");
    connection
        .execute_batch("UPDATE acquire_held_files SET reason = 'samples' WHERE id = 42")
        .unwrap();
    assert_eq!(
        user(&connection),
        user_before + 1,
        "an owner's revision still moves"
    );
    for refused in [
        "INSERT INTO drop_import_jobs (id, user_id, status, created_at, upload_name,
             staging_dir) VALUES ('j3', NULL, 'processing', 1, 'x', '/x')",
        "INSERT INTO acquire_held_entries (user_id, origin, group_key, state, created_at,
             expires_at) VALUES ('u1', 'upload', 'k', 'held', 1, NULL)",
        "INSERT INTO acquire_held_entries (user_id, origin, group_key, state, created_at,
             expires_at) VALUES ('u1', 'import_folder', 'k', 'held', 1, NULL)",
    ] {
        assert!(connection.execute_batch(refused).is_err(), "{refused}");
    }
}

/// 0137 makes the retired-albums index partial (only retired rows) and
/// indexes a run's album moves by track. Rows are untouched and nothing
/// else in the schema changes.
#[test]
fn scan_indexes_upgrade_and_keep_every_row() {
    let dir = ScratchDir::new("scan-indexes");
    let path = dir.join("app.db");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..2], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 136);
    connection
        .execute_batch(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_id, grouping_source, retired_into_album_id, created_at,
                 updated_at)
             VALUES ('live', 'r', 'k1', 'A', 'a', '00000000-0000-4000-8000-000000000002',
                 'automatic', NULL, 1, 1),
                ('gone', 'r', 'k2', 'B', 'b', '00000000-0000-4000-8000-000000000002',
                 'automatic', 'live', 2, 2);
             INSERT INTO library_scan_runs (id, kind, trigger, state, phase, aggregate_scope,
                 queued_at, updated_at)
             VALUES ('run', 'incremental', 'manual', 'completed', 'reconciling', '[]', 1, 1);
             INSERT INTO library_scan_album_moves VALUES ('run', 'r', 'a/01.flac', 't1', 'gone');",
        )
        .unwrap();
    let rows = |connection: &Connection| {
        texts(
            connection,
            "SELECT id || ':' || COALESCE(retired_into_album_id, '-') FROM local_albums
             UNION ALL SELECT run_id || ':' || relative_path || ':' || local_track_id || ':'
                 || previous_album_id FROM library_scan_album_moves ORDER BY 1",
            [],
        )
    };
    let changed = [
        "idx_local_albums_retired",
        "idx_library_scan_album_moves_track",
    ];
    let others = |connection: &Connection| {
        let mut rows = schema_rows(connection);
        rows.retain(|(_, name, _, _)| !changed.contains(&name.as_str()));
        rows
    };
    let (before_rows, before_schema) = (rows(&connection), others(&connection));
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..3], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 137);
    assert_eq!(rows(&connection), before_rows, "rows are untouched");
    assert_eq!(others(&connection), before_schema, "nothing else changes");
    let shape = |index: &str| {
        let partial = texts(
            &connection,
            "SELECT tbl_name || ' ' || partial FROM sqlite_master
             JOIN pragma_index_list(tbl_name) ON pragma_index_list.name = sqlite_master.name
             WHERE sqlite_master.name = ?1",
            [index],
        );
        let columns = texts(
            &connection,
            "SELECT name FROM pragma_index_info(?1) ORDER BY seqno",
            [index],
        );
        (partial, columns)
    };
    assert_eq!(
        shape("idx_local_albums_retired"),
        (
            vec!["local_albums 1".to_owned()],
            vec!["retired_into_album_id".to_owned()]
        )
    );
    assert_eq!(
        texts(
            &connection,
            "SELECT id FROM local_albums INDEXED BY idx_local_albums_retired
             WHERE retired_into_album_id = 'live'",
            []
        ),
        ["gone"],
        "the partial index holds the retired rows"
    );
    assert_eq!(
        shape("idx_library_scan_album_moves_track"),
        (
            vec!["library_scan_album_moves 0".to_owned()],
            vec!["run_id".to_owned(), "local_track_id".to_owned()]
        )
    );
}

/// 0138 indexes favourites and their names by item, indexes the blocklist
/// by release group, drops the favourites index the primary key repeats
/// and drops the YouTube link's stored track count. Every row keeps its
/// other values and nothing else in the schema changes.
#[test]
fn lookup_indexes_upgrade_and_keep_every_row() {
    let dir = ScratchDir::new("lookup-indexes");
    let path = dir.join("app.db");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..3], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 137);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'U', 1);
             INSERT INTO catalog_user_favorites VALUES ('u1', 'track', 't1', 5);
             INSERT INTO catalog_user_favorite_names VALUES ('u1', 'track', 't1', 'One');
             INSERT INTO download_quarantine (source, identity, release_group_mbid, reason,
                 quarantined_at) VALUES ('soulseek', 'peer/a', 'rg1', 'corrupt', 7);
             INSERT INTO catalog_youtube_links (album_id, video_id, album_name, artist_name,
                 embed_url, cover_url, created_at, is_manual, track_count)
             VALUES ('rg1', 'v1', 'A', 'B', 'https://e/a', NULL, 9, 1, 4);",
        )
        .unwrap();
    let rows = |connection: &Connection| {
        texts(
            connection,
            "SELECT user_id || ':' || item_kind || ':' || item_id || ':' || created_at
                 FROM catalog_user_favorites
             UNION ALL SELECT user_id || ':' || item_id || ':' || display_name
                 FROM catalog_user_favorite_names
             UNION ALL SELECT id || ':' || source || ':' || identity || ':'
                 || release_group_mbid || ':' || reason || ':' || quarantined_at
                 FROM download_quarantine
             UNION ALL SELECT album_id || ':' || video_id || ':' || album_name || ':'
                 || artist_name || ':' || embed_url || ':' || COALESCE(cover_url, '-') || ':'
                 || created_at || ':' || is_manual FROM catalog_youtube_links
             ORDER BY 1",
            [],
        )
    };
    let changed = [
        "idx_catalog_user_favorites_item",
        "idx_catalog_user_favorite_names_item",
        "idx_catalog_user_favorites_user_kind",
        "idx_download_quarantine_release_group",
        "catalog_youtube_links",
    ];
    let others = |connection: &Connection| {
        let mut rows = schema_rows(connection);
        rows.retain(|(_, name, _, _)| !changed.contains(&name.as_str()));
        rows
    };
    let link_columns = |connection: &Connection| {
        texts(
            connection,
            "SELECT name FROM pragma_table_info('catalog_youtube_links') ORDER BY cid",
            [],
        )
    };
    let (before_rows, before_schema, mut columns) = (
        rows(&connection),
        others(&connection),
        link_columns(&connection),
    );
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..4], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 138);
    assert_eq!(rows(&connection), before_rows, "rows are untouched");
    assert_eq!(others(&connection), before_schema, "nothing else changes");
    columns.retain(|name| name != "track_count");
    assert_eq!(
        link_columns(&connection),
        columns,
        "only the track count goes"
    );
    let index_columns = |index: &str| {
        texts(
            &connection,
            "SELECT name FROM pragma_index_info(?1) ORDER BY seqno",
            [index],
        )
    };
    assert_eq!(
        index_columns("idx_catalog_user_favorites_item"),
        ["item_kind", "item_id"]
    );
    assert_eq!(
        index_columns("idx_catalog_user_favorite_names_item"),
        ["item_kind", "item_id"]
    );
    assert_eq!(
        index_columns("idx_download_quarantine_release_group"),
        ["release_group_mbid"]
    );
    assert!(
        index_columns("idx_catalog_user_favorites_user_kind").is_empty(),
        "the repeated index is gone"
    );
}

/// 0139 adds an album's listing revision, at 0 on every carried row, and
/// moves it whenever the album is renamed or gains or loses a listed track:
/// a track added, deleted, moved to another album, or listed or unlisted.
/// A write that changes no listing moves nothing, the row revision never
/// moves, and the upgrade itself leaves every row as it was.
#[test]
fn album_listing_revision_upgrade_moves_on_listing_changes() {
    let dir = ScratchDir::new("album-listing-revision");
    let path = dir.join("app.db");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..4], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 138);
    connection
        .execute_batch(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_id, grouping_source, created_at, updated_at, row_revision)
             VALUES ('a', 'r', 'k1', 'A', 'a', '00000000-0000-4000-8000-000000000002',
                 'automatic', 1, 1, 4),
                ('b', 'r', 'k2', 'B', 'b', '00000000-0000-4000-8000-000000000002',
                 'automatic', 1, 1, 7);",
        )
        .unwrap();
    let track = |connection: &Connection, id: &str, album: &str, availability: &str| {
        connection
            .execute(
                "INSERT INTO local_tracks (id, local_album_id, root_id, file_path,
                     relative_path, path_hash, file_size_bytes, file_mtime_ns,
                     stat_revision, title, title_folded, album_title, album_title_folded,
                     file_format, ingest_source, imported_at, membership_source,
                     availability)
                 VALUES (?1, ?2, 'r', '/m/' || ?1, ?1, ?1, 1, 1, 's', 'T', 't', 'A', 'a',
                     'flac', 'scan', 1, 'automatic', ?3)",
                [id, album, availability],
            )
            .unwrap();
    };
    track(&connection, "t1", "a", "indexed");
    let albums = |connection: &Connection| {
        texts(
            connection,
            "SELECT id || ':' || row_revision || ':' || title FROM local_albums ORDER BY id",
            [],
        )
    };
    let tracks = |connection: &Connection| {
        texts(
            connection,
            "SELECT id || ':' || local_album_id || ':' || availability || ':' || row_revision
             FROM local_tracks ORDER BY id",
            [],
        )
    };
    let (before_albums, before_tracks) = (albums(&connection), tracks(&connection));
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..5], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 139);
    assert_eq!(albums(&connection), before_albums, "rows are untouched");
    assert_eq!(tracks(&connection), before_tracks, "rows are untouched");
    let revisions = |connection: &Connection| {
        texts(
            connection,
            "SELECT id || ':' || row_revision || ':' || listing_revision
             FROM local_albums ORDER BY id",
            [],
        )
    };
    assert_eq!(revisions(&connection), ["a:4:0", "b:7:0"], "added at 0");

    let after = |connection: &Connection, case: &str, write: &str, expected: [&str; 2]| {
        connection.execute_batch(write).unwrap();
        assert_eq!(revisions(connection), expected, "{case}");
    };
    track(&connection, "t2", "a", "indexed");
    assert_eq!(
        revisions(&connection),
        ["a:4:1", "b:7:0"],
        "a listed track joins"
    );
    track(&connection, "t3", "b", "missing");
    assert_eq!(
        revisions(&connection),
        ["a:4:1", "b:7:0"],
        "an unlisted row lists nothing"
    );
    after(
        &connection,
        "the same values list nothing new",
        "UPDATE local_tracks SET local_album_id = 'a', availability = 'indexed', title = 'U'
         WHERE id = 't1';
         UPDATE local_albums SET title = 'A', album_artist_name = NULL, year = 1999
         WHERE id = 'a'",
        ["a:4:1", "b:7:0"],
    );
    after(
        &connection,
        "renamed",
        "UPDATE local_albums SET title = 'A2' WHERE id = 'a'",
        ["a:4:2", "b:7:0"],
    );
    after(
        &connection,
        "a new album artist name",
        "UPDATE local_albums SET album_artist_name = 'X' WHERE id = 'b'",
        ["a:4:2", "b:7:1"],
    );
    after(
        &connection,
        "a listed track moves",
        "UPDATE local_tracks SET local_album_id = 'b' WHERE id = 't2'",
        ["a:4:3", "b:7:2"],
    );
    after(
        &connection,
        "an unlisted track moves",
        "UPDATE local_tracks SET local_album_id = 'a' WHERE id = 't3'",
        ["a:4:3", "b:7:2"],
    );
    after(
        &connection,
        "unlisted between two states",
        "UPDATE local_tracks SET availability = 'excluded' WHERE id = 't3'",
        ["a:4:3", "b:7:2"],
    );
    after(
        &connection,
        "listed again",
        "UPDATE local_tracks SET availability = 'indexed' WHERE id = 't3'",
        ["a:4:4", "b:7:2"],
    );
    after(
        &connection,
        "unlisted",
        "UPDATE local_tracks SET availability = 'missing' WHERE id = 't1'",
        ["a:4:5", "b:7:2"],
    );
    after(
        &connection,
        "an unlisted row deleted",
        "DELETE FROM local_tracks WHERE id = 't1'",
        ["a:4:5", "b:7:2"],
    );
    after(
        &connection,
        "a listed row deleted",
        "DELETE FROM local_tracks WHERE id = 't2'",
        ["a:4:5", "b:7:3"],
    );
}

/// 0142 gives each managed file's record the release and release track
/// it was written from, NULL on carried rows, which keep their revisions.
/// Nothing else in the schema changes.
#[test]
fn management_applied_release_upgrade_keeps_every_row() {
    let dir = ScratchDir::new("management-applied-release");
    let path = dir.join("app.db");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..7], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 141);
    connection
        .execute_batch(
            // The row alone, without the track it belongs to.
            "PRAGMA foreign_keys = OFF;
             INSERT INTO library_track_management_identity (local_track_id,
                 applied_album_identity_revision, applied_track_identity_revision)
             VALUES ('t1', 3, 5);",
        )
        .unwrap();
    let table = "library_track_management_identity";
    let others = |connection: &Connection| {
        let mut rows = schema_rows(connection);
        rows.retain(|(_, name, _, _)| name != table);
        rows
    };
    let before_schema = others(&connection);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..8], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 142);
    assert_eq!(
        texts(
            &connection,
            "SELECT rowid || ':' || local_track_id || ':' || applied_album_identity_revision
                 || ':' || applied_track_identity_revision || ':'
                 || COALESCE(applied_release_mbid, '-') || ':'
                 || COALESCE(applied_release_track_mbid, '-')
             FROM library_track_management_identity",
            [],
        ),
        ["1:t1:3:5:-:-"],
        "the row is kept, with no release yet"
    );
    assert_eq!(others(&connection), before_schema, "nothing else changes");
}

/// 0143 adds each person's appearance and their custom CSS saves, empty,
/// both going with their account. Every carried row stays and nothing else
/// in the schema changes.
#[test]
fn appearance_upgrade_keeps_every_row() {
    let dir = ScratchDir::new("appearance");
    let path = dir.join("app.db");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..8], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 142);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'U', 1);
             INSERT INTO app_section_prefs (user_id, page, section_key, enabled, updated_at)
             VALUES ('u1', 'home', 'recent', 0, 2);",
        )
        .unwrap();
    let added = ["app_user_appearances", "app_custom_css_saves"];
    let others = |connection: &Connection| {
        let mut rows = schema_rows(connection);
        rows.retain(|(_, _, table, _)| !added.contains(&table.as_str()));
        rows
    };
    let carried = |connection: &Connection| {
        texts(
            connection,
            "SELECT user_id || ':' || page || ':' || section_key FROM app_section_prefs",
            [],
        )
    };
    let (before_schema, before_rows) = (others(&connection), carried(&connection));
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..9], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 143);
    assert_eq!(others(&connection), before_schema, "nothing else changes");
    assert_eq!(carried(&connection), before_rows, "carried rows stay");
    let count = |connection: &Connection, table: &str| {
        scalar(connection, &format!("SELECT COUNT(*) FROM {table}"))
    };
    for table in added {
        assert_eq!(count(&connection, table), 0, "{table} starts empty");
    }
    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             INSERT INTO app_user_appearances (user_id, theme, updated_at) VALUES ('u1', 'dark', 3);
             INSERT INTO app_custom_css_saves (user_id, css, saved_at) VALUES ('u1', 'a {}', 3);
             DELETE FROM auth_users WHERE id = 'u1';",
        )
        .unwrap();
    for table in added {
        assert_eq!(
            count(&connection, table),
            0,
            "{table} goes with the account"
        );
    }
}

/// 0144 moves cover paths carried from v2 onto v3's routes in the four
/// tables that keep one: both v2 spellings of a cover path and the media
/// server image paths move, behind a base path too, another v2 path
/// becomes no cover, and v3 paths, full addresses and empty values stay.
/// Nothing else in the schema changes.
#[test]
fn v3_cover_paths_upgrade_moves_v2_covers() {
    let dir = ScratchDir::new("v3-cover-paths");
    let path = dir.join("app.db");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..9], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 143);
    let covers = [
        ("a", Some("/api/v1/covers/release-group/rg-1?size=250")),
        ("b", Some("/api/covers/release/r-1")),
        ("c", Some("/music/api/v1/jellyfin/image/item-1")),
        ("d", Some("/api/v1/navidrome/cover/al-1")),
        ("e", Some("/api/v1/plex/thumb/101")),
        ("f", Some("/api/v1/library/albums/x/artwork/cached")),
        ("g", Some("/api/v3/covers/artist/ar-1")),
        ("h", Some("https://i.ytimg.com/vi/x/hqdefault.jpg")),
        ("i", None),
    ];
    for (key, cover) in covers {
        connection
            .execute_batch(&format!(
                "PRAGMA foreign_keys = OFF;
                 INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name,
                     artist_name, album_name, cover_url, source_type, created_at)
                 VALUES ('{key}', 'p1', unicode('{key}'), 'T', 'A', 'L', {cover}, 'local', 1);
                 INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id,
                     artist_name, album_title, cover_url, requested_at, status)
                 VALUES ('{key}', '{key}', 'A', 'L', {cover}, 1, 'imported');
                 INSERT INTO wanted_watches (release_group_mbid_lower, release_group_mbid,
                     user_id, artist_name, album_title, cover_url, kind, created_at,
                     next_check_at)
                 VALUES ('{key}', '{key}', 'u1', 'A', 'L', {cover}, 'missing', 1, 1);
                 INSERT INTO catalog_youtube_links (album_id, album_name, artist_name,
                     cover_url, created_at)
                 VALUES ('{key}', 'L', 'A', {cover}, 1);",
                cover = cover.map_or("NULL".to_owned(), |cover| format!("'{cover}'")),
            ))
            .unwrap();
    }
    let before_schema = schema_rows(&connection);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..10], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 144);
    assert_eq!(
        schema_rows(&connection),
        before_schema,
        "nothing else changes"
    );
    for (table, key) in [
        ("catalog_playlist_tracks", "id"),
        ("request_history", "musicbrainz_id_lower"),
        ("wanted_watches", "release_group_mbid_lower"),
        ("catalog_youtube_links", "album_id"),
    ] {
        assert_eq!(
            texts(
                &connection,
                &format!(
                    "SELECT {key} || ':' || COALESCE(cover_url, '-') FROM {table} ORDER BY {key}"
                ),
                [],
            ),
            [
                "a:/api/v3/covers/release-group/rg-1?size=250",
                "b:/api/v3/covers/release/r-1",
                "c:/api/v3/remotes/jellyfin/images/item-1",
                "d:/api/v3/remotes/navidrome/images/al-1",
                "e:/api/v3/remotes/plex/images/101",
                "f:-",
                "g:/api/v3/covers/artist/ar-1",
                "h:https://i.ytimg.com/vi/x/hqdefault.jpg",
                "i:-",
            ],
            "{table}"
        );
    }
}

/// 0145 adds the table of marked recycle bin paths, empty, and changes
/// nothing else: a bin used before the upgrade is marked on its next use.
#[test]
fn recycle_bin_marks_upgrade_adds_an_empty_table() {
    let dir = ScratchDir::new("recycle-bin-marks");
    let path = dir.join("app.db");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..10], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 144);
    let before_schema = schema_rows(&connection);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..11], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 145);
    let mut after = schema_rows(&connection);
    after.retain(|(_, _, table, _)| table != "library_recycle_bin_marks");
    assert_eq!(after, before_schema, "nothing else changes");
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM library_recycle_bin_marks"
        ),
        0
    );
    connection
        .execute_batch("INSERT INTO library_recycle_bin_marks (path, marked_at) VALUES ('/bin', 1)")
        .unwrap();
    assert!(
        connection
            .execute_batch(
                "INSERT INTO library_recycle_bin_marks (path, marked_at) VALUES ('/x', 'soon')"
            )
            .is_err(),
        "the table is strict"
    );
}

/// 0149 adds the table of playlist members, empty, and changes nothing
/// else: every playlist stays as shared as it was.
#[test]
fn playlist_members_upgrade_adds_an_empty_table() {
    let dir = ScratchDir::new("playlist-members");
    let path = dir.join("app.db");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..14], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 148);
    let before_schema = schema_rows(&connection);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..15], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 149);
    let mut after = schema_rows(&connection);
    after.retain(|(_, _, table, _)| table != "catalog_playlist_members");
    assert_eq!(after, before_schema, "nothing else changes");
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM catalog_playlist_members"),
        0
    );
}

/// 0150 stores library entries under the web player's source name: the
/// names Subsonic and Jellyfin apps and v2 wrote become `local`, in the
/// source and in the list of sources, each name kept once in its first
/// place. Other entries and the schema stay as they were.
#[test]
fn playlist_local_source_upgrade_renames_old_local_names() {
    let dir = ScratchDir::new("playlist-local-source");
    let path = dir.join("app.db");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..15], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 149);
    let entries = [
        (
            "a",
            "droppedneedle-local",
            Some(r#"["droppedneedle-local"]"#),
        ),
        ("b", "howler", Some(r#"["howler","local","youtube"]"#)),
        (
            "c",
            "youtube",
            Some(r#"["youtube","droppedneedle-local","howler"]"#),
        ),
        ("d", "local", None),
        ("e", "plex", Some(r#"["plex"]"#)),
    ];
    for (key, source, sources) in entries {
        connection
            .execute_batch(&format!(
                "PRAGMA foreign_keys = OFF;
                 INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name,
                     artist_name, album_name, source_type, available_sources, created_at)
                 VALUES ('{key}', 'p1', unicode('{key}'), 'T', 'A', 'L', '{source}', {sources}, 1);",
                sources = sources.map_or("NULL".to_owned(), |list| format!("'{list}'")),
            ))
            .unwrap();
    }
    let before_schema = schema_rows(&connection);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..16], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 150);
    assert_eq!(
        schema_rows(&connection),
        before_schema,
        "nothing else changes"
    );
    assert_eq!(
        texts(
            &connection,
            "SELECT id || ' ' || source_type || ' ' || COALESCE(available_sources, '-') \
             FROM catalog_playlist_tracks ORDER BY id",
            [],
        ),
        [
            r#"a local ["local"]"#,
            r#"b local ["local","youtube"]"#,
            r#"c youtube ["youtube","local"]"#,
            "d local -",
            r#"e plex ["plex"]"#,
        ]
    );
}

/// 0151 records whose display name its person chose. Only an account that
/// signs in with its password alone, whose display name is not its login
/// name in any case, counts as having chosen it; a name a sign-in service
/// gave, or a login name, does not. Nothing else changes, and the flag is
/// 0 or 1.
#[test]
fn display_name_chosen_upgrade_marks_only_typed_names() {
    let dir = ScratchDir::new("display-name-chosen");
    let path = dir.join("app.db");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..16], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 150);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, role, created_at, username, \
                 username_display) VALUES \
                 ('ana', 'Ana Lima', 'user', 1, 'ana', 'ana'), \
                 ('tim', 'Tim', 'user', 1, 'tim', 'tim'), \
                 ('mum', 'Mum Smith', 'user', 1, 'mum-smith', 'mum-smith'), \
                 ('jo', 'Jo Bloggs', 'user', 1, 'jo', 'jo'), \
                 ('sso', 'Single Sign', 'user', 1, NULL, NULL); \
             INSERT INTO auth_providers (id, user_id, provider, provider_uid, created_at) VALUES \
                 ('p1', 'ana', 'local', 'ana', 1), ('p2', 'tim', 'local', 'tim', 1), \
                 ('p3', 'mum', 'jellyfin', 'jf-1', 1), ('p4', 'jo', 'local', 'jo', 1), \
                 ('p5', 'jo', 'plex', 'plex-1', 1), ('p6', 'sso', 'oidc', 'sub-1', 1);",
        )
        .unwrap();
    let mut before_schema = schema_rows(&connection);
    before_schema.retain(|(_, name, _, _)| name != "auth_users");
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..17], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 151);
    let mut after = schema_rows(&connection);
    after.retain(|(_, name, _, _)| name != "auth_users");
    assert_eq!(after, before_schema, "nothing else changes");
    assert_eq!(
        texts(
            &connection,
            "SELECT id FROM auth_users WHERE display_name_chosen = 1 ORDER BY id",
            [],
        ),
        ["ana"]
    );
    assert!(
        connection
            .execute_batch("UPDATE auth_users SET display_name_chosen = 2 WHERE id = 'tim'")
            .is_err(),
        "the flag is 0 or 1"
    );
}

/// 0152 adds only an index over the playlist entries with no source yet,
/// and a read of those entries goes through it rather than every entry.
#[test]
fn playlist_unlinked_entries_upgrade_adds_one_index() {
    let dir = ScratchDir::new("playlist-unlinked-entries");
    let path = dir.join("app.db");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..17], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 151);
    let before = schema_rows(&connection);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..18], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 152);
    let mut after = schema_rows(&connection);
    after.retain(|row| !before.contains(row));
    assert_eq!(
        after
            .iter()
            .map(|(kind, name, table, _)| (kind.as_str(), name.as_str(), table.as_str()))
            .collect::<Vec<_>>(),
        [(
            "index",
            "idx_catalog_playlist_tracks_unlinked",
            "catalog_playlist_tracks"
        )]
    );
    let plan = connection
        .prepare(
            "EXPLAIN QUERY PLAN SELECT id FROM catalog_playlist_tracks \
             WHERE source_type = '' AND library_file_id IS NULL AND album_id IS NOT NULL",
        )
        .unwrap()
        .query_map([], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
        .join(" ");
    assert!(
        plan.contains("idx_catalog_playlist_tracks_unlinked"),
        "{plan}"
    );
}

/// 0153 adds only the ISRC column to the edition tags, and a row stored
/// before it reads NULL there: unread, so the scan can tell it from a file
/// read with none.
#[test]
fn local_track_isrcs_upgrade_adds_one_unread_column() {
    let dir = ScratchDir::new("local-track-isrcs");
    let path = dir.join("app.db");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..18], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 152);
    connection
        .execute_batch(
            "PRAGMA foreign_keys = OFF; \
             INSERT INTO local_track_edition_tags (local_track_id, media, total_tracks) \
                 VALUES ('t', 'CD', 12);",
        )
        .unwrap();
    let mut before = schema_rows(&connection);
    before.retain(|(_, name, _, _)| name != "local_track_edition_tags");
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..19], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 153);
    let mut after = schema_rows(&connection);
    after.retain(|(_, name, _, _)| name != "local_track_edition_tags");
    assert_eq!(after, before, "nothing else changes");
    assert_eq!(
        texts(
            &connection,
            "SELECT media || ' ' || total_tracks || ' ' || COALESCE(isrcs, 'unread') \
             FROM local_track_edition_tags",
            [],
        ),
        ["CD 12 unread"]
    );
}

/// 0154 adds `library_scan_confirmed_scopes` and nullable missing/indexed
/// counts on `library_scan_failures` and `library_scan_held_scopes`. Existing
/// failure and held-scope rows survive with NULL counts, and the new table's
/// foreign keys cascade on run delete and set null on user delete.
#[test]
fn confirmed_scopes_upgrade_preserves_existing_holds_and_failures() {
    let dir = ScratchDir::new("scan-confirmed-scopes");
    let path = dir.join("app.db");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..19], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 153);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'Admin', 1);
             INSERT INTO library_scan_runs (id, kind, trigger, state, phase, aggregate_scope,
                 queued_at, updated_at)
             VALUES ('r1', 'incremental', 'manual', 'completed', 'reconciling', 'all', 10, 20);
             INSERT INTO library_scan_failures (run_id, root_id, relative_path, failure_code,
                 failure_detail, phase, recorded_at)
             VALUES ('r1', 'root-1', '.', 'MASS_MISSING_GUARD', 'gone', 'discovering', 15);
             INSERT INTO library_scan_held_scopes (root_id, relative_path, held_at)
             VALUES ('root-1', '.', 10);",
        )
        .unwrap();
    let mut before = schema_rows(&connection);
    before.retain(|(_, name, _, _)| {
        !matches!(
            name.as_str(),
            "library_scan_failures" | "library_scan_held_scopes"
        )
    });
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..20], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 154);
    let mut after = schema_rows(&connection);
    after.retain(|(_, name, table, _)| {
        !matches!(
            name.as_str(),
            "library_scan_failures"
                | "library_scan_held_scopes"
                | "library_scan_confirmed_scopes"
                | "idx_scan_confirmed_scopes_user"
        ) && table != "library_scan_confirmed_scopes"
    });
    assert_eq!(after, before, "nothing else changes");

    assert_eq!(
        texts(
            &connection,
            "SELECT root_id || ':' || relative_path || ':' \
             || COALESCE(CAST(missing_count AS TEXT), 'null') || ':' \
             || COALESCE(CAST(indexed_count AS TEXT), 'null') \
             FROM library_scan_held_scopes",
            [],
        ),
        ["root-1:.:null:null"]
    );
    assert_eq!(
        texts(
            &connection,
            "SELECT run_id || ':' || root_id || ':' || relative_path || ':' \
             || COALESCE(CAST(missing_count AS TEXT), 'null') || ':' \
             || COALESCE(CAST(indexed_count AS TEXT), 'null') \
             FROM library_scan_failures",
            [],
        ),
        ["r1:root-1:.:null:null"]
    );

    connection
        .execute_batch("PRAGMA foreign_keys = ON")
        .unwrap();
    connection
        .execute_batch(
            "INSERT INTO library_scan_confirmed_scopes
                 (run_id, root_id, relative_path, confirmed_by_user_id, confirmed_at)
             VALUES ('r1', 'root-1', '.', 'u1', 30);
             DELETE FROM auth_users WHERE id = 'u1';",
        )
        .unwrap();
    assert_eq!(
        texts(
            &connection,
            "SELECT COALESCE(confirmed_by_user_id, 'null') FROM library_scan_confirmed_scopes",
            [],
        ),
        ["null"],
        "deleting the confirming user sets confirmed_by_user_id to NULL"
    );
    connection
        .execute("DELETE FROM library_scan_runs WHERE id = 'r1'", [])
        .unwrap();
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM library_scan_confirmed_scopes"
        ),
        0,
        "deleting the run cascades its confirmed scopes"
    );
}

/// 0155 adds `library_loudness_measurements`, empty, and changes nothing
/// else. A row goes with its track, and the table refuses a measured row
/// without its numbers and an unmeasurable one with them.
#[test]
fn loudness_measurements_upgrade_adds_one_empty_table() {
    let dir = ScratchDir::new("loudness-measurements");
    let path = dir.join("app.db");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..20], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 154);
    let before = schema_rows(&connection);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..21], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 155);
    let mut after = schema_rows(&connection);
    after.retain(|row| !before.contains(row));
    assert_eq!(
        after
            .iter()
            .map(|(kind, name, table, _)| (kind.as_str(), name.as_str(), table.as_str()))
            .collect::<Vec<_>>(),
        [
            (
                "index",
                "sqlite_autoindex_library_loudness_measurements_1",
                "library_loudness_measurements"
            ),
            (
                "table",
                "library_loudness_measurements",
                "library_loudness_measurements"
            ),
        ]
    );
    assert!(
        after[1]
            .3
            .as_deref()
            .is_some_and(|sql| sql.ends_with("STRICT")),
        "{:?}",
        after[1].3
    );
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM library_loudness_measurements"
        ),
        0
    );

    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_id, grouping_source, created_at, updated_at)
             VALUES ('a', 'r', 'k', 'A', 'a', '00000000-0000-4000-8000-000000000002',
                 'automatic', 1, 1);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path,
                 relative_path, path_hash, file_size_bytes, file_mtime_ns,
                 stat_revision, title, title_folded, album_title, album_title_folded,
                 file_format, ingest_source, imported_at, membership_source)
             VALUES ('t', 'a', 'r', '/m/t', 't', 't', 1, 1, '1:1', 'T', 't', 'A', 'a',
                 'flac', 'scan', 1, 'automatic');
             INSERT INTO library_loudness_measurements
                 (local_track_id, stat_revision, outcome, peak, blocks, measured_at)
             VALUES ('t', '1:1', 'measured', 0.5, x'01', 1);",
        )
        .unwrap();
    for refused in [
        "INSERT INTO library_loudness_measurements \
         (local_track_id, stat_revision, outcome, peak, blocks, measured_at) \
         VALUES ('t', '1:1', 'measured', NULL, x'01', 1)",
        "INSERT INTO library_loudness_measurements \
         (local_track_id, stat_revision, outcome, peak, blocks, measured_at) \
         VALUES ('t', '1:1', 'unmeasurable', 0.5, NULL, 1)",
    ] {
        connection
            .execute("DELETE FROM library_loudness_measurements", [])
            .unwrap();
        assert!(connection.execute(refused, []).is_err(), "{refused}");
    }
    connection
        .execute_batch(
            "INSERT INTO library_loudness_measurements
                 (local_track_id, stat_revision, outcome, peak, blocks, measured_at)
             VALUES ('t', '1:1', 'unmeasurable', NULL, NULL, 1);
             DELETE FROM local_tracks WHERE id = 't';",
        )
        .unwrap();
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM library_loudness_measurements"
        ),
        0,
        "deleting the track deletes its row"
    );
}

/// 0156 lets an attempt be stored under the source `deezer`. The attempts
/// table is rebuilt: every row keeps its id and rowid, the old orphan of
/// its child stays the only one, the child's key still names it, nothing
/// else in the schema changes, and the triggers still move the revisions.
#[test]
fn download_attempts_deezer_upgrade_keeps_every_row() {
    let dir = ScratchDir::new("download-attempts-deezer");
    let path = dir.join("app.db");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..21], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 155);
    connection
        .execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'U', 1);
             INSERT INTO download_tasks (id, user_id, release_group_mbid, artist_name,
                 album_title, created_at, updated_at)
                 VALUES ('t1', 'u1', 'rg-1', 'Band', 'LP', 1, 1);
             INSERT INTO download_attempts (rowid, id, task_id, source, candidate_index,
                 job_name, handle_json, state, created_at, updated_at, row_revision)
                 VALUES (7, 'a1', 't1', 'soulseek', 0, 'peer/LP', '{}', 'complete', 2, 3, 4),
                        (9, 'a2', 't1', 'plugin:toy', 1, '', '{}', 'acquiring', 5, 6, 1),
                        (11, 'a3', 't1', 'usenet', 2, 'nzb-1', '{}', 'preserved', 7, 8, 2);
             INSERT INTO download_import_decisions (id, task_id, attempt_id, outcome,
                 decided_at)
                 VALUES (1, 't1', 'a1', 'imported', 9),
                        (2, 't1', 'gone', 'rejected', 10);",
        )
        .unwrap();
    let rows = |connection: &Connection| {
        (
            table_rows(connection, "download_attempts", "rowid, *"),
            table_rows(connection, "download_import_decisions", "rowid, *"),
        )
    };
    let others = |connection: &Connection| {
        let mut rows = schema_rows(connection);
        rows.retain(|(kind, name, _, _)| !(kind == "table" && name == "download_attempts"));
        rows
    };
    let orphans = |connection: &Connection| {
        texts(
            connection,
            "SELECT \"table\" || ':' || \"rowid\" || ':' || parent FROM pragma_foreign_key_check",
            [],
        )
    };
    let table = |connection: &Connection| {
        texts(
            connection,
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'download_attempts'",
            [],
        )
    };
    let (before_rows, before_schema) = (rows(&connection), others(&connection));
    let before_table = table(&connection);
    assert_eq!(
        orphans(&connection),
        ["download_import_decisions:2:download_attempts"]
    );
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..22], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 156);
    assert_eq!(rows(&connection), before_rows, "every row as it was");
    assert_eq!(others(&connection), before_schema, "nothing else changes");
    assert_eq!(
        orphans(&connection),
        ["download_import_decisions:2:download_attempts"],
        "the old orphan stays the only one"
    );
    let child = texts(
        &connection,
        "SELECT sql FROM sqlite_master WHERE name = 'download_import_decisions'",
        [],
    );
    assert!(
        child[0].contains("attempt_id TEXT REFERENCES download_attempts(id) ON DELETE SET NULL"),
        "the child still names the table: {child:?}"
    );
    assert_eq!(
        table(&connection),
        before_table
            .iter()
            .map(|sql| sql.replace(
                "source IN ('soulseek','usenet')",
                "source IN ('soulseek','usenet','deezer')"
            ))
            .collect::<Vec<_>>(),
        "the table is as it was but for the source check"
    );

    connection
        .execute_batch("PRAGMA foreign_keys = ON")
        .unwrap();
    let revisions = |connection: &Connection| {
        (
            scalar(
                connection,
                "SELECT revision FROM download_activity_global_revision",
            ),
            scalar(
                connection,
                "SELECT COALESCE((SELECT revision FROM download_activity_user_revisions \
                 WHERE user_id = 'u1'), 0)",
            ),
        )
    };
    let (global, user) = revisions(&connection);
    connection
        .execute_batch(
            "INSERT INTO download_attempts (id, task_id, source, candidate_index, job_name,
                 handle_json, state, created_at, updated_at)
                 VALUES ('a4', 't1', 'deezer', 3, 'album_302127_9', '{}', 'acquiring', 12, 12);",
        )
        .expect("a Deezer attempt is stored");
    assert_eq!(revisions(&connection), (global + 1, user + 1), "insert");
    connection
        .execute_batch("UPDATE download_attempts SET state = 'in_use' WHERE id = 'a4'")
        .unwrap();
    assert_eq!(revisions(&connection), (global + 2, user + 2), "state");
    connection
        .execute_batch("DELETE FROM download_attempts WHERE id = 'a4'")
        .unwrap();
    assert_eq!(revisions(&connection), (global + 3, user + 3), "delete");
    let refused = connection
        .execute_batch(
            "INSERT INTO download_attempts (id, task_id, source, candidate_index,
                 handle_json, state, created_at, updated_at)
                 VALUES ('a5', 't1', 'soulseek2', 4, '{}', 'acquiring', 13, 13);",
        )
        .expect_err("an unknown source is refused");
    assert!(
        refused.to_string().contains("CHECK constraint failed"),
        "{refused}"
    );
    connection
        .execute_batch("DELETE FROM download_attempts WHERE id = 'a1'")
        .unwrap();
    assert_eq!(
        texts(
            &connection,
            "SELECT COALESCE(attempt_id, '-') FROM download_import_decisions ORDER BY id",
            [],
        ),
        ["-", "gone"],
        "the child's key still acts on the table"
    );
}

/// 0157 adds `media_playback_events`, empty, with its index on the person
/// and the end time, and changes nothing else. An event goes with its
/// account, names its library track with no key (a track's removal never
/// waits on it), and the table refuses a value outside each list and a
/// time it cannot hold.
#[test]
fn playback_events_upgrade_adds_one_empty_table() {
    let dir = ScratchDir::new("playback-events");
    let path = dir.join("app.db");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..22], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 156);
    let before = schema_rows(&connection);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..23], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 157);
    let after = schema_rows(&connection);
    assert!(
        before.iter().all(|row| after.contains(row)),
        "nothing else changes"
    );
    let added: Vec<_> = after.iter().filter(|row| !before.contains(row)).collect();
    assert_eq!(
        added
            .iter()
            .map(|(kind, name, table, _)| (kind.as_str(), name.as_str(), table.as_str()))
            .collect::<Vec<_>>(),
        [
            (
                "index",
                "idx_media_playback_events_user_ended",
                "media_playback_events"
            ),
            (
                "index",
                "sqlite_autoindex_media_playback_events_1",
                "media_playback_events"
            ),
            ("table", "media_playback_events", "media_playback_events"),
        ]
    );
    assert_eq!(
        texts(
            &connection,
            "SELECT name FROM pragma_index_info('idx_media_playback_events_user_ended') \
             ORDER BY seqno",
            [],
        ),
        ["user_id", "ended_at"]
    );
    assert!(
        added[2]
            .3
            .as_deref()
            .is_some_and(|sql| sql.ends_with("STRICT")),
        "{:?}",
        added[2].3
    );
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM media_playback_events"),
        0
    );

    let insert = "INSERT INTO media_playback_events (id, user_id, local_track_id, track_name, \
         artist_name, source, client, started_at, ended_at, listened_ms, duration_ms, \
         ended_by, came_from, came_from_id, counted) VALUES ";
    connection
        .execute_batch(&format!(
            "PRAGMA foreign_keys = ON;
             INSERT INTO auth_users (id, display_name, created_at)
                 VALUES ('u1', 'U', 1), ('u2', 'V', 1);
             {insert}
                 ('e1', 'u1', 'no-such-track', 'T', 'A', 'local', 'web', 1000, 21000, 20000,
                  240000, 'skipped', 'album', 'album-1', 0),
                 ('e2', 'u2', NULL, 'T', 'A', 'plugin', 'jellyfin', 1000, 2000, 0, NULL,
                  'unknown', 'later_pile', NULL, 1);"
        ))
        .expect("events are stored");
    let good = concat!(
        "'x', 'u1', NULL, 'T', 'A', 'local', 'web', ",
        "1, 2, 0, NULL, 'finished', 'album', NULL, 0"
    );
    connection
        .execute(&format!("{insert}({good})"), [])
        .expect("the row the refusals start from is stored");
    connection
        .execute("DELETE FROM media_playback_events WHERE id = 'x'", [])
        .unwrap();
    for (column, from, to) in [
        ("source", "'local'", "'spotify'"),
        ("client", "'web'", "'app'"),
        ("ended_by", "'finished'", "'paused'"),
        ("came_from", "'album'", "'home'"),
        ("started_at", "'web', 1,", "'web', 'soon',"),
        ("listened_ms", "2, 0, NULL", "2, -1, NULL"),
        ("duration_ms", "2, 0, NULL", "2, 0, 0"),
        ("counted", "NULL, 0", "NULL, 2"),
    ] {
        let refused = good.replacen(from, to, 1);
        assert_ne!(refused, good, "{column}");
        assert!(
            connection
                .execute(&format!("{insert}({refused})"), [])
                .is_err(),
            "{column}"
        );
    }
    connection
        .execute("DELETE FROM auth_users WHERE id = 'u1'", [])
        .unwrap();
    assert_eq!(
        texts(&connection, "SELECT id FROM media_playback_events", []),
        ["e2"],
        "an account's events go with it"
    );
}

/// 0158 gives a play's account a foreign key that cascades. The plays of
/// an account deleted before it go at the upgrade, and so do the album play
/// summary rows of every account that is gone. Every other play keeps its
/// id and rowid, the old orphan stays the only one, nothing else in the
/// schema changes but the two delete triggers' guard and the account's
/// trigger (the indexes and other triggers come back as they were), and
/// the summary is what the rule works out from the plays and marks left.
/// Afterwards a play needs its account, a play or mark taken off a live
/// account still moves the summary, and deleting an account takes its
/// plays, marks and summary rows and nobody else's.
#[test]
fn play_history_upgrade_plays_go_with_the_account() {
    let dir = ScratchDir::new("play-history-user-cascade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 158)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(
        scalar(&connection, "PRAGMA user_version"),
        MIGRATIONS[at - 1].version
    );
    // Plays in milliseconds on whole seconds, as the summary keeps them.
    // `gone` is an account deleted before the upgrade, `ghost` one that
    // left only a summary row, and p7 names a track that is not there.
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at)
                 VALUES ('u1', 'One', 1), ('u2', 'Two', 1);
             INSERT INTO local_artists (id, display_name, folded_name, kind, created_at,
                 updated_at) VALUES ('a1', 'Artist', 'artist', 'group', 1, 1);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_id, grouping_source, created_at, updated_at)
                 VALUES ('al1', 'r1', 'g1', 'First', 'first', 'a1', 'automatic', 1, 1),
                        ('al2', 'r1', 'g2', 'Second', 'second', 'a1', 'automatic', 1, 1);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
                 path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                 album_title, album_title_folded, file_format, availability, ingest_source,
                 imported_at, membership_source)
                 VALUES ('t1', 'al1', 'r1', '/m/1', '1', 'h1', 1, 1, 's', 'A', 'a', 'First',
                         'first', 'flac', 'indexed', 'scan', 1, 'automatic'),
                        ('t2', 'al1', 'r1', '/m/2', '2', 'h2', 1, 1, 's', 'B', 'b', 'First',
                         'first', 'flac', 'indexed', 'scan', 1, 'automatic'),
                        ('t3', 'al2', 'r1', '/m/3', '3', 'h3', 1, 1, 's', 'C', 'c', 'Second',
                         'second', 'flac', 'indexed', 'scan', 1, 'automatic');
             INSERT INTO library_play_history (rowid, id, user_id, local_track_id,
                 local_album_id, track_name, artist_name, recording_mbid, source, played_at)
                 VALUES (10, 'p1', 'u1', 't1', 'al1', 'A', 'Artist', 'rec-1', 'web', 1000000),
                        (20, 'g1', 'gone', 't1', 'al1', 'A', 'Artist', NULL, NULL, 1500000),
                        (30, 'p2', 'u1', 't2', 'al1', 'B', 'Artist', NULL, NULL, 2000000),
                        (40, 'p3', 'u1', NULL, 'al2', 'C', 'Artist', NULL, NULL, 3000000),
                        (50, 'g2', 'gone', NULL, 'al2', 'C', 'Artist', NULL, NULL, 3500000),
                        (60, 'p4', 'u2', 't3', 'al2', 'C', 'Artist', NULL, NULL, 4000000),
                        (70, 'p5', 'u2', 't1', 'al1', 'A', 'Artist', NULL, NULL, 5000000),
                        (80, 'p6', 'u1', NULL, NULL, 'Loose', 'Someone', NULL, NULL, 6000000),
                        (90, 'g3', 'gone', NULL, NULL, 'Loose', 'Someone', NULL, NULL, 7000000);
             INSERT INTO catalog_user_play_marks (user_id, local_track_id, marked_played_at)
                 VALUES ('u1', 't3', 10000000), ('u2', 't2', 6000000);
             INSERT INTO library_user_album_plays (user_id, local_album_id, plays,
                 last_played_at, played) VALUES ('ghost', 'al1', 1, NULL, 0);
             PRAGMA foreign_keys = OFF;
             INSERT INTO library_play_history (rowid, id, user_id, local_track_id, track_name,
                 artist_name, played_at)
                 VALUES (100, 'p7', 'u1', 'missing', 'Lost', 'Someone', 8000000);",
        )
        .unwrap();
    let kept = "library_play_history WHERE user_id IN (SELECT id FROM auth_users)";
    let summary = |connection: &Connection, accounts: &str| {
        texts(
            connection,
            &format!(
                "SELECT user_id || ':' || local_album_id || ':' || plays || ':' || \
                 COALESCE(last_played_at, '-') || ':' || played \
                 FROM library_user_album_plays WHERE user_id {accounts} \
                 ORDER BY user_id, local_album_id"
            ),
            [],
        )
    };
    let guarded = [
        "trg_user_album_plays_play_delete",
        "trg_user_album_plays_mark_delete",
        "trg_user_album_plays_account_delete",
    ];
    let others = |connection: &Connection| {
        let mut rows = schema_rows(connection);
        rows.retain(|(kind, name, _, _)| {
            let rebuilt_table = kind == "table" && name == "library_play_history";
            !(rebuilt_table || guarded.contains(&name.as_str()))
        });
        rows
    };
    let triggers = |connection: &Connection| {
        guarded.map(|name| {
            texts(
                connection,
                "SELECT tbl_name || ': ' || sql FROM sqlite_master \
                 WHERE type = 'trigger' AND name = ?1",
                [name],
            )
            .join("")
        })
    };
    let orphans = |connection: &Connection| {
        texts(
            connection,
            "SELECT \"table\" || ':' || \"rowid\" || ':' || parent FROM pragma_foreign_key_check",
            [],
        )
    };
    let table = |connection: &Connection| {
        texts(
            connection,
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'library_play_history'",
            [],
        )
    };
    let before_plays = table_rows(&connection, kept, "rowid, *");
    let before_summary = summary(&connection, "IN (SELECT id FROM auth_users)");
    let (before_schema, before_table) = (others(&connection), table(&connection));
    let before_triggers = triggers(&connection);
    assert_eq!(before_plays.len(), 7);
    assert_eq!(
        summary(&connection, "NOT IN (SELECT id FROM auth_users)").len(),
        3,
        "the gone accounts' summary rows are there to remove"
    );
    assert_eq!(
        orphans(&connection),
        ["library_play_history:100:local_tracks"]
    );
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 158);
    assert_eq!(
        table_rows(&connection, "library_play_history", "rowid, *"),
        before_plays,
        "every play of an account as it was, and none of a gone one"
    );
    assert_eq!(others(&connection), before_schema, "nothing else changes");
    assert_eq!(
        orphans(&connection),
        ["library_play_history:100:local_tracks"],
        "the old orphan stays the only one"
    );
    assert_eq!(
        table(&connection),
        before_table
            .iter()
            .map(|sql| sql.replace(
                "user_id TEXT NOT NULL,",
                "user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,"
            ))
            .collect::<Vec<_>>(),
        "the table is as it was but for the account's key"
    );
    let gone_skips = "EXISTS (SELECT 1 FROM auth_users WHERE id = OLD.user_id)";
    assert_eq!(
        triggers(&connection),
        [
            before_triggers[0].replace(
                "WHEN OLD.local_track_id IS NOT NULL OR OLD.local_album_id IS NOT NULL\n",
                &format!(
                    "WHEN (OLD.local_track_id IS NOT NULL OR OLD.local_album_id IS NOT NULL)\n \
                     AND {gone_skips}\n"
                ),
            ),
            before_triggers[1].replace(
                "ON catalog_user_play_marks\nBEGIN",
                &format!("ON catalog_user_play_marks\nWHEN {gone_skips}\nBEGIN"),
            ),
            "auth_users: CREATE TRIGGER trg_user_album_plays_account_delete\n\
             AFTER DELETE ON auth_users\n\
             BEGIN\n    \
             DELETE FROM library_user_album_plays WHERE user_id = OLD.id;\n\
             END"
            .to_owned(),
        ],
        "the delete triggers skip a gone account, whose rows its own trigger removes"
    );
    assert!(before_triggers[2].is_empty());
    let all = "IS NOT NULL";
    assert_eq!(
        summary(&connection, all),
        before_summary,
        "the summary stays"
    );
    // The rule: a track's plays, else 1 for a played mark, plus plays with
    // an album and no track; the latest in whole seconds; played when
    // every indexed track has a play or a mark.
    assert_eq!(
        summary(&connection, all),
        [
            "u1:al1:2:2000000:1",
            "u1:al2:2:10000000:1",
            "u2:al1:2:6000000:1",
            "u2:al2:1:4000000:1",
        ],
        "the summary is the rule's, from what is left"
    );

    connection
        .execute_batch("PRAGMA foreign_keys = ON")
        .unwrap();
    let refused = connection
        .execute_batch(
            "INSERT INTO library_play_history (id, user_id, track_name, artist_name,
                 played_at) VALUES ('p8', 'nobody', 'A', 'Artist', 9000000)",
        )
        .expect_err("a play needs its account");
    assert!(
        refused
            .to_string()
            .contains("FOREIGN KEY constraint failed"),
        "{refused}"
    );
    connection
        .execute_batch(
            "INSERT INTO library_play_history (id, user_id, local_track_id, local_album_id,
                 track_name, artist_name, played_at)
                 VALUES ('p9', 'u2', 't2', 'al1', 'B', 'Artist', 9000000);",
        )
        .unwrap();
    assert_eq!(
        summary(&connection, "= 'u2'"),
        ["u2:al1:2:9000000:1", "u2:al2:1:4000000:1"],
        "a new play still moves the summary"
    );
    connection
        .execute_batch(
            "DELETE FROM library_play_history WHERE id = 'p2';
             DELETE FROM catalog_user_play_marks WHERE user_id = 'u1';",
        )
        .unwrap();
    assert_eq!(
        summary(&connection, "= 'u1'"),
        ["u1:al1:1:1000000:0", "u1:al2:1:3000000:0"],
        "a play or mark taken off a live account still moves the summary"
    );
    let u1_plays = table_rows(
        &connection,
        "library_play_history WHERE user_id = 'u1'",
        "rowid, *",
    );
    connection
        .execute_batch("DELETE FROM auth_users WHERE id = 'u2'")
        .unwrap();
    assert_eq!(
        table_rows(&connection, "library_play_history", "rowid, *"),
        u1_plays,
        "the account's plays go with it, and only those"
    );
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM catalog_user_play_marks WHERE user_id = 'u2'"
        ),
        0,
        "and its marks"
    );
    assert_eq!(
        summary(&connection, all),
        ["u1:al1:1:1000000:0", "u1:al2:1:3000000:0"],
        "its summary rows go too, and the rest is still the rule's"
    );
}

/// 0159 moves every hidden album into the table of what people told
/// Discover: each lands as a "no" about the album, keyed by its person and
/// lowercased release group, dated when it was hidden and lapsing a year
/// later, as before. The old table and its index go, and nothing else in
/// the schema or the rows changes. Afterwards a kind or a target outside
/// its list is refused, only "not this artist" is about an artist, and a
/// person's answers go with their account.
#[test]
fn discover_feedback_upgrade_carries_every_hidden_album() {
    let dir = ScratchDir::new("discover-feedback-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 159)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 158);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at)
                 VALUES ('u1', 'One', 1), ('u2', 'Two', 1);
             INSERT INTO catalog_ignored_releases (user_id, release_group_mbid_lower,
                 release_group_mbid, artist_mbid, release_name, artist_name, ignored_at)
                 VALUES ('u1', 'rg-a', 'RG-A', 'ar-1', 'First', 'Someone', 1000),
                        ('u1', 'rg-b', 'RG-B', '', 'Second', '', 2000),
                        ('u2', 'rg-a', 'RG-A', 'ar-1', 'First', 'Someone', 3000);
             INSERT INTO catalog_mbid_resolutions (source_mbid_lower, source_mbid,
                 release_group_mbid) VALUES ('rel-1', 'rel-1', 'rg-a');",
        )
        .unwrap();
    let others = |connection: &Connection| {
        let mut rows = schema_rows(connection);
        rows.retain(|(_, _, table, _)| {
            table != "catalog_ignored_releases" && table != "catalog_discover_feedback"
        });
        rows
    };
    let before_schema = others(&connection);
    let before_resolutions = table_rows(&connection, "catalog_mbid_resolutions", "rowid, *");
    let before_users = table_rows(&connection, "auth_users", "rowid, *");
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM catalog_ignored_releases"),
        3
    );
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 159);
    assert_eq!(
        texts(
            &connection,
            "SELECT user_id || ':' || target || ':' || target_mbid_lower || ':' || kind || ':' \
             || release_group_mbid || ':' || artist_mbid || ':' || release_name || ':' \
             || artist_name || ':' || created_at || ':' || expires_at \
             FROM catalog_discover_feedback ORDER BY user_id, target_mbid_lower",
            []
        ),
        [
            "u1:album:rg-a:no:RG-A:ar-1:First:Someone:1000:31536001000",
            "u1:album:rg-b:no:RG-B::Second::2000:31536002000",
            "u2:album:rg-a:no:RG-A:ar-1:First:Someone:3000:31536003000",
        ],
        "every hidden album arrives as a no, keyed and dated, with its year"
    );
    assert!(!table_names(&connection).contains(&"catalog_ignored_releases".to_owned()));
    assert_eq!(
        texts(
            &connection,
            "SELECT name FROM sqlite_master WHERE name LIKE '%ignored%'",
            []
        ),
        Vec::<String>::new(),
        "the old index goes with its table"
    );
    assert_eq!(others(&connection), before_schema, "nothing else changes");
    assert_eq!(
        table_rows(&connection, "catalog_mbid_resolutions", "rowid, *"),
        before_resolutions
    );
    assert_eq!(
        table_rows(&connection, "auth_users", "rowid, *"),
        before_users
    );

    connection
        .execute_batch("PRAGMA foreign_keys = ON")
        .unwrap();
    for (target, mbid, kind, user) in [
        ("album", "rg-c", "maybe", "u1"),
        ("label", "rg-c", "no", "u1"),
        ("artist", "ar-1", "no", "u1"),
        ("album", "rg-c", "not_artist", "u1"),
        ("album", "rg-c", "no", "nobody"),
    ] {
        let refused = connection.execute(
            "INSERT INTO catalog_discover_feedback (user_id, target, target_mbid_lower, kind, \
             created_at) VALUES (?1, ?2, ?3, ?4, 1)",
            [user, target, mbid, kind],
        );
        assert!(refused.is_err(), "{user} {target} {mbid} {kind}");
    }
    connection
        .execute_batch(
            "INSERT INTO catalog_discover_feedback (user_id, target, target_mbid_lower, kind,
                 created_at) VALUES ('u2', 'artist', 'ar-1', 'not_artist', 4000);
             DELETE FROM auth_users WHERE id = 'u1';",
        )
        .unwrap();
    assert_eq!(
        texts(
            &connection,
            "SELECT user_id || ':' || target_mbid_lower FROM catalog_discover_feedback \
             ORDER BY rowid",
            []
        ),
        ["u2:rg-a", "u2:ar-1"],
        "an account's answers go with it, and only those"
    );
}

/// 0160 adds the pick record, empty, and a place a request, a batch or an
/// answer was made on to each of their rows. Every requester, batch and
/// answer stored before it survives as it was, with no place; nothing else
/// in the schema changes. A place or a pick's surface outside the list is
/// refused, and a person's picks go with their account.
#[test]
fn discover_picks_upgrade_keeps_every_row_with_no_place() {
    let dir = ScratchDir::new("discover-picks-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 160)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 159);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at)
                 VALUES ('u1', 'One', 1), ('u2', 'Two', 1);
             INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, artist_name,
                 album_title, requested_at, status, user_id)
                 VALUES ('rg-a', 'RG-A', 'Someone', 'First', 1000, 'pending', 'u1');
             INSERT INTO request_history_requesters (user_id, musicbrainz_id_lower,
                 requested_at, requested_by_name)
                 VALUES ('u1', 'rg-a', 1000, 'One'), ('u2', 'rg-a', 2000, NULL);
             INSERT INTO acquire_discovery_batches (id, user_id, name, source_section,
                 created_at) VALUES ('b1', 'u1', 'Batch', 'fresh_releases', 3000);
             INSERT INTO catalog_discover_feedback (user_id, target, target_mbid_lower, kind,
                 created_at) VALUES ('u2', 'album', 'rg-b', 'no', 4000);",
        )
        .unwrap();
    let kept = [
        "request_history_requesters",
        "acquire_discovery_batches",
        "catalog_discover_feedback",
    ];
    let others = |connection: &Connection| {
        let mut rows = schema_rows(connection);
        rows.retain(|(_, _, table, _)| {
            !kept.contains(&table.as_str()) && table != "catalog_discover_picks"
        });
        rows
    };
    let before_schema = others(&connection);
    let before: Vec<Vec<String>> = kept
        .iter()
        .map(|table| table_rows(&connection, table, "rowid, *"))
        .collect();
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 160);
    for (table, rows) in kept.iter().zip(&before) {
        let after = table_rows(&connection, table, "rowid, *");
        let carried: Vec<String> = rows.iter().map(|row| format!("{row}|Null")).collect();
        assert_eq!(after, carried, "{table} keeps its rows, with no place");
        assert_eq!(
            scalar(
                &connection,
                &format!("SELECT COUNT(*) FROM {table} WHERE made_from IS NOT NULL")
            ),
            0,
            "{table}"
        );
    }
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM catalog_discover_picks"),
        0
    );
    assert_eq!(others(&connection), before_schema, "nothing else changes");

    connection
        .execute_batch("PRAGMA foreign_keys = ON")
        .unwrap();
    for refused in [
        "UPDATE request_history_requesters SET made_from = 'somewhere' WHERE user_id = 'u1'",
        "UPDATE acquire_discovery_batches SET made_from = 'Deck' WHERE id = 'b1'",
        "UPDATE catalog_discover_feedback SET made_from = '' WHERE user_id = 'u2'",
        "INSERT INTO catalog_discover_picks (user_id, release_group_mbid_lower, \
         release_group_mbid, first_surface, first_offered_at, last_offered_at, evidence) \
         VALUES ('u1', 'rg-c', 'rg-c', 'chart', 1, 1, '{}')",
        "INSERT INTO catalog_discover_picks (user_id, release_group_mbid_lower, \
         release_group_mbid, first_surface, first_offered_at, last_offered_at, evidence) \
         VALUES ('nobody', 'rg-c', 'rg-c', 'deck', 1, 1, '{}')",
    ] {
        assert!(connection.execute_batch(refused).is_err(), "{refused}");
    }
    connection
        .execute_batch(
            "UPDATE request_history_requesters SET made_from = 'passed_on' WHERE user_id = 'u1';
             INSERT INTO catalog_discover_picks (user_id, release_group_mbid_lower,
                 release_group_mbid, first_surface, first_offered_at, last_offered_at,
                 evidence, requested_from)
                 VALUES ('u1', 'rg-c', 'rg-c', 'deck', 1, 1, '{}', 'top_picks'),
                        ('u2', 'rg-c', 'rg-c', 'weekly_set', 1, 1, '{}', NULL);
             DELETE FROM auth_users WHERE id = 'u1';",
        )
        .unwrap();
    assert_eq!(
        texts(
            &connection,
            "SELECT user_id || ':' || release_group_mbid_lower FROM catalog_discover_picks",
            []
        ),
        ["u2:rg-c"],
        "an account's picks go with it, and only those"
    );
}

/// 0161 adds the imported listens and the import rows, both empty, and
/// changes nothing else. A listen is kept once by its person, second and
/// names without case; a state or source outside its list is refused; and
/// a person's listens and import go with their account.
#[test]
fn listening_history_upgrade_adds_two_empty_tables() {
    let dir = ScratchDir::new("listening-history-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 161)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 160);
    let before = schema_rows(&connection);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 161);
    let after = schema_rows(&connection);
    assert!(
        before.iter().all(|row| after.contains(row)),
        "nothing else changes"
    );
    let added: Vec<_> = after.iter().filter(|row| !before.contains(row)).collect();
    assert_eq!(
        added
            .iter()
            .map(|(kind, name, table, _)| (kind.as_str(), name.as_str(), table.as_str()))
            .collect::<Vec<_>>(),
        [
            (
                "index",
                "idx_media_imported_listens_once",
                "media_imported_listens"
            ),
            (
                "index",
                "idx_media_imported_listens_user_artist",
                "media_imported_listens"
            ),
            (
                "index",
                "sqlite_autoindex_media_history_imports_1",
                "media_history_imports"
            ),
            ("table", "media_history_imports", "media_history_imports"),
            ("table", "media_imported_listens", "media_imported_listens"),
        ]
    );
    for (_, name, _, sql) in &added {
        if name.starts_with("media_") {
            assert!(
                sql.as_deref().is_some_and(|sql| sql.ends_with("STRICT")),
                "{name}: {sql:?}"
            );
        }
    }
    for table in ["media_imported_listens", "media_history_imports"] {
        assert_eq!(
            scalar(&connection, &format!("SELECT COUNT(*) FROM {table}")),
            0
        );
    }

    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             INSERT INTO auth_users (id, display_name, created_at)
                 VALUES ('u1', 'One', 1), ('u2', 'Two', 1);
             INSERT INTO media_imported_listens (user_id, listened_at, artist_name,
                 track_name, imported_at)
                 VALUES ('u1', 1000, 'Artist', 'Song', 5), ('u2', 1000, 'Artist', 'Song', 5),
                        ('u1', 2000, 'Artist', 'Song', 5);
             INSERT INTO media_history_imports (user_id, state, source, updated_at)
                 VALUES ('u1', 'current', 'upload', 5), ('u2', 'pending', 'export', 5);",
        )
        .expect("listens and imports are stored");
    for refused in [
        "INSERT INTO media_imported_listens (user_id, listened_at, artist_name, track_name, \
         imported_at) VALUES ('u1', 1000, 'ARTIST', 'song', 6)",
        "INSERT INTO media_imported_listens (user_id, listened_at, artist_name, track_name, \
         imported_at) VALUES ('nobody', 1000, 'Artist', 'Song', 6)",
        "INSERT INTO media_imported_listens (user_id, listened_at, artist_name, track_name, \
         imported_at) VALUES ('u1', 'soon', 'Artist', 'Other', 6)",
        "UPDATE media_history_imports SET state = 'done' WHERE user_id = 'u1'",
        "UPDATE media_history_imports SET source = 'lastfm' WHERE user_id = 'u1'",
        "UPDATE media_history_imports SET entries_read = -1 WHERE user_id = 'u1'",
    ] {
        assert!(connection.execute_batch(refused).is_err(), "{refused}");
    }
    connection
        .execute("DELETE FROM auth_users WHERE id = 'u1'", [])
        .unwrap();
    assert_eq!(
        texts(
            &connection,
            "SELECT user_id FROM media_imported_listens UNION ALL \
             SELECT user_id FROM media_history_imports",
            []
        ),
        ["u2", "u2"],
        "an account's listens and import go with it, and only those"
    );
}

/// 0162 adds the kept provider facts and the background read meter, all
/// empty, and changes nothing else: the rows a database held before it
/// survive as they were. A kind, source or outcome outside its list is
/// refused.
#[test]
fn kept_facts_upgrade_adds_empty_tables_and_keeps_every_row() {
    let dir = ScratchDir::new("kept-facts-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 162)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 161);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1);
             INSERT INTO catalog_discover_feedback (user_id, target, target_mbid_lower, kind,
                 created_at) VALUES ('u1', 'album', 'rg-b', 'no', 4000);
             INSERT INTO catalog_discover_picks (user_id, release_group_mbid_lower,
                 release_group_mbid, first_surface, first_offered_at, last_offered_at, evidence)
                 VALUES ('u1', 'rg-c', 'rg-c', 'deck', 1, 1, '{}');",
        )
        .unwrap();
    let kept = [
        "auth_users",
        "catalog_discover_feedback",
        "catalog_discover_picks",
    ];
    let added = [
        "catalog_fact_fetches",
        "catalog_artist_neighbours",
        "catalog_artist_listeners",
        "catalog_artist_albums",
        "catalog_background_read_days",
    ];
    let before_schema = schema_rows(&connection);
    let before: Vec<Vec<String>> = kept
        .iter()
        .map(|table| table_rows(&connection, table, "rowid, *"))
        .collect();
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 162);
    for (table, rows) in kept.iter().zip(&before) {
        assert_eq!(&table_rows(&connection, table, "rowid, *"), rows, "{table}");
    }
    for table in added {
        assert_eq!(
            scalar(&connection, &format!("SELECT COUNT(*) FROM {table}")),
            0,
            "{table} starts empty"
        );
    }
    let mut after_schema = schema_rows(&connection);
    after_schema.retain(|(_, _, table, _)| !added.contains(&table.as_str()));
    assert_eq!(after_schema, before_schema, "nothing else changes");

    for refused in [
        "INSERT INTO catalog_fact_fetches (artist_mbid, kind, source, due_at, read_at) \
         VALUES ('a', 'tags', 'listenbrainz', 1, 1)",
        "INSERT INTO catalog_fact_fetches (artist_mbid, kind, source, due_at, read_at) \
         VALUES ('a', 'listeners', 'spotify', 1, 1)",
        "INSERT INTO catalog_fact_fetches (artist_mbid, kind, source, outcome, due_at, read_at) \
         VALUES ('a', 'listeners', 'listenbrainz', 'maybe', 1, 1)",
        "INSERT INTO catalog_artist_neighbours (artist_mbid, source, rank, neighbour_mbid, \
         score) VALUES ('a', 'musicbrainz', 0, 'b', 1.0)",
        "INSERT INTO catalog_background_read_days (day, source, reads) \
         VALUES (1, 'lastfm', 1)",
    ] {
        assert!(connection.execute_batch(refused).is_err(), "{refused}");
    }
    connection
        .execute_batch(
            "INSERT INTO catalog_fact_fetches (artist_mbid, kind, source, outcome, fetched_at,
                 due_at, read_at) VALUES ('a', 'neighbours', 'listenbrainz_labs', 'found', 1, 2, 1);
             INSERT INTO catalog_artist_neighbours (artist_mbid, source, rank, neighbour_mbid,
                 neighbour_name, score) VALUES ('a', 'listenbrainz_labs', 0, 'b', 'B', 12.0);
             INSERT INTO catalog_background_read_days (day, source, reads)
                 VALUES (1, 'listenbrainz_labs', 3);",
        )
        .unwrap();
}

/// 0163 adds the four taste tables, all empty, and changes nothing else:
/// the rows a database held before it survive as they were. A trend
/// outside its list, a negative count or a row for no account is refused,
/// and an account's rows go with it.
#[test]
fn taste_tables_upgrade_adds_four_empty_tables() {
    let dir = ScratchDir::new("taste-tables-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 163)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 162);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at)
                 VALUES ('u1', 'One', 1), ('u2', 'Two', 1);
             INSERT INTO library_play_history (id, user_id, track_name, artist_name, played_at)
                 VALUES ('p1', 'u1', 'Song', 'Someone', 1000);
             INSERT INTO media_imported_listens (user_id, listened_at, artist_name,
                 track_name, imported_at) VALUES ('u1', 1000, 'Someone', 'Song', 5);",
        )
        .unwrap();
    let kept = [
        "auth_users",
        "library_play_history",
        "media_imported_listens",
    ];
    let added = [
        "catalog_taste_builds",
        "catalog_taste_groups",
        "catalog_taste_artists",
        "catalog_known_release_groups",
    ];
    let before_schema = schema_rows(&connection);
    let before: Vec<Vec<String>> = kept
        .iter()
        .map(|table| table_rows(&connection, table, "rowid, *"))
        .collect();
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 163);
    for (table, rows) in kept.iter().zip(&before) {
        assert_eq!(&table_rows(&connection, table, "rowid, *"), rows, "{table}");
    }
    let mut after_schema = schema_rows(&connection);
    for (_, name, table, sql) in &after_schema {
        if added.contains(&table.as_str()) && name == table {
            assert!(
                sql.as_deref().is_some_and(|sql| sql.ends_with("STRICT")),
                "{name}: {sql:?}"
            );
        }
    }
    for table in added {
        assert_eq!(
            scalar(&connection, &format!("SELECT COUNT(*) FROM {table}")),
            0,
            "{table} starts empty"
        );
    }
    after_schema.retain(|(_, _, table, _)| !added.contains(&table.as_str()));
    assert_eq!(after_schema, before_schema, "nothing else changes");

    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             INSERT INTO catalog_taste_builds (user_id, built_at, plays_counted,
                 imported_listens_counted, artists_played, seeds, incomplete)
                 VALUES ('u1', 1, 1, 1, 1, 1, 0), ('u2', 1, 0, 0, 0, 0, 1);
             INSERT INTO catalog_taste_groups (user_id, group_no, anchor_artist_mbid,
                 anchor_name, share, recent_share, trend)
                 VALUES ('u1', 0, 'a', 'A', 1.0, 1.0, 'steady'),
                        ('u2', 0, 'a', 'A', 1.0, 0.0, 'fading');
             INSERT INTO catalog_taste_artists (user_id, artist_mbid_lower, artist_mbid,
                 name, plays, imported_listens, months_active, weight, is_seed, group_no)
                 VALUES ('u1', 'a', 'a', 'A', 1, 1, 1, 1.2, 1, 0),
                        ('u2', 'a', 'a', 'A', 0, 0, 0, 2.0, 1, NULL);
             INSERT INTO catalog_known_release_groups (user_id, release_group_mbid_lower,
                 plays, last_played_at) VALUES ('u1', 'rg', 1, 1000), ('u2', 'rg', 2, 1000);",
        )
        .expect("taste rows are stored");
    for refused in [
        "INSERT INTO catalog_taste_groups (user_id, group_no, anchor_artist_mbid, anchor_name, \
         share, recent_share, trend) VALUES ('u1', 1, 'b', 'B', 0.5, 0.5, 'falling')",
        "INSERT INTO catalog_taste_groups (user_id, group_no, anchor_artist_mbid, anchor_name, \
         share, recent_share, trend) VALUES ('nobody', 0, 'b', 'B', 0.5, 0.5, 'steady')",
        "INSERT INTO catalog_taste_artists (user_id, artist_mbid_lower, artist_mbid, name, \
         plays, imported_listens, months_active, weight, is_seed) \
         VALUES ('u1', 'b', 'b', 'B', -1, 0, 0, 1.0, 0)",
        "INSERT INTO catalog_taste_artists (user_id, artist_mbid_lower, artist_mbid, name, \
         plays, imported_listens, months_active, weight, is_seed) \
         VALUES ('u1', 'b', 'b', 'B', 1, 0, 1, 1.0, 2)",
        "UPDATE catalog_taste_builds SET incomplete = 2 WHERE user_id = 'u1'",
        "INSERT INTO catalog_known_release_groups (user_id, release_group_mbid_lower, plays, \
         last_played_at) VALUES ('u1', 'rg-2', 0, 1000)",
        "INSERT INTO catalog_taste_builds (user_id, built_at, plays_counted, \
         imported_listens_counted, artists_played, seeds, incomplete) \
         VALUES ('u1', 'soon', 0, 0, 0, 0, 0)",
    ] {
        assert!(connection.execute_batch(refused).is_err(), "{refused}");
    }
    connection
        .execute("DELETE FROM auth_users WHERE id = 'u1'", [])
        .unwrap();
    assert_eq!(
        texts(
            &connection,
            "SELECT user_id FROM catalog_taste_builds UNION ALL \
             SELECT user_id FROM catalog_taste_groups UNION ALL \
             SELECT user_id FROM catalog_taste_artists UNION ALL \
             SELECT user_id FROM catalog_known_release_groups",
            []
        ),
        ["u2", "u2", "u2", "u2"],
        "an account's taste goes with it, and only its own"
    );
}

/// 0164 adds the three pool tables, all empty, and changes nothing else:
/// the rows a database held before it survive as they were. A kind or a
/// source outside its list, a negative count, a path for no candidate or a
/// row for no account is refused, and an account's rows go with it.
#[test]
fn discover_pool_upgrade_adds_three_empty_tables() {
    let dir = ScratchDir::new("discover-pool-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 164)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 163);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at)
                 VALUES ('u1', 'One', 1), ('u2', 'Two', 1);
             INSERT INTO catalog_taste_builds (user_id, built_at, plays_counted,
                 imported_listens_counted, artists_played, seeds, incomplete)
                 VALUES ('u1', 1, 1, 0, 1, 1, 0);
             INSERT INTO catalog_discover_picks (user_id, release_group_mbid_lower,
                 release_group_mbid, first_surface, first_offered_at, last_offered_at,
                 evidence) VALUES ('u1', 'rg', 'rg', 'deck', 1, 1, '{}');",
        )
        .unwrap();
    let kept = [
        "auth_users",
        "catalog_taste_builds",
        "catalog_discover_picks",
    ];
    let added = [
        "catalog_discover_pool_builds",
        "catalog_discover_candidates",
        "catalog_discover_candidate_paths",
    ];
    let before_schema = schema_rows(&connection);
    let before: Vec<Vec<String>> = kept
        .iter()
        .map(|table| table_rows(&connection, table, "rowid, *"))
        .collect();
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 164);
    for (table, rows) in kept.iter().zip(&before) {
        assert_eq!(&table_rows(&connection, table, "rowid, *"), rows, "{table}");
    }
    let mut after_schema = schema_rows(&connection);
    for (_, name, table, sql) in &after_schema {
        if added.contains(&table.as_str()) && name == table {
            assert!(
                sql.as_deref().is_some_and(|sql| sql.ends_with("STRICT")),
                "{name}: {sql:?}"
            );
        }
    }
    for table in added {
        assert_eq!(
            scalar(&connection, &format!("SELECT COUNT(*) FROM {table}")),
            0,
            "{table} starts empty"
        );
    }
    after_schema.retain(|(_, _, table, _)| !added.contains(&table.as_str()));
    assert_eq!(after_schema, before_schema, "nothing else changes");

    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             INSERT INTO catalog_discover_pool_builds (user_id, built_at, incomplete,
                 waiting_for, seeds_used, neighbours_found, known_left_out, hubs_left_out,
                 artists_ranked, artists_without_album, new_artist_candidates,
                 source_pick_candidates, gap_candidates, shelf_candidates, fresh_candidates,
                 thread_candidates)
                 VALUES ('u1', 1, 1, '[\"a\"]', 2, 3, 1, NULL, 2, 0, 1, 0, 0, 0, 0, 0),
                        ('u2', 1, 0, '[]', 1, 1, 0, 0, 1, 0, 1, 0, 0, 0, 0, 0);
             INSERT INTO catalog_discover_candidates (user_id, release_group_mbid_lower,
                 rank, kind, title, artist_mbid, artist_name,
                 credited_artist_mbids, support, group_no, group_support)
                 VALUES ('u1', 'rg', 0, 'new_artist', 'T', 'a', 'A', '[]', 1.0, 0, 1.0),
                        ('u2', 'rg', 0, 'source_pick', 'T', 'a', 'A', '[]', 0.0,
                            NULL, 0.0);
             INSERT INTO catalog_discover_candidate_paths (user_id, release_group_mbid_lower,
                 path_no, kind, source, artist_mbid, link_strength, link_rank, link_of,
                 named_by_labs, named_by_lastfm)
                 VALUES ('u1', 'rg', 0, 'seed', 'listenbrainz_labs', 's', 0.5, 1, 100, 1, 0),
                        ('u2', 'rg', 0, 'source', 'listenbrainz', NULL, NULL, NULL, NULL,
                            0, 0);",
        )
        .expect("pool rows are stored");
    for refused in [
        "INSERT INTO catalog_discover_candidates (user_id, release_group_mbid_lower, \
         rank, kind, title, artist_mbid, artist_name, \
         credited_artist_mbids, support, group_support) \
         VALUES ('u1', 'rg-2', 1, 'chart', 'T', 'a', 'A', '[]', 1.0, 1.0)",
        "INSERT INTO catalog_discover_candidates (user_id, release_group_mbid_lower, \
         rank, kind, title, artist_mbid, artist_name, \
         credited_artist_mbids, support, group_support) \
         VALUES ('nobody', 'rg-2', 1, 'gap', 'T', 'a', 'A', '[]', 1.0, 1.0)",
        "INSERT INTO catalog_discover_candidates (user_id, release_group_mbid_lower, \
         rank, kind, title, artist_mbid, artist_name, \
         credited_artist_mbids, support, group_support) \
         VALUES ('u1', 'rg-2', -1, 'gap', 'T', 'a', 'A', '[]', 1.0, 1.0)",
        "INSERT INTO catalog_discover_candidate_paths (user_id, release_group_mbid_lower, \
         path_no, kind, source, named_by_labs, named_by_lastfm) \
         VALUES ('u1', 'rg', 1, 'seed', 'spotify', 0, 0)",
        "INSERT INTO catalog_discover_candidate_paths (user_id, release_group_mbid_lower, \
         path_no, kind, source, named_by_labs, named_by_lastfm) \
         VALUES ('u1', 'rg', 1, 'hunch', 'lastfm', 0, 0)",
        "INSERT INTO catalog_discover_candidate_paths (user_id, release_group_mbid_lower, \
         path_no, kind, source, named_by_labs, named_by_lastfm) \
         VALUES ('u1', 'no-such-rg', 0, 'seed', 'lastfm', 0, 0)",
        "UPDATE catalog_discover_pool_builds SET hubs_left_out = -1 WHERE user_id = 'u1'",
        "UPDATE catalog_discover_pool_builds SET incomplete = 2 WHERE user_id = 'u1'",
    ] {
        assert!(connection.execute_batch(refused).is_err(), "{refused}");
    }
    connection
        .execute("DELETE FROM auth_users WHERE id = 'u1'", [])
        .unwrap();
    assert_eq!(
        texts(
            &connection,
            "SELECT user_id FROM catalog_discover_pool_builds UNION ALL \
             SELECT user_id FROM catalog_discover_candidates UNION ALL \
             SELECT user_id FROM catalog_discover_candidate_paths",
            []
        ),
        ["u2", "u2", "u2"],
        "an account's pool goes with it, and only its own"
    );
}

/// 0165 adds the tunings table, empty, and the closest-new mark on pool
/// paths, which the paths a database held read as not; nothing else
/// changes. A kind outside its list, a second row for one person, kind and
/// target, a mark that is not 0 or 1 or a row for no account is refused,
/// and an account's tunings go with it.
#[test]
fn discover_tunings_upgrade_adds_one_empty_table() {
    let dir = ScratchDir::new("discover-tunings-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 165)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 164);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at)
                 VALUES ('u1', 'One', 1), ('u2', 'Two', 1);
             INSERT INTO catalog_discover_candidates (user_id, release_group_mbid_lower,
                 rank, kind, title, artist_mbid, artist_name,
                 credited_artist_mbids, support, group_no, group_support)
                 VALUES ('u1', 'rg', 0, 'new_artist', 'T', 'a', 'A', '[]', 1.0, 0, 1.0);
             INSERT INTO catalog_discover_candidate_paths (user_id, release_group_mbid_lower,
                 path_no, kind, source, artist_mbid, link_strength, link_rank, link_of,
                 named_by_labs, named_by_lastfm)
                 VALUES ('u1', 'rg', 0, 'seed', 'listenbrainz_labs', 's', 0.5, 1, 100, 1, 0);",
        )
        .unwrap();
    let kept = ["auth_users", "catalog_discover_candidates"];
    let before_schema = schema_rows(&connection);
    let before: Vec<Vec<String>> = kept
        .iter()
        .map(|table| table_rows(&connection, table, "rowid, *"))
        .collect();
    let paths_before = table_rows(&connection, "catalog_discover_candidate_paths", "rowid, *");
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 165);
    for (table, rows) in kept.iter().zip(&before) {
        assert_eq!(&table_rows(&connection, table, "rowid, *"), rows, "{table}");
    }
    let paths_after: Vec<String> =
        table_rows(&connection, "catalog_discover_candidate_paths", "rowid, *");
    let marked: Vec<String> = paths_before
        .iter()
        .map(|row| format!("{row}|Integer(0)"))
        .collect();
    assert_eq!(
        paths_after, marked,
        "a path keeps its values and reads as not the closest new"
    );
    let mut after_schema = schema_rows(&connection);
    let added = "catalog_discover_tunings";
    let table_sql = after_schema
        .iter()
        .find(|(_, name, _, _)| name == added)
        .and_then(|(_, _, _, sql)| sql.clone());
    assert!(
        table_sql
            .as_deref()
            .is_some_and(|sql| sql.ends_with("STRICT")),
        "{table_sql:?}"
    );
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM catalog_discover_tunings"),
        0,
        "the tunings start empty"
    );
    after_schema
        .retain(|(_, _, table, _)| table != added && table != "catalog_discover_candidate_paths");
    let mut before_rest = before_schema;
    before_rest.retain(|(_, _, table, _)| table != "catalog_discover_candidate_paths");
    assert_eq!(after_schema, before_rest, "nothing else changes");

    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             INSERT INTO catalog_discover_tunings (user_id, kind, target, target_name,
                 created_at)
                 VALUES ('u1', 'less_from_seed', 's', 'S', 1),
                        ('u1', 'less_of_kind', 'k', '', 1),
                        ('u2', 'not_this_source', 'listenbrainz', '', 1);
             UPDATE catalog_discover_candidate_paths SET link_closest_new = 1;",
        )
        .expect("tunings are stored");
    for refused in [
        "INSERT INTO catalog_discover_tunings (user_id, kind, target, target_name, created_at) \
         VALUES ('u1', 'more_of_this', 's', 'S', 1)",
        "INSERT INTO catalog_discover_tunings (user_id, kind, target, target_name, created_at) \
         VALUES ('u1', 'less_from_seed', 's', 'S', 2)",
        "INSERT INTO catalog_discover_tunings (user_id, kind, target, target_name, created_at) \
         VALUES ('nobody', 'less_from_seed', 's', 'S', 1)",
        "UPDATE catalog_discover_candidate_paths SET link_closest_new = 2",
    ] {
        assert!(connection.execute_batch(refused).is_err(), "{refused}");
    }
    connection
        .execute("DELETE FROM auth_users WHERE id = 'u1'", [])
        .unwrap();
    assert_eq!(
        texts(
            &connection,
            "SELECT user_id FROM catalog_discover_tunings",
            []
        ),
        ["u2"],
        "an account's tunings go with it, and only its own"
    );
}

/// 0166 gives playlist entries an ISRC column: every entry written before
/// reads none, and nothing else changes. Only a 12-character ISRC is
/// stored.
#[test]
fn playlist_entry_isrcs_upgrade_adds_an_empty_column() {
    let dir = ScratchDir::new("playlist-entry-isrcs-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 166)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    let before_version = scalar(&connection, "PRAGMA user_version");
    assert!(before_version < 166, "{before_version}");
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1);
             INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id, is_public)
                 VALUES ('p1', 'Road Trip', 1, 1, 'u1', 0);
             INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name,
                 artist_name, album_name, source_type, created_at)
                 VALUES ('e1', 'p1', 0, 'Song', 'Someone', 'Album', '', 1);",
        )
        .unwrap();
    let kept = ["auth_users", "catalog_playlists", "catalog_playlist_tracks"];
    let before_schema = schema_rows(&connection);
    let before: Vec<Vec<String>> = kept
        .iter()
        .map(|table| table_rows(&connection, table, "rowid, *"))
        .collect();
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 166);
    for (table, rows) in kept.iter().zip(&before).take(2) {
        assert_eq!(&table_rows(&connection, table, "rowid, *"), rows, "{table}");
    }
    let entries = table_rows(&connection, "catalog_playlist_tracks", "rowid, *");
    let without_isrc: Vec<String> = entries
        .iter()
        .map(|row| {
            row.strip_suffix("|Null")
                .unwrap_or_else(|| panic!("an old entry reads no isrc: {row}"))
                .to_owned()
        })
        .collect();
    assert_eq!(without_isrc, before[2], "the old entry keeps every value");
    let mut after_schema = schema_rows(&connection);
    after_schema.retain(|(_, name, _, _)| name != "catalog_playlist_tracks");
    let mut unchanged = before_schema.clone();
    unchanged.retain(|(_, name, _, _)| name != "catalog_playlist_tracks");
    assert_eq!(after_schema, unchanged, "nothing else changes");

    connection
        .execute_batch("UPDATE catalog_playlist_tracks SET isrc = 'USRC17607839' WHERE id = 'e1'")
        .expect("an ISRC is stored");
    assert!(
        connection
            .execute_batch(
                "UPDATE catalog_playlist_tracks SET isrc = 'USRC1760783' WHERE id = 'e1'"
            )
            .is_err(),
        "a short ISRC is refused"
    );
}

/// 0167 gives request batches their source and their albums a song count
/// and a request generation: every batch made before is Discover's and its
/// albums carry neither, and nothing else changes. A source outside its
/// list, a count below one and a negative generation are refused.
#[test]
fn request_batch_sources_upgrade_reads_old_batches_as_discovers() {
    let dir = ScratchDir::new("request-batch-sources-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 167)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 166);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1);
             INSERT INTO acquire_discovery_batches (id, user_id, name, source_section,
                 created_at) VALUES ('b1', 'u1', 'Fresh', 'fresh_releases', 1);
             INSERT INTO acquire_discovery_batch_items (batch_id, release_group_mbid,
                 artist_mbid, album_name, artist_name, outcome, added_at)
                 VALUES ('b1', 'rg', '', 'Album', 'Someone', 'requested', 1);",
        )
        .unwrap();
    let tables = ["acquire_discovery_batches", "acquire_discovery_batch_items"];
    let before_schema = schema_rows(&connection);
    let columns: Vec<String> = tables
        .iter()
        .map(|table| {
            let sql = format!("SELECT name FROM pragma_table_info('{table}')");
            format!("rowid, {}", texts(&connection, &sql, []).join(", "))
        })
        .collect();
    let before: Vec<Vec<String>> = tables
        .iter()
        .map(|table| table_rows(&connection, table, "rowid, *"))
        .collect();
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 167);
    for ((table, columns), rows) in tables.iter().zip(&columns).zip(&before) {
        assert_eq!(&table_rows(&connection, table, columns), rows, "{table}");
    }
    assert_eq!(
        texts(
            &connection,
            "SELECT source FROM acquire_discovery_batches",
            []
        ),
        ["discover"],
        "an old batch is Discover's"
    );
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM acquire_discovery_batch_items \
             WHERE song_count IS NULL AND request_generation IS NULL"
        ),
        1,
        "an old album counts no songs and names no request"
    );
    let mut after_schema = schema_rows(&connection);
    after_schema.retain(|(_, name, _, _)| !tables.contains(&name.as_str()));
    let mut unchanged = before_schema.clone();
    unchanged.retain(|(_, name, _, _)| !tables.contains(&name.as_str()));
    assert_eq!(after_schema, unchanged, "nothing else changes");

    connection
        .execute_batch(
            "INSERT INTO acquire_discovery_batches (id, user_id, name, source_section,
                 created_at, source) VALUES ('b2', 'u1', 'Road Trip', '', 1, 'playlist');
             INSERT INTO acquire_discovery_batch_items (batch_id, release_group_mbid,
                 artist_mbid, album_name, artist_name, outcome, added_at, song_count)
                 VALUES ('b2', 'rg', '', 'Album', 'Someone', 'requested', 1, 3);",
        )
        .expect("a playlist batch is stored");
    for refused in [
        "UPDATE acquire_discovery_batches SET source = 'mix' WHERE id = 'b2'",
        "UPDATE acquire_discovery_batch_items SET song_count = 0 WHERE batch_id = 'b2'",
        "UPDATE acquire_discovery_batch_items SET request_generation = -1 WHERE batch_id = 'b2'",
    ] {
        assert!(connection.execute_batch(refused).is_err(), "{refused}");
    }
}

/// 0168 adds the Later pile, empty, and changes nothing else. A second row
/// for one person and album, or a row for no account, is refused, and an
/// account's pile goes with it.
#[test]
fn later_albums_upgrade_adds_one_empty_table() {
    let dir = ScratchDir::new("later-albums-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 168)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 167);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at)
                 VALUES ('u1', 'One', 1), ('u2', 'Two', 1);",
        )
        .unwrap();
    let before_schema = schema_rows(&connection);
    let users = table_rows(&connection, "auth_users", "rowid, *");
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 168);
    assert_eq!(table_rows(&connection, "auth_users", "rowid, *"), users);
    let mut after_schema = schema_rows(&connection);
    let added = "catalog_later_albums";
    let table_sql = after_schema
        .iter()
        .find(|(_, name, _, _)| name == added)
        .and_then(|(_, _, _, sql)| sql.clone());
    assert!(
        table_sql
            .as_deref()
            .is_some_and(|sql| sql.ends_with("STRICT")),
        "{table_sql:?}"
    );
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM catalog_later_albums"),
        0,
        "the pile starts empty"
    );
    after_schema.retain(|(_, _, table, _)| table != added);
    assert_eq!(after_schema, before_schema, "nothing else changes");

    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             INSERT INTO catalog_later_albums (user_id, release_group_mbid_lower,
                 release_group_mbid, title, artist_mbid, artist_name, added_at)
                 VALUES ('u1', 'rg', 'RG', 'Album', NULL, 'Someone', 1),
                        ('u2', 'rg', 'RG', 'Album', 'a', 'Someone', 1);",
        )
        .expect("the pile is stored");
    for refused in [
        "INSERT INTO catalog_later_albums (user_id, release_group_mbid_lower, \
         release_group_mbid, title, artist_name, added_at) \
         VALUES ('u1', 'rg', 'RG', 'Album', 'Someone', 2)",
        "INSERT INTO catalog_later_albums (user_id, release_group_mbid_lower, \
         release_group_mbid, title, artist_name, added_at) \
         VALUES ('nobody', 'rg', 'RG', 'Album', 'Someone', 1)",
    ] {
        assert!(connection.execute_batch(refused).is_err(), "{refused}");
    }
    connection
        .execute("DELETE FROM auth_users WHERE id = 'u1'", [])
        .unwrap();
    assert_eq!(
        texts(&connection, "SELECT user_id FROM catalog_later_albums", []),
        ["u2"],
        "an account's pile goes with it, and only its own"
    );
}

/// 0169 adds the songs a playlist took from its source, empty: a playlist
/// imported before has none, and nothing else changes. A song's row
/// outlives its entry, goes with its playlist, and holds only the album
/// kinds and picks its enums spell.
#[test]
fn playlist_source_songs_upgrade_adds_an_empty_table() {
    let dir = ScratchDir::new("playlist-source-songs-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 169)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 168);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1);
             INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id, is_public,
                 source_ref) VALUES ('p1', 'Road Trip', 1, 1, 'u1', 0, 'spotify:sp1');
             INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name,
                 artist_name, album_name, source_type, created_at)
                 VALUES ('e1', 'p1', 0, 'Song', 'Someone', 'Album', '', 1),
                        ('e2', 'p1', 1, 'Other', 'Someone', 'Album', '', 1);",
        )
        .unwrap();
    let kept = ["auth_users", "catalog_playlists", "catalog_playlist_tracks"];
    let before_schema = schema_rows(&connection);
    let before: Vec<Vec<String>> = kept
        .iter()
        .map(|table| table_rows(&connection, table, "rowid, *"))
        .collect();
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch("PRAGMA foreign_keys = ON")
        .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 169);
    for (table, rows) in kept.iter().zip(&before) {
        assert_eq!(&table_rows(&connection, table, "rowid, *"), rows, "{table}");
    }
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM catalog_playlist_source_songs"
        ),
        0,
        "a playlist imported before has no songs kept"
    );
    let mut after_schema = schema_rows(&connection);
    after_schema.retain(|(_, _, table, _)| table != "catalog_playlist_source_songs");
    assert_eq!(after_schema, before_schema, "nothing else changes");

    connection
        .execute_batch(
            "INSERT INTO catalog_playlist_source_songs (playlist_id, source_song_id, entry_id,
                 seen_at, album_source_id, album_title, album_artist, album_kind, album_tracks,
                 album_pick)
                 VALUES ('p1', 'sp-t1', 'e1', 1, 'sp-a1', 'Album', 'Someone', 'compilation', 12,
                     'own_album'),
                        ('p1', 'sp-t2', 'e2', 1, NULL, '', '', NULL, NULL, NULL);
             DELETE FROM catalog_playlist_tracks WHERE id = 'e1';",
        )
        .expect("songs are kept");
    assert_eq!(
        texts(
            &connection,
            "SELECT source_song_id || ':' || COALESCE(entry_id, '-') \
             FROM catalog_playlist_source_songs ORDER BY source_song_id",
            []
        ),
        ["sp-t1:-", "sp-t2:e2"],
        "a song removed by hand stays kept"
    );
    for refused in [
        "UPDATE catalog_playlist_source_songs SET album_kind = 'ep' WHERE source_song_id = 'sp-t2'",
        "UPDATE catalog_playlist_source_songs SET album_pick = 'mine' WHERE source_song_id = 'sp-t2'",
        "UPDATE catalog_playlist_source_songs SET album_tracks = 0 WHERE source_song_id = 'sp-t2'",
        "UPDATE catalog_playlist_source_songs SET source_song_id = '' WHERE source_song_id = 'sp-t2'",
    ] {
        assert!(connection.execute_batch(refused).is_err(), "{refused}");
    }
    connection
        .execute_batch("DELETE FROM catalog_playlists WHERE id = 'p1'")
        .unwrap();
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM catalog_playlist_source_songs"
        ),
        0,
        "the songs go with their playlist"
    );
}

/// 0170 adds the synced playlists, empty: no playlist imported before is
/// synced, and nothing else changes. A sync goes with its playlist, keeps
/// its grant when the reviewer's account goes, and holds only the reasons
/// and grant states its enums spell.
#[test]
fn playlist_syncs_upgrade_adds_an_empty_table() {
    let dir = ScratchDir::new("playlist-syncs-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 170)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 169);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1),
                 ('a1', 'Admin', 1);
             INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id, is_public,
                 source_ref) VALUES ('p1', 'Road Trip', 1, 1, 'u1', 0, 'spotify:sp1');",
        )
        .unwrap();
    let kept = ["auth_users", "catalog_playlists"];
    let before_schema = schema_rows(&connection);
    let before: Vec<Vec<String>> = kept
        .iter()
        .map(|table| table_rows(&connection, table, "rowid, *"))
        .collect();
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch("PRAGMA foreign_keys = ON")
        .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 170);
    for (table, rows) in kept.iter().zip(&before) {
        assert_eq!(&table_rows(&connection, table, "rowid, *"), rows, "{table}");
    }
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM acquire_playlist_syncs"),
        0,
        "no playlist is synced"
    );
    let mut after_schema = schema_rows(&connection);
    after_schema.retain(|(_, _, table, _)| table != "acquire_playlist_syncs");
    assert_eq!(after_schema, before_schema, "nothing else changes");

    connection
        .execute_batch(
            "INSERT INTO acquire_playlist_syncs (playlist_id, enabled, enabled_at, next_check_at,
                 failure, hold, grant_state, grant_reviewed_by_id, grant_reviewed_by_name,
                 grant_reviewed_at)
                 VALUES ('p1', 1, 1, 1, 'rate_limited', 'quota', 'approved', 'a1', 'Admin', 1);
             DELETE FROM auth_users WHERE id = 'a1';",
        )
        .expect("a sync is kept");
    assert_eq!(
        texts(
            &connection,
            "SELECT grant_state || ':' || COALESCE(grant_reviewed_by_id, '-') \
             FROM acquire_playlist_syncs",
            []
        ),
        ["approved:-"],
        "the grant outlives its reviewer's account"
    );
    for refused in [
        "UPDATE acquire_playlist_syncs SET failure = 'boom'",
        "UPDATE acquire_playlist_syncs SET hold = 'disk'",
        "UPDATE acquire_playlist_syncs SET grant_state = 'maybe'",
        "UPDATE acquire_playlist_syncs SET enabled = 2",
        "UPDATE acquire_playlist_syncs SET snapshot_id = ''",
    ] {
        assert!(connection.execute_batch(refused).is_err(), "{refused}");
    }
    connection
        .execute_batch("DELETE FROM catalog_playlists WHERE id = 'p1'")
        .unwrap();
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM acquire_playlist_syncs"),
        0,
        "a sync goes with its playlist"
    );
}

/// 0172 adds the weekly sets, their picks and the set day, empty, and
/// changes nothing else. A week holds one set, a pick needs its set and
/// goes with it, the closed lists hold only their enums' values, and an
/// account's rows go with it.
#[test]
fn weekly_sets_upgrade_adds_three_empty_tables() {
    let dir = ScratchDir::new("weekly-sets-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 172)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 171);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at)
                 VALUES ('u1', 'One', 1), ('u2', 'Two', 1);",
        )
        .unwrap();
    let before_schema = schema_rows(&connection);
    let users = table_rows(&connection, "auth_users", "rowid, *");
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch("PRAGMA foreign_keys = ON")
        .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 172);
    assert_eq!(table_rows(&connection, "auth_users", "rowid, *"), users);
    let added = [
        "catalog_weekly_sets",
        "catalog_weekly_set_picks",
        "catalog_discover_prefs",
    ];
    let mut after_schema = schema_rows(&connection);
    for table in added {
        let table_sql = after_schema
            .iter()
            .find(|(_, name, _, _)| name == table)
            .and_then(|(_, _, _, sql)| sql.clone());
        assert!(
            table_sql
                .as_deref()
                .is_some_and(|sql| sql.ends_with("STRICT")),
            "{table}: {table_sql:?}"
        );
        assert_eq!(
            scalar(&connection, &format!("SELECT COUNT(*) FROM {table}")),
            0,
            "{table} starts empty"
        );
    }
    after_schema.retain(|(_, _, table, _)| !added.contains(&table.as_str()));
    assert_eq!(after_schema, before_schema, "nothing else changes");

    let set = |user: &str| {
        format!(
            "INSERT INTO catalog_weekly_sets (user_id, week_start_at, built_at, short_reason,
                 plays_counted, seeds, shelf_artists, shelf_albums, linked, tastes)
                 VALUES ('{user}', 1, 2, 'rest_known', 3, 1, 0, 0, 0, '{{}}');"
        )
    };
    let pick = |user: &str, no: i64| {
        format!(
            "INSERT INTO catalog_weekly_set_picks (user_id, week_start_at, pick_no,
                 release_group_mbid_lower, release_group_mbid, title, artist_mbid, artist_name,
                 reason_line, evidence)
                 VALUES ('{user}', 1, {no}, 'rg', 'RG', 'Album', 'a', 'Someone',
                 'Close to Someone.', '{{}}');"
        )
    };
    connection
        .execute_batch(
            &[
                set("u1"),
                set("u2"),
                pick("u1", 1),
                pick("u2", 1),
                "INSERT INTO catalog_discover_prefs (user_id, set_day, updated_at)
                     VALUES ('u1', 'monday', 1);
                 INSERT INTO catalog_discover_prefs (user_id, updated_at) VALUES ('u2', 1);"
                    .to_owned(),
            ]
            .concat(),
        )
        .expect("sets, picks and set days are stored");
    assert_eq!(
        texts(
            &connection,
            "SELECT set_day FROM catalog_discover_prefs ORDER BY user_id",
            []
        ),
        ["monday", "friday"],
        "no day chosen is Friday"
    );
    for refused in [
        set("u1"),
        pick("u1", 1),
        pick("u1", 9),
        pick("nobody", 2),
        "INSERT INTO catalog_weekly_set_picks (user_id, week_start_at, pick_no,
             release_group_mbid_lower, release_group_mbid, title, artist_mbid, artist_name,
             reason_line, evidence)
             VALUES ('u1', 7, 1, 'rg', 'RG', 'Album', 'a', 'Someone', 'x', '{}')"
            .to_owned(),
        "UPDATE catalog_weekly_sets SET short_reason = 'tired'".to_owned(),
        "UPDATE catalog_discover_prefs SET set_day = 'someday'".to_owned(),
        "UPDATE catalog_weekly_sets SET linked = 2".to_owned(),
    ] {
        assert!(connection.execute_batch(&refused).is_err(), "{refused}");
    }
    connection
        .execute("DELETE FROM catalog_weekly_sets WHERE user_id = 'u2'", [])
        .unwrap();
    assert_eq!(
        texts(
            &connection,
            "SELECT user_id FROM catalog_weekly_set_picks",
            []
        ),
        ["u1"],
        "a pick goes with its set"
    );
    connection
        .execute("DELETE FROM auth_users WHERE id = 'u1'", [])
        .unwrap();
    for table in added {
        assert_eq!(
            scalar(
                &connection,
                &format!("SELECT COUNT(*) FROM {table} WHERE user_id = 'u1'")
            ),
            0,
            "{table}: an account's rows go with it"
        );
    }
    assert_eq!(
        texts(
            &connection,
            "SELECT user_id FROM catalog_discover_prefs",
            []
        ),
        ["u2"],
        "and only its own"
    );
}

/// Migrations that drop a table, rows and all, change nothing else. 0173
/// drops the loop liveness table (the supervisor keeps that state in
/// memory); 0228 drops the identification pause switch, and the claim
/// finds a job on an upgraded database that was paused.
#[test]
fn table_drop_upgrades_drop_only_their_table() {
    type Case<'a> = (i64, &'a str, &'a str, fn(&Connection));
    let cases: [Case; 2] = [
        (
            173,
            "durable_loops",
            "INSERT INTO durable_loops (name, state, last_heartbeat_at, last_error, updated_at)
                 VALUES ('wal-checkpoint', 'running', 5, NULL, 5),
                        ('precache', 'failed', 6, 'PANICKED', 6);",
            |_| {},
        ),
        (
            228,
            "library_work_control",
            "UPDATE library_work_control SET state = 'paused', requested_at = 5,
                 requested_by_user_id = 'u1', row_revision = 2
                 WHERE queue_kind = 'identification';
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_id, grouping_source, created_at, updated_at)
                 VALUES ('album', 'r', 'album', 'Album', 'album',
                     '00000000-0000-4000-8000-000000000002', 'automatic', 1, 1);
             INSERT INTO library_identify_jobs (id, local_album_id, kind, priority, state,
                 input_revision, idempotency_key, created_at, updated_at)
                 VALUES ('job', 'album', 'automatic', 10, 'queued', 'rev', 'key', 1, 1);",
            |connection| {
                let claim = droppedneedle_library::test_support::statement_files()
                    .into_iter()
                    .flat_map(|file| file.declared)
                    .find_map(|declared| match declared {
                        Declared::Statement(one)
                            if one.name()
                                == "droppedneedle_library::identify::sql::NEXT_CLAIMABLE_JOB" =>
                        {
                            Some(one.text().to_owned())
                        }
                        _ => None,
                    })
                    .expect("NEXT_CLAIMABLE_JOB must be registered");
                assert_eq!(
                    texts(connection, &format!("SELECT id FROM ({claim})"), [10]),
                    ["job"],
                    "the claim finds the job on the upgraded database"
                );
            },
        ),
    ];
    for (version, table, seed, after) in cases {
        let dir = ScratchDir::new("drop-table-upgrade");
        let path = dir.join("app.db");
        let at = MIGRATIONS
            .iter()
            .position(|migration| migration.version == version)
            .unwrap_or_else(|| panic!("migration {version} must be registered"));
        let connection = migrate(
            Connection::open(&path).unwrap(),
            &Chain::new(&MIGRATIONS[..at], None),
        )
        .unwrap();
        assert_eq!(scalar(&connection, "PRAGMA user_version"), version - 1);
        connection
            .execute_batch(
                "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1);",
            )
            .unwrap();
        connection.execute_batch(seed).unwrap();
        let mut before_schema = schema_rows(&connection);
        let users = table_rows(&connection, "auth_users", "rowid, *");
        drop(connection);

        migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
        let connection = Connection::open(&path).unwrap();
        assert_eq!(scalar(&connection, "PRAGMA user_version"), version);
        assert_eq!(table_rows(&connection, "auth_users", "rowid, *"), users);
        before_schema.retain(|(_, _, owner, _)| owner != table);
        assert_eq!(
            schema_rows(&connection),
            before_schema,
            "{version}: the table is gone and nothing else changes"
        );
        after(&connection);
    }
}

/// 0174 fills `local_albums.primary_format` from each album's indexed
/// tracks: the most common codec (ALAC for an m4a file with a bit depth,
/// the first by name on a tie), lowercased, and NULL for an album with no
/// indexed track.
#[test]
fn album_primary_format_upgrade_backfills_every_album() {
    let dir = ScratchDir::new("album-primary-format-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 174)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 173);
    let album = |id: &str| {
        format!(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_name, album_artist_name_folded, album_artist_id, year, \
             grouping_source, created_at, updated_at) VALUES ('{id}', 'root', 'k-{id}', '{id}', \
             '{id}', 'A', 'a', 'artist', 2000, 'automatic', 1, 1);"
        )
    };
    let track = |id: &str, album: &str, format: &str, depth: &str, availability: &str| {
        format!(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, bit_depth, availability, \
             ingest_source, imported_at, membership_source) VALUES ('{id}', '{album}', 'root', \
             '/m/{id}', '{id}', 'h-{id}', 1, 1, 'r', 'T', 't', 'X', 'x', '{format}', {depth}, \
             '{availability}', 'scan', 1, 'automatic');"
        )
    };
    let seed = [
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
         updated_at) VALUES ('artist', 'A', 'a', 'group', 1, 1);"
            .to_owned(),
        album("lossless"),
        track("l1", "lossless", "flac", "16", "indexed"),
        track("l2", "lossless", "flac", "16", "indexed"),
        track("l3", "lossless", "mp3", "NULL", "indexed"),
        track("l4", "lossless", "mp3", "NULL", "missing"),
        track("l5", "lossless", "mp3", "NULL", "missing"),
        album("apple"),
        track("p1", "apple", "m4a", "24", "indexed"),
        track("p2", "apple", "m4a", "NULL", "indexed"),
        track("p3", "apple", "m4a", "16", "indexed"),
        album("tied"),
        track("t1", "tied", "ogg", "NULL", "indexed"),
        track("t2", "tied", "mp3", "NULL", "indexed"),
        album("gone"),
        track("g1", "gone", "flac", "16", "missing"),
        album("empty"),
    ]
    .concat();
    connection.execute_batch(&seed).unwrap();
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 174);
    let formats: Vec<(String, Option<String>)> = connection
        .prepare("SELECT id, primary_format FROM local_albums ORDER BY rowid")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let named = |id: &str, format: Option<&str>| (id.to_owned(), format.map(str::to_owned));
    assert_eq!(
        formats,
        [
            named("lossless", Some("flac")),
            named("apple", Some("alac")),
            named("tied", Some("mp3")),
            named("gone", None),
            named("empty", None),
        ]
    );
}

/// 0175 gives loudness rows where the sound starts, fades out and ends,
/// and the measurement version: every row measured before keeps each of
/// its values, reads no edges and is version 1, and nothing else changes.
/// Edges are all set or none, in order, and only on a measured row.
#[test]
fn loudness_edges_upgrade_reads_old_rows_as_version_one() {
    let dir = ScratchDir::new("loudness-edges-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 175)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(
        scalar(&connection, "PRAGMA user_version"),
        MIGRATIONS[at - 1].version
    );
    connection
        .execute_batch(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_id, grouping_source, created_at, updated_at)
             VALUES ('a', 'r', 'k', 'A', 'a', '00000000-0000-4000-8000-000000000002',
                 'automatic', 1, 1);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path,
                 relative_path, path_hash, file_size_bytes, file_mtime_ns,
                 stat_revision, title, title_folded, album_title, album_title_folded,
                 file_format, ingest_source, imported_at, membership_source)
             VALUES ('t1', 'a', 'r', '/m/1', '1', '1', 1, 1, '1:1', 'T', 't', 'A', 'a',
                     'flac', 'scan', 1, 'automatic'),
                 ('t2', 'a', 'r', '/m/2', '2', '2', 1, 1, '2:2', 'T', 't', 'A', 'a',
                     'flac', 'scan', 1, 'automatic');
             INSERT INTO library_loudness_measurements
                 (local_track_id, stat_revision, outcome, peak, blocks, measured_at)
             VALUES ('t1', '1:1', 'measured', 0.5, x'01', 1),
                 ('t2', '2:2', 'unmeasurable', NULL, NULL, 2);",
        )
        .unwrap();
    let before_schema = schema_rows(&connection);
    let before = table_rows(&connection, "library_loudness_measurements", "rowid, *");
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 175);
    let rows = table_rows(&connection, "library_loudness_measurements", "rowid, *");
    let old: Vec<String> = rows
        .iter()
        .map(|row| {
            row.strip_suffix("|Null|Null|Null|Integer(1)")
                .unwrap_or_else(|| panic!("an old row reads no edges at version 1: {row}"))
                .to_owned()
        })
        .collect();
    assert_eq!(old, before, "the old rows keep every value");
    let mut after_schema = schema_rows(&connection);
    after_schema.retain(|(_, name, _, _)| name != "library_loudness_measurements");
    let mut unchanged = before_schema.clone();
    unchanged.retain(|(_, name, _, _)| name != "library_loudness_measurements");
    assert_eq!(after_schema, unchanged, "nothing else changes");

    connection
        .execute_batch(
            "UPDATE library_loudness_measurements SET sound_start_ms = 0,
                 fade_start_ms = 180000, sound_end_ms = 190000, measure_version = 2
             WHERE local_track_id = 't1'",
        )
        .expect("a measured row keeps its edges");
    for refused in [
        "UPDATE library_loudness_measurements SET sound_start_ms = 0, fade_start_ms = 1,
             sound_end_ms = 2 WHERE local_track_id = 't2'",
        "UPDATE library_loudness_measurements SET fade_start_ms = NULL
             WHERE local_track_id = 't1'",
        "UPDATE library_loudness_measurements SET sound_start_ms = 185000
             WHERE local_track_id = 't1'",
        "UPDATE library_loudness_measurements SET fade_start_ms = 195000
             WHERE local_track_id = 't1'",
        "UPDATE library_loudness_measurements SET sound_start_ms = -1
             WHERE local_track_id = 't1'",
        "UPDATE library_loudness_measurements SET measure_version = 0
             WHERE local_track_id = 't1'",
    ] {
        assert!(connection.execute_batch(refused).is_err(), "{refused}");
    }
}

/// 0146 adds the table of recycle bin paths v2 used, empty, and changes
/// nothing else: only an upgrade from v2 records a path in it.
#[test]
fn v2_recycle_bin_paths_upgrade_adds_an_empty_table() {
    let dir = ScratchDir::new("v2-recycle-bin-paths");
    let path = dir.join("app.db");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..11], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 145);
    let before_schema = schema_rows(&connection);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..12], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 146);
    let mut after = schema_rows(&connection);
    after.retain(|(_, _, table, _)| table != "library_recycle_bin_v2_paths");
    assert_eq!(after, before_schema, "nothing else changes");
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM library_recycle_bin_v2_paths"
        ),
        0
    );
    connection
        .execute_batch(
            "INSERT INTO library_recycle_bin_v2_paths (path, carried_at) VALUES ('/bin', 1)",
        )
        .unwrap();
    assert!(
        connection
            .execute_batch(
                "INSERT INTO library_recycle_bin_v2_paths (path, carried_at) VALUES ('/x', 'soon')"
            )
            .is_err(),
        "the table is strict"
    );
}

/// 0147 gives each file's management record the stat revision of the file
/// a profile run last placed from the album's match, NULL on carried rows,
/// which keep every value. Nothing else in the schema changes.
#[test]
fn management_written_stat_upgrade_keeps_every_row() {
    let dir = ScratchDir::new("management-written-stat");
    let path = dir.join("app.db");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..12], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 146);
    connection
        .execute_batch(
            // The row alone, without the track it belongs to.
            "PRAGMA foreign_keys = OFF;
             INSERT INTO library_track_management_state (local_track_id,
                 applied_projection_hash, written_sha256, last_outcome, row_revision)
             VALUES ('t1', 'placed', 'placed', 'succeeded', 4);",
        )
        .unwrap();
    let table = "library_track_management_state";
    let others = |connection: &Connection| {
        let mut rows = schema_rows(connection);
        rows.retain(|(_, name, _, _)| name != table);
        rows
    };
    let before_schema = others(&connection);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..13], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 147);
    assert_eq!(
        texts(
            &connection,
            "SELECT rowid || ':' || local_track_id || ':' || applied_projection_hash || ':'
                 || written_sha256 || ':' || last_outcome || ':' || row_revision || ':'
                 || COALESCE(written_stat_revision, '-')
             FROM library_track_management_state",
            [],
        ),
        ["1:t1:placed:placed:succeeded:4:-"],
        "the row is kept, with no stat yet"
    );
    assert_eq!(others(&connection), before_schema, "nothing else changes");
}

/// 0148 gives each blocklist row the reason and detail of the check that
/// blocklisted it, NULL on carried rows, which keep every value. Nothing
/// else in the schema changes.
#[test]
fn download_quarantine_reason_upgrade_keeps_every_row() {
    let dir = ScratchDir::new("download-quarantine-reason");
    let path = dir.join("app.db");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..13], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 147);
    connection
        .execute_batch(
            "INSERT INTO download_quarantine (source, identity, release_group_mbid, reason,
                 quarantined_at)
             VALUES ('soulseek', 'peer/a.flac', 'rg-1', 'verify_failed', 5);",
        )
        .unwrap();
    let table = "download_quarantine";
    let others = |connection: &Connection| {
        let mut rows = schema_rows(connection);
        rows.retain(|(_, name, _, _)| name != table);
        rows
    };
    let before_schema = others(&connection);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..14], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 148);
    assert_eq!(
        texts(
            &connection,
            "SELECT id || ':' || source || ':' || identity || ':' || release_group_mbid || ':'
                 || reason || ':' || quarantined_at || ':' || COALESCE(reason_code, '-') || ':'
                 || COALESCE(detail, '-')
             FROM download_quarantine",
            [],
        ),
        ["1:soulseek:peer/a.flac:rg-1:verify_failed:5:-:-"],
        "the row is kept, with no reason yet"
    );
    assert_eq!(others(&connection), before_schema, "nothing else changes");
}

/// 0140 rebuilds the catalog action log to take the undo of an artist
/// join, keeping every row, id and rowid and every index, and gives artist
/// id checks a disambiguation column, empty on carried rows. Nothing else
/// changes.
#[test]
fn artist_join_undo_upgrade_keeps_the_action_log() {
    const ARTIST: &str = "00000000-0000-4000-8000-000000000002";
    let dir = ScratchDir::new("artist-join-undo");
    let path = dir.join("app.db");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..5], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 139);
    connection
        .execute_batch(&format!(
            "INSERT INTO library_catalog_actions (id, idempotency_key, action_kind,
                 local_artist_id, before_json, after_json, reason_code, created_at)
             VALUES ('m', NULL, 'merge_artist', '{ARTIST}', '{{}}', '{{\"kind\":\"x\"}}',
                 'AUTOMATIC_PROVIDER_PROVEN_ARTIST_CONVERGENCE', 5),
                ('p', 'put-back:1', 'files_put_back', '{ARTIST}', '{{\"undoes\":\"m\"}}',
                 '{{}}', NULL, 6),
                ('l', NULL, 'artist_link_set', '{ARTIST}', '{{}}', '{{}}', 'R', 7);
             DELETE FROM library_catalog_actions WHERE id = 'l';
             INSERT INTO library_catalog_actions (id, action_kind, local_artist_id,
                 before_json, after_json, created_at)
             VALUES ('r', 'review_approve', '{ARTIST}', '{{}}', '{{}}', 8);
             INSERT INTO library_identify_artist_id_checks (artist_mbid, state,
                 nominated_at, checked_at)
             VALUES ('aaaaaaaa-0000-4000-8000-000000000001', 'pending', 1, NULL),
                ('aaaaaaaa-0000-4000-8000-000000000002', 'kept', 1, 2);"
        ))
        .unwrap();
    let actions = |connection: &Connection| {
        texts(
            connection,
            "SELECT rowid || ':' || id || ':' || COALESCE(idempotency_key, '-') || ':'
                 || action_kind || ':' || local_artist_id || ':' || before_json || ':'
                 || after_json || ':' || COALESCE(reason_code, '-') || ':' || created_at
             FROM library_catalog_actions ORDER BY rowid",
            [],
        )
    };
    let checks = |connection: &Connection| {
        texts(
            connection,
            "SELECT artist_mbid || ':' || state || ':' || nominated_at || ':'
                 || COALESCE(checked_at, '-') FROM library_identify_artist_id_checks
             ORDER BY artist_mbid",
            [],
        )
    };
    let changed = [
        "library_catalog_actions",
        "library_identify_artist_id_checks",
    ];
    let others = |connection: &Connection| {
        let mut rows = schema_rows(connection);
        rows.retain(|(_, _, table, _)| !changed.contains(&table.as_str()));
        rows
    };
    let indexes = |connection: &Connection| {
        texts(
            connection,
            "SELECT name FROM sqlite_master WHERE type = 'index'
                 AND tbl_name = 'library_catalog_actions' ORDER BY name",
            [],
        )
    };
    let (before_actions, before_checks, before_schema, before_indexes) = (
        actions(&connection),
        checks(&connection),
        others(&connection),
        indexes(&connection),
    );
    assert_eq!(before_actions.len(), 3);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..6], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 140);
    assert_eq!(
        actions(&connection),
        before_actions,
        "every row and rowid kept"
    );
    assert_eq!(checks(&connection), before_checks, "checks kept");
    assert_eq!(others(&connection), before_schema, "nothing else changes");
    assert_eq!(indexes(&connection), before_indexes, "every index is back");
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM library_catalog_actions
             WHERE json_extract(before_json, '$.undoes') = 'm'
             AND action_kind = 'files_put_back'"
        ),
        1
    );
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM library_identify_artist_id_checks
             WHERE disambiguation IS NULL"
        ),
        2,
        "carried checks have no note"
    );
    connection
        .execute(
            "INSERT INTO library_catalog_actions (id, idempotency_key, action_kind,
                 local_artist_id, before_json, after_json, created_at)
             VALUES ('u', 'merge-artist-undone:m', 'merge_artist_undone', ?1, '{}', '{}', 9)",
            [ARTIST],
        )
        .unwrap();
    assert!(
        connection
            .execute(
                "INSERT INTO library_catalog_actions (id, action_kind, local_artist_id,
                     before_json, after_json, created_at)
                 VALUES ('w', 'no_such_kind', ?1, '{}', '{}', 9)",
                [ARTIST],
            )
            .is_err(),
        "the kind check still holds"
    );
    assert!(
        connection
            .execute(
                "INSERT INTO library_catalog_actions (id, idempotency_key, action_kind,
                     local_artist_id, before_json, after_json, created_at)
                 VALUES ('v', 'merge-artist-undone:m', 'merge_artist_undone', ?1, '{}',
                     '{}', 9)",
                [ARTIST],
            )
            .is_err(),
        "an idempotency key is still unique"
    );
}

/// 0176 adds the lists on rotation and their switch, empty, and changes
/// nothing else. A person has one row an idea, an idea outside the list is
/// refused, a playlist is one list at most and its delete leaves the row
/// with no playlist, and an account's rows go with it.
#[test]
fn rotation_lists_upgrade_adds_two_empty_tables() {
    let dir = ScratchDir::new("rotation-lists-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 176)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 175);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at)
                 VALUES ('u1', 'One', 1), ('u2', 'Two', 1);
             INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id)
                 VALUES ('p1', 'Lossless', 1, 1, 'u1'), ('p2', 'Deep cuts', 1, 1, 'u2');",
        )
        .unwrap();
    let before_schema = schema_rows(&connection);
    let playlists = table_rows(&connection, "catalog_playlists", "rowid, *");
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch("PRAGMA foreign_keys = ON")
        .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 176);
    assert_eq!(
        table_rows(&connection, "catalog_playlists", "rowid, *"),
        playlists
    );
    let added = ["catalog_rotation_lists", "catalog_rotation_prefs"];
    let mut after_schema = schema_rows(&connection);
    for table in added {
        let table_sql = after_schema
            .iter()
            .find(|(_, name, _, _)| name == table)
            .and_then(|(_, _, _, sql)| sql.clone());
        assert!(
            table_sql
                .as_deref()
                .is_some_and(|sql| sql.ends_with("STRICT")),
            "{table}: {table_sql:?}"
        );
        assert_eq!(
            scalar(&connection, &format!("SELECT COUNT(*) FROM {table}")),
            0,
            "{table} starts empty"
        );
    }
    after_schema.retain(|(_, _, table, _)| !added.contains(&table.as_str()));
    assert_eq!(after_schema, before_schema, "nothing else changes");

    connection
        .execute_batch(
            "INSERT INTO catalog_rotation_lists (user_id, idea, playlist_id, match_count,
                 last_live_at, checked_at) VALUES ('u1', 'lossless', 'p1', 30, 5, 5);
             INSERT INTO catalog_rotation_lists (user_id, idea, decade, match_count)
                 VALUES ('u1', 'decade', 1990, 25);
             INSERT INTO catalog_rotation_lists (user_id, idea, playlist_id)
                 VALUES ('u2', 'deep_cuts', 'p2');
             INSERT INTO catalog_rotation_prefs (user_id, enabled, updated_at)
                 VALUES ('u2', 0, 1);",
        )
        .expect("lists and a switch are stored");
    for refused in [
        "INSERT INTO catalog_rotation_lists (user_id, idea) VALUES ('u1', 'lossless')",
        "INSERT INTO catalog_rotation_lists (user_id, idea) VALUES ('u1', 'mood')",
        "INSERT INTO catalog_rotation_lists (user_id, idea, playlist_id)
             VALUES ('u1', 'five_stars', 'p1')",
        "INSERT INTO catalog_rotation_lists (user_id, idea) VALUES ('nobody', 'lossless')",
        "UPDATE catalog_rotation_lists SET decade = 1995 WHERE idea = 'decade'",
        "UPDATE catalog_rotation_lists SET pinned = 2",
        "UPDATE catalog_rotation_prefs SET enabled = 2",
    ] {
        assert!(connection.execute_batch(refused).is_err(), "{refused}");
    }
    connection
        .execute("DELETE FROM catalog_playlists WHERE id = 'p1'", [])
        .unwrap();
    assert_eq!(
        texts(
            &connection,
            "SELECT idea || ' ' || COALESCE(playlist_id, '-') || ' ' || last_live_at
                 FROM catalog_rotation_lists WHERE user_id = 'u1' AND idea = 'lossless'",
            []
        ),
        ["lossless - 5"],
        "a deleted list keeps its row and when it was live"
    );
    connection
        .execute("DELETE FROM auth_users WHERE id = 'u2'", [])
        .unwrap();
    for table in added {
        assert_eq!(
            scalar(
                &connection,
                &format!("SELECT COUNT(*) FROM {table} WHERE user_id = 'u2'")
            ),
            0,
            "{table}: an account's rows go with it"
        );
    }
}

/// 0177 adds the artists people named as ones they love, empty, and
/// changes nothing else. A second row for one person and artist, or a row
/// for no account, is refused, and an account's list goes with it.
#[test]
fn stated_artists_upgrade_adds_one_empty_table() {
    let dir = ScratchDir::new("stated-artists-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 177)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 176);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at)
                 VALUES ('u1', 'One', 1), ('u2', 'Two', 1);",
        )
        .unwrap();
    let before_schema = schema_rows(&connection);
    let users = table_rows(&connection, "auth_users", "rowid, *");
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 177);
    assert_eq!(table_rows(&connection, "auth_users", "rowid, *"), users);
    let mut after_schema = schema_rows(&connection);
    let added = "catalog_stated_artists";
    let table_sql = after_schema
        .iter()
        .find(|(_, name, _, _)| name == added)
        .and_then(|(_, _, _, sql)| sql.clone());
    assert!(
        table_sql
            .as_deref()
            .is_some_and(|sql| sql.ends_with("STRICT")),
        "{table_sql:?}"
    );
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM catalog_stated_artists"),
        0,
        "the list starts empty"
    );
    after_schema.retain(|(_, _, table, _)| table != added);
    assert_eq!(after_schema, before_schema, "nothing else changes");

    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             INSERT INTO catalog_stated_artists (user_id, artist_mbid_lower, artist_mbid,
                 artist_name, stated_at)
                 VALUES ('u1', 'a', 'A', 'Someone', 1), ('u2', 'a', 'A', 'Someone', 1);",
        )
        .expect("the list is stored");
    for refused in [
        "INSERT INTO catalog_stated_artists (user_id, artist_mbid_lower, artist_mbid, \
         artist_name, stated_at) VALUES ('u1', 'a', 'A', 'Someone', 2)",
        "INSERT INTO catalog_stated_artists (user_id, artist_mbid_lower, artist_mbid, \
         artist_name, stated_at) VALUES ('nobody', 'a', 'A', 'Someone', 1)",
    ] {
        assert!(connection.execute_batch(refused).is_err(), "{refused}");
    }
    connection
        .execute("DELETE FROM auth_users WHERE id = 'u1'", [])
        .unwrap();
    assert_eq!(
        texts(
            &connection,
            "SELECT user_id FROM catalog_stated_artists",
            []
        ),
        ["u2"],
        "an account's list goes with it, and only its own"
    );
}

/// 0178 rebuilds the page cache with the three kinds left. Home's rows, the
/// Daily Mixes and a Discover page of today's shape are copied with their
/// rowids; the queue deck's rows, the Top Picks memo and a Discover page
/// that would not read (from before the weekly set, naming a section that
/// left, or not JSON) are dropped. An album that only shares a gone key's
/// name keeps its page, and nothing else in the schema changes.
#[test]
fn cached_page_kinds_upgrade_keeps_the_live_rows() {
    let dir = ScratchDir::new("cached-page-kinds-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 178)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    let page = |sections: &str, skipped: &str| {
        format!(
            r#"{{"page": {{"sections": [{sections}], "section_states": [],
                "weekly_set_enabled": true, "service_prompts": [], "genre_artwork": {{}},
                "genre_artwork_schema_version": "v2", "refreshing": false}},
                "skipped": [{skipped}]}}"#
        )
    };
    let radio = r#"{"key": "radio_sections", "zone": "made_for_you",
        "content": {"shape": "shelves", "shelves": []}}"#;
    let titled = r#"{"key": "radio_sections", "zone": "made_for_you", "content": {"shape":
        "shelves", "shelves": [{"title": "rediscover", "type": "albums", "items": [{"kind":
        "album", "title": "top_picks"}]}]}}"#;
    let chart = r#"{"key": "lastfm_weekly_album_chart", "zone": "trending_now",
        "content": {"shape": "shelf", "shelf": {"title": "Chart", "type": "albums",
        "items": []}}}"#;
    let before_weekly = r#"{"page": {"sections": [], "discover_queue_enabled": true}}"#;
    let rows = [
        ("u1", "discover", page(radio, r#""genre_list""#)),
        ("u2", "discover", page(titled, "")),
        ("u3", "discover", page(chart, "")),
        ("u4", "discover", page(radio, r#""top_picks""#)),
        ("u5", "discover", before_weekly.to_owned()),
        ("u6", "discover", "not json".to_owned()),
        (
            "u1",
            "home",
            r#"{"sections": [], "skipped": []}"#.to_owned(),
        ),
        ("u1", "daily_mixes", "[]".to_owned()),
        ("u1", "queue", "{}".to_owned()),
        ("u1", "top_picks", "{}".to_owned()),
    ];
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1),
                 ('u2', 'Two', 1), ('u3', 'Three', 1), ('u4', 'Four', 1), ('u5', 'Five', 1),
                 ('u6', 'Six', 1);",
        )
        .unwrap();
    for (user, kind, payload) in &rows {
        connection
            .execute(
                "INSERT INTO catalog_cached_pages (user_id, page, source, listenbrainz,
                     lastfm, payload, built_at) VALUES (?1, ?2, 'source', 1, 0,
                     CAST(?3 AS BLOB), 5)",
                rusqlite::params![user, kind, payload],
            )
            .unwrap();
    }
    let columns = "rowid, user_id, page, source, listenbrainz, lastfm, \
        CAST(payload AS TEXT), built_at";
    // In insert order: u1's and u2's Discover pages, u1's Home and mixes.
    let kept: Vec<String> = table_rows(&connection, "catalog_cached_pages", columns)
        .into_iter()
        .enumerate()
        .filter(|(at, _)| [0, 1, 6, 7].contains(at))
        .map(|(_, row)| row)
        .collect();
    let before_schema = schema_rows(&connection);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch("PRAGMA foreign_keys = ON")
        .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 178);
    assert_eq!(
        table_rows(&connection, "catalog_cached_pages", columns),
        kept
    );
    let mut after_schema = schema_rows(&connection);
    let table_sql = after_schema
        .iter()
        .find(|(_, name, _, _)| name == "catalog_cached_pages")
        .and_then(|(_, _, _, sql)| sql.clone())
        .unwrap();
    assert!(
        table_sql.contains("CHECK (page IN ('discover', 'home', 'daily_mixes'))")
            && table_sql.ends_with("STRICT"),
        "{table_sql}"
    );
    let cache_rows = |rows: &mut Vec<(String, String, String, Option<String>)>| {
        rows.retain(|(_, _, table, _)| table != "catalog_cached_pages");
    };
    let mut before_schema = before_schema;
    cache_rows(&mut before_schema);
    cache_rows(&mut after_schema);
    assert_eq!(after_schema, before_schema, "nothing else changes");

    for refused in [
        "INSERT INTO catalog_cached_pages (user_id, page, source, listenbrainz, lastfm,
             payload, built_at) VALUES ('u2', 'queue', 's', 0, 0, X'00', 1)",
        "INSERT INTO catalog_cached_pages (user_id, page, source, listenbrainz, lastfm,
             payload, built_at) VALUES ('nobody', 'home', 's', 0, 0, X'00', 1)",
    ] {
        assert!(connection.execute_batch(refused).is_err(), "{refused}");
    }
    connection
        .execute("DELETE FROM auth_users WHERE id = 'u1'", [])
        .unwrap();
    assert_eq!(
        texts(&connection, "SELECT user_id FROM catalog_cached_pages", []),
        ["u2"],
        "an account's pages go with it"
    );
}

/// 0179 carries the Discover section switches over this release's changes: a
/// deck switched off is the week switched off, the two renames keep their
/// switch, New from your artists is off only for a person who had both of
/// the sections it replaces off, Milestone Anniversaries' switch moves to
/// Home, and the switches of sections that left are gone. A rename that
/// meets a row already under its new key keeps that row, and every other
/// row is unchanged.
#[test]
fn section_switches_upgrade_carries_each_change() {
    let dir = ScratchDir::new("section-switches-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 179)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    let mut seed = String::from(
        "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1),
             ('u2', 'Two', 1), ('u3', 'Three', 1), ('u4', 'Four', 1);",
    );
    for (user, page, key, enabled, at) in [
        ("u1", "discover", "discover_queue", 0, 1),
        ("u1", "discover", "missing_essentials", 0, 2),
        ("u1", "discover", "rediscover", 0, 3),
        ("u1", "discover", "fresh_releases", 0, 4),
        ("u1", "discover", "new_from_followed", 0, 5),
        ("u1", "discover", "anniversaries", 0, 6),
        ("u1", "discover", "top_picks", 0, 7),
        ("u1", "discover", "listeners_like_you", 0, 7),
        ("u1", "discover", "because_you_listen_to", 0, 7),
        ("u1", "discover", "artists_you_might_like", 0, 7),
        ("u1", "discover", "popular_in_your_genres", 0, 7),
        ("u1", "discover", "unexplored_genres", 0, 7),
        ("u1", "discover", "globally_trending", 0, 7),
        ("u1", "discover", "lastfm_recent_scrobbles", 0, 7),
        ("u1", "discover", "lastfm_weekly_artist_chart", 0, 7),
        ("u1", "discover", "lastfm_weekly_album_chart", 0, 7),
        ("u1", "discover", "genre_list", 0, 8),
        ("u1", "home", "popular_albums", 0, 9),
        ("u1", "sidebar", "youtube", 0, 9),
        ("u2", "discover", "fresh_releases", 0, 10),
        ("u3", "discover", "fresh_releases", 1, 11),
        ("u3", "discover", "new_from_followed", 0, 12),
        ("u4", "discover", "discover_queue", 0, 13),
        ("u4", "discover", "weekly_set", 1, 14),
        ("u4", "discover", "anniversaries", 0, 15),
        ("u4", "home", "anniversaries", 1, 16),
        ("u4", "home", "discover_queue", 0, 17),
    ] {
        seed += &format!(
            "INSERT INTO app_section_prefs (user_id, page, section_key, enabled, updated_at)
                 VALUES ('{user}', '{page}', '{key}', {enabled}, {at});"
        );
    }
    connection.execute_batch(&seed).unwrap();
    let before_schema = schema_rows(&connection);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 179);
    assert_eq!(schema_rows(&connection), before_schema, "no schema change");
    assert_eq!(
        texts(
            &connection,
            "SELECT user_id || ' ' || page || ' ' || section_key || ' ' || enabled || ' '
                 || updated_at FROM app_section_prefs ORDER BY user_id, page, section_key",
            []
        ),
        [
            "u1 discover from_your_shelves 0 3",
            "u1 discover gaps_in_your_artists 0 2",
            "u1 discover genre_list 0 8",
            "u1 discover new_from_your_artists 0 5",
            "u1 discover weekly_set 0 1",
            "u1 home anniversaries 0 6",
            "u1 home popular_albums 0 9",
            "u1 sidebar youtube 0 9",
            "u4 discover weekly_set 1 14",
            "u4 home anniversaries 1 16",
            "u4 home discover_queue 0 17",
        ]
        .map(str::to_owned)
    );
}

/// 0180 rebuilds the tunings with "More from this" and "That was a phase"
/// among the kinds, and a group's anchor and name for a statement about a
/// whole group. Every row carries across, rowid and all, with no group; a
/// kind outside the list, or one of anchor and name without the other, is
/// refused, and an account's tunings go with it, and only its own.
#[test]
fn tuning_statements_upgrade_carries_every_row() {
    let dir = ScratchDir::new("tuning-statements-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 180)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at)
                 VALUES ('u1', 'One', 1), ('u2', 'Two', 1);
             INSERT INTO catalog_discover_tunings (user_id, kind, target, target_name,
                 created_at)
                 VALUES ('u1', 'less_from_seed', 's1', 'S1', 5),
                        ('u1', 'less_from_seed', 's2', 'S2', 6),
                        ('u2', 'less_from_seed', 's1', 'S1', 7);",
        )
        .unwrap();
    let before = table_rows(&connection, "catalog_discover_tunings", "rowid, *");
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 180);
    assert_eq!(
        table_rows(
            &connection,
            "catalog_discover_tunings",
            "rowid, user_id, kind, target, target_name, created_at"
        ),
        before,
        "every row carries across"
    );
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM catalog_discover_tunings \
             WHERE group_label IS NOT NULL OR group_anchor_mbid IS NOT NULL"
        ),
        0,
        "no row was about a group"
    );

    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             INSERT INTO catalog_discover_tunings (user_id, kind, target, target_name,
                 group_anchor_mbid, group_label, created_at)
                 VALUES ('u1', 'more_from_seed', 's3', 'S3', NULL, NULL, 8),
                        ('u1', 'phase', 's4', 'S4', 's4', 'S4', 9),
                        ('u2', 'phase', 's1', 'S1', NULL, NULL, 9);",
        )
        .expect("the new kinds are stored");
    for refused in [
        "INSERT INTO catalog_discover_tunings (user_id, kind, target, target_name, created_at) \
         VALUES ('u1', 'muted', 's', 'S', 1)",
        "INSERT INTO catalog_discover_tunings (user_id, kind, target, target_name, created_at) \
         VALUES ('u1', 'phase', 's4', 'S4', 2)",
        "INSERT INTO catalog_discover_tunings (user_id, kind, target, target_name, created_at) \
         VALUES ('nobody', 'phase', 's', 'S', 1)",
        "INSERT INTO catalog_discover_tunings (user_id, kind, target, target_name, \
         group_label, created_at) VALUES ('u1', 'phase', 's5', 'S5', 'S4', 1)",
        "INSERT INTO catalog_discover_tunings (user_id, kind, target, target_name, \
         group_anchor_mbid, created_at) VALUES ('u1', 'phase', 's5', 'S5', 's4', 1)",
    ] {
        assert!(connection.execute_batch(refused).is_err(), "{refused}");
    }
    connection
        .execute("DELETE FROM auth_users WHERE id = 'u1'", [])
        .unwrap();
    assert_eq!(
        texts(
            &connection,
            "SELECT user_id || ' ' || kind FROM catalog_discover_tunings ORDER BY kind",
            []
        ),
        ["u2 less_from_seed", "u2 phase"],
        "an account's tunings go with it, and only its own"
    );
}

/// 0181 rebuilds the kept facts' fetch rows with band links among their
/// kinds and the pool's paths with what a band-link path holds, and adds
/// the band links table, empty. Every fetch row and path carries across,
/// rowid and all, the fetch rows' indexes are made again and nothing else
/// changes. A band link and a band-link path are stored; a kind, direction,
/// role or source outside its list, and a member with no name, are
/// refused; an account's paths still go with it, and only its own.
#[test]
fn band_links_upgrade_carries_every_fetch_row_and_path() {
    let dir = ScratchDir::new("band-links-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 181)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at)
                 VALUES ('u1', 'One', 1), ('u2', 'Two', 1);
             INSERT INTO catalog_fact_fetches (artist_mbid, kind, source, outcome, fetched_at,
                 failing_since_at, failures, due_at, wanted_at, want_order, read_at)
                 VALUES ('a', 'neighbours', 'listenbrainz_labs', 'found', 1, NULL, 0, 9, NULL,
                     NULL, 1),
                        ('a', 'albums', 'musicbrainz', 'failed', NULL, 3, 2, 7, 3, 1, 3),
                        ('b', 'album_counts', 'listenbrainz', NULL, NULL, NULL, 0, 4, 4, 0, 4);
             INSERT INTO catalog_discover_candidates (user_id, release_group_mbid_lower,
                 rank, kind, title, artist_mbid, artist_name, credited_artist_mbids, support,
                 group_no, group_support)
                 VALUES ('u1', 'rg', 0, 'new_artist', 'T', 'a', 'A', '[]', 1.0, 0, 1.0),
                        ('u2', 'rg', 0, 'source_pick', 'T', 'a', 'A', '[]', 0.0, NULL, 0.0);
             INSERT INTO catalog_discover_candidate_paths (user_id, release_group_mbid_lower,
                 path_no, kind, source, fetched_at, artist_mbid, artist_name, artist_plays,
                 artist_weight, artist_albums_owned, link_strength, link_rank, link_of,
                 named_by_labs, named_by_lastfm, known_credit_mbid, link_closest_new)
                 VALUES ('u1', 'rg', 0, 'seed', 'listenbrainz_labs', 5, 's', 'S', 3, 1.5, 1,
                     0.5, 1, 100, 1, 1, 'k', 1),
                        ('u2', 'rg', 0, 'source', 'listenbrainz', 6, NULL, NULL, NULL, NULL,
                     NULL, NULL, NULL, NULL, 0, 0, NULL, 0);",
        )
        .unwrap();
    let path_columns = "rowid, user_id, release_group_mbid_lower, path_no, kind, source, \
        fetched_at, artist_mbid, artist_name, artist_plays, artist_weight, artist_albums_owned, \
        link_strength, link_rank, link_of, named_by_labs, named_by_lastfm, known_credit_mbid, \
        link_closest_new";
    let fetches = table_rows(&connection, "catalog_fact_fetches", "rowid, *");
    let paths = table_rows(
        &connection,
        "catalog_discover_candidate_paths",
        path_columns,
    );
    let rebuilt = ["catalog_fact_fetches", "catalog_discover_candidate_paths"];
    let mut before_schema = schema_rows(&connection);
    before_schema.retain(|(_, _, table, _)| !rebuilt.contains(&table.as_str()));
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 181);
    assert_eq!(
        table_rows(&connection, "catalog_fact_fetches", "rowid, *"),
        fetches,
        "every fetch row carries across"
    );
    assert_eq!(
        table_rows(
            &connection,
            "catalog_discover_candidate_paths",
            path_columns
        ),
        paths,
        "every path carries across"
    );
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM catalog_discover_candidate_paths \
             WHERE fact_role IS NOT NULL OR via_mbid IS NOT NULL OR via_name IS NOT NULL \
             OR fact_artist_name IS NOT NULL"
        ),
        0,
        "no path was a band link"
    );
    assert_eq!(
        texts(
            &connection,
            "SELECT name FROM sqlite_master WHERE type = 'index' \
             AND tbl_name = 'catalog_fact_fetches' AND name NOT LIKE 'sqlite_%' ORDER BY name",
            []
        ),
        ["catalog_fact_fetches_due", "catalog_fact_fetches_read"]
    );
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM catalog_band_links"),
        0
    );
    let added = "catalog_band_links";
    let mut after_schema = schema_rows(&connection);
    for (_, name, table, sql) in &after_schema {
        if (rebuilt.contains(&table.as_str()) || table == added) && name == table {
            assert!(
                sql.as_deref().is_some_and(|sql| sql.ends_with("STRICT")),
                "{name}: {sql:?}"
            );
        }
    }
    after_schema.retain(|(_, _, table, _)| !rebuilt.contains(&table.as_str()) && table != added);
    assert_eq!(after_schema, before_schema, "nothing else changes");

    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             INSERT INTO catalog_fact_fetches (artist_mbid, kind, source, outcome, fetched_at,
                 due_at, read_at) VALUES ('a', 'band_links', 'musicbrainz', 'found', 8, 9, 8);
             INSERT INTO catalog_band_links (artist_mbid, position, kind, direction,
                 linked_mbid, linked_name, ended)
                 VALUES ('a', 0, 'member_of_band', 'backward', 'm', 'M', 0),
                        ('a', 1, 'subgroup', 'forward', 'g', 'G', 1);
             INSERT INTO catalog_discover_candidate_paths (user_id, release_group_mbid_lower,
                 path_no, kind, source, fetched_at, artist_mbid, artist_name, artist_plays,
                 artist_weight, artist_albums_owned, named_by_labs, named_by_lastfm,
                 fact_role, via_mbid, via_name, fact_artist_name)
                 VALUES ('u1', 'rg', 1, 'fact', 'musicbrainz', 8, 's', 'S', 3, 1.5, 1, 0, 0,
                     'shared_member', 'm', 'M', 'A'),
                        ('u2', 'rg', 1, 'fact', 'musicbrainz', 8, 's', 'S', 3, 1.5, 1, 0, 0,
                     'member', NULL, NULL, 'A');",
        )
        .expect("band links and their paths are stored");
    for refused in [
        "INSERT INTO catalog_fact_fetches (artist_mbid, kind, source, due_at, read_at) \
         VALUES ('a', 'labels', 'musicbrainz', 1, 1)",
        "INSERT INTO catalog_band_links (artist_mbid, position, kind, direction, linked_mbid, \
         linked_name, ended) VALUES ('a', 2, 'married', 'forward', 'x', 'X', 0)",
        "INSERT INTO catalog_band_links (artist_mbid, position, kind, direction, linked_mbid, \
         linked_name, ended) VALUES ('a', 2, 'founder', 'up', 'x', 'X', 0)",
        "INSERT INTO catalog_band_links (artist_mbid, position, kind, direction, linked_mbid, \
         linked_name, ended) VALUES ('a', 2, 'founder', 'forward', 'x', 'X', 2)",
        "INSERT INTO catalog_discover_candidate_paths (user_id, release_group_mbid_lower, \
         path_no, kind, source, named_by_labs, named_by_lastfm, fact_role) \
         VALUES ('u1', 'rg', 2, 'fact', 'musicbrainz', 0, 0, 'friend')",
        "INSERT INTO catalog_discover_candidate_paths (user_id, release_group_mbid_lower, \
         path_no, kind, source, named_by_labs, named_by_lastfm) \
         VALUES ('u1', 'rg', 2, 'fact', 'data_file', 0, 0)",
        "INSERT INTO catalog_discover_candidate_paths (user_id, release_group_mbid_lower, \
         path_no, kind, source, named_by_labs, named_by_lastfm, fact_role, via_mbid) \
         VALUES ('u1', 'rg', 2, 'fact', 'musicbrainz', 0, 0, 'shared_member', 'm')",
        "INSERT INTO catalog_discover_candidate_paths (user_id, release_group_mbid_lower, \
         path_no, kind, source, named_by_labs, named_by_lastfm) \
         VALUES ('u1', 'none', 0, 'fact', 'musicbrainz', 0, 0)",
    ] {
        assert!(connection.execute_batch(refused).is_err(), "{refused}");
    }
    connection
        .execute("DELETE FROM auth_users WHERE id = 'u1'", [])
        .unwrap();
    assert_eq!(
        texts(
            &connection,
            "SELECT user_id || ' ' || kind FROM catalog_discover_candidate_paths ORDER BY kind",
            []
        ),
        ["u2 fact", "u2 source"],
        "an account's paths go with it, and only its own"
    );
}

/// 0182 adds a person's Discover depth and the depth a pool was ordered and
/// a set dealt at. Everyone kept reads as next door and every pool build and
/// set kept has none; a value outside the three is refused, and nothing
/// else changes.
#[test]
fn discover_depth_upgrade_reads_everyone_as_next_door() {
    let dir = ScratchDir::new("discover-depth-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 182)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at)
                 VALUES ('u1', 'One', 1), ('u2', 'Two', 1);
             INSERT INTO catalog_discover_prefs (user_id, set_day, updated_at)
                 VALUES ('u1', 'monday', 5);
             INSERT INTO catalog_weekly_sets (user_id, week_start_at, built_at, short_reason,
                 plays_counted, seeds, shelf_artists, shelf_albums, linked, tastes)
                 VALUES ('u1', 1, 2, NULL, 3, 1, 0, 0, 0, '{}'),
                        ('u2', 1, 2, 'rest_known', 3, 1, 0, 0, 0, '{}');
             INSERT INTO catalog_discover_pool_builds (user_id, built_at, incomplete,
                 waiting_for, seeds_used, neighbours_found, known_left_out, hubs_left_out,
                 artists_ranked, artists_without_album, new_artist_candidates,
                 source_pick_candidates, gap_candidates, shelf_candidates, fresh_candidates,
                 thread_candidates)
                 VALUES ('u1', 7, 0, '[]', 1, 1, 0, NULL, 1, 0, 1, 0, 0, 0, 0, 0);",
        )
        .unwrap();
    let prefs = table_rows(&connection, "catalog_discover_prefs", "rowid, *");
    let sets = table_rows(&connection, "catalog_weekly_sets", "rowid, *");
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 182);
    assert_eq!(
        texts(
            &connection,
            "SELECT user_id || ' ' || set_day || ' ' || depth FROM catalog_discover_prefs",
            []
        ),
        ["u1 monday next_door"],
        "a kept person reads as next door"
    );
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM catalog_weekly_sets WHERE depth IS NULL"
        ),
        2,
        "a kept set has no depth"
    );
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM catalog_discover_pool_builds WHERE depth IS NULL"
        ),
        1,
        "a kept pool build has no depth"
    );
    let columns = "rowid, user_id, set_day, updated_at, history_wait_from_at";
    assert_eq!(
        table_rows(&connection, "catalog_discover_prefs", columns),
        prefs,
        "the prefs carry across"
    );
    let columns = "rowid, user_id, week_start_at, built_at, short_reason, plays_counted, \
         history_from_at, history_to_at, seeds, neighbours_found, known_left_out, hubs_left_out, \
         shelf_artists, shelf_albums, linked, tastes";
    assert_eq!(
        table_rows(&connection, "catalog_weekly_sets", columns),
        sets,
        "the sets carry across"
    );
    connection
        .execute_batch(
            "INSERT INTO catalog_discover_prefs (user_id, updated_at) VALUES ('u2', 1);
             UPDATE catalog_discover_prefs SET depth = 'far_out' WHERE user_id = 'u1';
             UPDATE catalog_weekly_sets SET depth = 'home_ground' WHERE user_id = 'u2';",
        )
        .expect("the three depths are stored");
    assert_eq!(
        texts(
            &connection,
            "SELECT depth FROM catalog_discover_prefs ORDER BY user_id",
            []
        ),
        ["far_out", "next_door"],
        "no depth chosen is next door"
    );
    for refused in [
        "UPDATE catalog_discover_prefs SET depth = 'deeper'",
        "UPDATE catalog_discover_prefs SET depth = NULL",
        "UPDATE catalog_weekly_sets SET depth = 'deeper'",
        "UPDATE catalog_discover_pool_builds SET depth = 'deeper'",
    ] {
        assert!(connection.execute_batch(refused).is_err(), "{refused}");
    }
}

/// 0183 adds `library_sound_analyses`, empty on a database that already
/// holds tracks, and changes nothing else. A row goes with its track; an
/// analysed row needs its 800-byte vector and 50 tag bytes, any other
/// outcome has neither, and one track holds a row per analysis version.
#[test]
fn sound_analyses_upgrade_adds_one_empty_table() {
    let dir = ScratchDir::new("sound-analyses-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 183)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    connection
        .execute_batch(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_id, grouping_source, created_at, updated_at)
             VALUES ('a', 'r', 'k', 'A', 'a', '00000000-0000-4000-8000-000000000002',
                 'automatic', 1, 1);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path,
                 relative_path, path_hash, file_size_bytes, file_mtime_ns,
                 stat_revision, title, title_folded, album_title, album_title_folded,
                 file_format, ingest_source, imported_at, membership_source)
             VALUES ('t', 'a', 'r', '/m/t', 't', 't', 1, 1, '1:1', 'T', 't', 'A', 'a',
                 'flac', 'scan', 1, 'automatic');",
        )
        .unwrap();
    let tracks = table_rows(&connection, "local_tracks", "rowid, *");
    let before = schema_rows(&connection);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 183);
    let mut after = schema_rows(&connection);
    assert!(
        before.iter().all(|row| after.contains(row)),
        "nothing else changes"
    );
    after.retain(|row| !before.contains(row));
    assert_eq!(
        after
            .iter()
            .map(|(kind, name, table, _)| (kind.as_str(), name.as_str(), table.as_str()))
            .collect::<Vec<_>>(),
        [
            (
                "index",
                "sqlite_autoindex_library_sound_analyses_1",
                "library_sound_analyses"
            ),
            ("table", "library_sound_analyses", "library_sound_analyses"),
        ]
    );
    assert!(
        after[1]
            .3
            .as_deref()
            .is_some_and(|sql| sql.ends_with("STRICT")),
        "{:?}",
        after[1].3
    );
    assert_eq!(table_rows(&connection, "local_tracks", "rowid, *"), tracks);
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM library_sound_analyses"),
        0,
        "the table starts empty"
    );

    let columns = "(local_track_id, analysis_version, stat_revision, model, outcome, \
                   vector, tags, analysed_seconds, analysed_at)";
    connection
        .execute_batch(&format!(
            "PRAGMA foreign_keys = ON;
             INSERT INTO library_sound_analyses {columns}
             VALUES ('t', 1, '1:1', 'MSD_musicnn', 'analysed', zeroblob(800), zeroblob(50),
                 240.0, 1);
             INSERT INTO library_sound_analyses {columns}
             VALUES ('t', 2, '1:1', 'MSD_musicnn', 'undecodable', NULL, NULL, 0.0, 1);"
        ))
        .unwrap();
    for refused in [
        "('t', 3, '1:1', 'MSD_musicnn', 'analysed', NULL, zeroblob(50), 1.0, 1)",
        "('t', 3, '1:1', 'MSD_musicnn', 'analysed', zeroblob(800), NULL, 1.0, 1)",
        "('t', 3, '1:1', 'MSD_musicnn', 'analysed', zeroblob(799), zeroblob(50), 1.0, 1)",
        "('t', 3, '1:1', 'MSD_musicnn', 'too_short', zeroblob(800), zeroblob(50), 1.0, 1)",
        "('t', 3, '1:1', 'MSD_musicnn', 'unreadable', NULL, NULL, 1.0, 1)",
        "('t', 1, '1:1', 'MSD_musicnn', 'over_time', NULL, NULL, 1.0, 1)",
    ] {
        assert!(
            connection
                .execute(
                    &format!("INSERT INTO library_sound_analyses {columns} VALUES {refused}"),
                    []
                )
                .is_err(),
            "{refused}"
        );
    }
    connection
        .execute("DELETE FROM local_tracks WHERE id = 't'", [])
        .unwrap();
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM library_sound_analyses"),
        0,
        "deleting the track deletes its rows"
    );
}

/// 0184 adds the Daily Mixes' two tables, empty, and rebuilds the page
/// cache without its mixes memo: Home's rows and a Discover page that does
/// not name the mixes are copied with their rowids; the memo and a Discover
/// page holding the mixes in their old shape go. A person's mixes go with
/// their account, a mix's tracks with their mix, and a track is a library
/// track or a new one with its reason and album, never both.
#[test]
fn daily_mixes_upgrade_adds_two_tables_and_drops_the_memo() {
    let dir = ScratchDir::new("daily-mixes-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 184)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    let page = |sections: &str| {
        format!(
            r#"{{"page": {{"sections": [{sections}], "section_states": [],
                "weekly_set_enabled": true, "service_prompts": [], "genre_artwork": {{}},
                "genre_artwork_schema_version": "v2", "refreshing": false}},
                "skipped": []}}"#
        )
    };
    let radio = r#"{"key": "radio_sections", "zone": "made_for_you",
        "content": {"shape": "shelves", "shelves": []}}"#;
    let mixes = r#"{"key": "daily_mixes", "zone": "made_for_you",
        "content": {"shape": "shelves", "shelves": []}}"#;
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1),
                 ('u2', 'Two', 1);",
        )
        .unwrap();
    for (user, kind, payload) in [
        ("u1", "discover", page(radio)),
        ("u2", "discover", page(&format!("{radio}, {mixes}"))),
        (
            "u1",
            "home",
            r#"{"sections": [], "skipped": []}"#.to_owned(),
        ),
        ("u1", "daily_mixes", "[]".to_owned()),
    ] {
        connection
            .execute(
                "INSERT INTO catalog_cached_pages (user_id, page, source, listenbrainz,
                     lastfm, payload, built_at) VALUES (?1, ?2, 'source', 1, 0,
                     CAST(?3 AS BLOB), 5)",
                rusqlite::params![user, kind, payload],
            )
            .unwrap();
    }
    let columns = "rowid, user_id, page, source, listenbrainz, lastfm, \
        CAST(payload AS TEXT), built_at";
    // In insert order: u1's Discover page and Home.
    let kept: Vec<String> = table_rows(&connection, "catalog_cached_pages", columns)
        .into_iter()
        .enumerate()
        .filter(|(at, _)| [0, 2].contains(at))
        .map(|(_, row)| row)
        .collect();
    let before = schema_rows(&connection);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch("PRAGMA foreign_keys = ON")
        .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 184);
    assert_eq!(
        table_rows(&connection, "catalog_cached_pages", columns),
        kept
    );
    let others = |rows: &[(String, String, String, Option<String>)]| {
        rows.iter()
            .filter(|(_, _, table, _)| {
                ![
                    "catalog_cached_pages",
                    "catalog_mixes",
                    "catalog_mix_tracks",
                ]
                .contains(&table.as_str())
            })
            .cloned()
            .collect::<Vec<_>>()
    };
    let after = schema_rows(&connection);
    assert_eq!(others(&after), others(&before), "nothing else changes");
    for table in [
        "catalog_cached_pages",
        "catalog_mixes",
        "catalog_mix_tracks",
    ] {
        let sql = after
            .iter()
            .find(|(kind, name, _, _)| kind == "table" && name == table)
            .and_then(|(_, _, _, sql)| sql.clone())
            .unwrap();
        assert!(sql.ends_with("STRICT"), "{sql}");
    }
    assert!(
        after
            .iter()
            .any(|(_, name, _, sql)| name == "catalog_cached_pages"
                && sql
                    .as_deref()
                    .is_some_and(|sql| sql.contains("CHECK (page IN ('discover', 'home'))"))),
        "the memo's kind is gone from the CHECK"
    );
    for table in ["catalog_mixes", "catalog_mix_tracks"] {
        assert_eq!(
            scalar(&connection, &format!("SELECT COUNT(*) FROM {table}")),
            0,
            "{table} starts empty"
        );
    }

    let mix = |id: &str, user: &str| {
        format!(
            "INSERT INTO catalog_mixes (id, user_id, mix_no, day, built_at, name,
                 group_anchor_mbid, named_artists, yours_count, new_count)
             VALUES ('{id}', '{user}', 0, '2026-11-28', 1, 'A and more', 'a', '[]', 1, 1)"
        )
    };
    let track = |mix: &str, position: i64, values: &str| {
        format!(
            "INSERT INTO catalog_mix_tracks (mix_id, position, kind, local_track_id,
                 recording_mbid, release_group_mbid, title, artist_name, artist_mbid,
                 album_title, reason)
             VALUES ('{mix}', {position}, {values})"
        )
    };
    connection
        .execute_batch(&format!(
            "{}; {}; {}; {};",
            mix("m1", "u1"),
            mix("m2", "u2"),
            track(
                "m1",
                0,
                "'artist', 't1', NULL, NULL, 'T', 'A', NULL, NULL, NULL"
            ),
            track(
                "m1",
                1,
                "'new', NULL, 'r', 'g', 'N', 'B', 'b', 'Album', '{}'"
            ),
        ))
        .unwrap();
    for refused in [
        mix("m3", "nobody"),
        track(
            "m2",
            0,
            "'new', 't1', 'r', 'g', 'N', 'B', 'b', 'Album', '{}'",
        ),
        track(
            "m2",
            0,
            "'new', NULL, 'r', 'g', 'N', 'B', 'b', 'Album', NULL",
        ),
        track(
            "m2",
            0,
            "'new', NULL, 'r', NULL, 'N', 'B', 'b', 'Album', '{}'",
        ),
        track(
            "m2",
            0,
            "'sound', NULL, NULL, NULL, 'T', 'A', NULL, NULL, NULL",
        ),
        track(
            "m2",
            0,
            "'sound', 't1', NULL, NULL, 'T', 'A', NULL, NULL, '{}'",
        ),
        track(
            "m2",
            0,
            "'played', 't1', NULL, NULL, 'T', 'A', NULL, NULL, NULL",
        ),
        track(
            "gone",
            0,
            "'artist', 't1', NULL, NULL, 'T', 'A', NULL, NULL, NULL",
        ),
    ] {
        assert!(connection.execute_batch(&refused).is_err(), "{refused}");
    }
    connection
        .execute("DELETE FROM auth_users WHERE id = 'u1'", [])
        .unwrap();
    assert_eq!(
        texts(&connection, "SELECT user_id FROM catalog_mixes", []),
        ["u2"],
        "an account's mixes go with it"
    );
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM catalog_mix_tracks"),
        0,
        "a mix's tracks go with it"
    );
}

/// 0185 adds whether Discover keeps playlists for a person's apps. Everyone
/// kept reads as on, a new row is on unless it says otherwise, a value but
/// 0 or 1 is refused, and the prefs carry across.
#[test]
fn discover_app_playlists_upgrade_reads_everyone_as_on() {
    let dir = ScratchDir::new("discover-app-playlists-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 185)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at)
                 VALUES ('u1', 'One', 1), ('u2', 'Two', 1);
             INSERT INTO catalog_discover_prefs (user_id, set_day, depth, updated_at)
                 VALUES ('u1', 'monday', 'far_out', 5);",
        )
        .unwrap();
    let prefs = table_rows(&connection, "catalog_discover_prefs", "rowid, *");
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 185);
    let columns = "rowid, user_id, set_day, updated_at, history_wait_from_at, depth";
    assert_eq!(
        table_rows(&connection, "catalog_discover_prefs", columns),
        prefs,
        "the prefs carry across"
    );
    connection
        .execute_batch(
            "INSERT INTO catalog_discover_prefs (user_id, updated_at, app_playlists)
                 VALUES ('u2', 1, 0);",
        )
        .expect("a switch turned off is stored");
    assert_eq!(
        texts(
            &connection,
            "SELECT user_id || ' ' || app_playlists FROM catalog_discover_prefs ORDER BY user_id",
            []
        ),
        ["u1 1", "u2 0"],
        "a kept person reads as on"
    );
    for refused in [
        "UPDATE catalog_discover_prefs SET app_playlists = 2",
        "UPDATE catalog_discover_prefs SET app_playlists = NULL",
    ] {
        assert!(connection.execute_batch(refused).is_err(), "{refused}");
    }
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
/// ON DELETE action, the list names no other key, and no key sets an
/// ON UPDATE action.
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
            assert_eq!(
                on_update,
                "NO ACTION",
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
    for line in include_str!("../../table-owners.txt")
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

/// Every table with a column whose name ends in `user_id` is named once in
/// `server/forget-coverage.txt` as forgotten, kept with its reason, or
/// not personal, and the list names no other table: a new table about a
/// person fails here until it says what "Forget my history" does to it.
#[test]
fn every_personal_table_says_what_forget_does() {
    let mut listed = BTreeMap::new();
    for line in include_str!("../../forget-coverage.txt")
        .lines()
        .map(str::trim)
    {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, rest) = line.split_once(' ').unwrap_or((line, ""));
        let (class, reason) = rest.split_once(':').unwrap_or((rest, ""));
        let class = class.trim();
        assert!(
            ["forgotten", "kept", "not_personal"].contains(&class),
            "{name}: `{class}` is not forgotten, kept or not_personal"
        );
        assert_eq!(
            class == "kept",
            !reason.trim().is_empty(),
            "{name}: a kept table gives its reason, and only a kept one"
        );
        assert!(
            listed.insert(name, class).is_none(),
            "{name} is listed twice"
        );
    }
    let connection = migrated();
    let personal: Vec<String> = table_names(&connection)
        .into_iter()
        .filter(|table| {
            column_names(&connection, table)
                .iter()
                .any(|column| column.ends_with("user_id"))
        })
        .collect();
    let unlisted: Vec<&String> = personal
        .iter()
        .filter(|table| !listed.contains_key(table.as_str()))
        .collect();
    assert!(
        unlisted.is_empty(),
        "not in forget-coverage.txt: {unlisted:?}"
    );
    let stray: Vec<&&str> = listed
        .keys()
        .filter(|name| !personal.iter().any(|table| table == *name))
        .collect();
    assert!(
        stray.is_empty(),
        "listed but no such table with a user_id column: {stray:?}"
    );
}

/// Every foreign key has an index whose leading columns are the key's
/// columns: without one, deleting or rekeying a parent row scans the
/// child table once per row. A primary key or unique index counts; a
/// partial index counts only when it leaves out just the rows whose
/// leading column is null, which no parent's lookup reads.
#[test]
fn every_foreign_key_is_indexed() {
    let connection = migrated();
    let mut unindexed = Vec::new();
    for table in table_names(&connection) {
        let keys: Vec<(i64, String)> = connection
            .prepare("SELECT id, \"from\" FROM pragma_foreign_key_list(?1) ORDER BY id, seq")
            .unwrap()
            .query_map([&table], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        if keys.is_empty() {
            continue;
        }
        let mut by_key: BTreeMap<i64, Vec<String>> = BTreeMap::new();
        for (id, column) in keys {
            by_key.entry(id).or_default().push(column);
        }
        let indexes: Vec<(String, bool)> = connection
            .prepare("SELECT name, partial FROM pragma_index_list(?1)")
            .unwrap()
            .query_map([&table], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let mut leading = Vec::new();
        for (index, partial) in indexes {
            let columns: Vec<String> = connection
                .prepare("SELECT name FROM pragma_index_info(?1) ORDER BY seqno")
                .unwrap()
                .query_map([&index], |row| row.get::<_, Option<String>>(0))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
                .into_iter()
                .flatten()
                .collect();
            if partial {
                let text = texts(
                    &connection,
                    "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = ?1",
                    [&index],
                )
                .concat()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase();
                let not_null = columns
                    .first()
                    .is_some_and(|first| text.ends_with(&format!("where {first} is not null")));
                if !not_null {
                    continue;
                }
            }
            leading.push(columns);
        }
        // An INTEGER PRIMARY KEY is the rowid and has no index of its own.
        leading.push(texts(
            &connection,
            "SELECT name FROM pragma_table_info(?1) WHERE pk = 1 AND upper(type) = 'INTEGER' \
             AND (SELECT COUNT(*) FROM pragma_table_info(?1) WHERE pk > 0) = 1",
            [&table],
        ));
        for columns in by_key.into_values() {
            let mut wanted = columns.clone();
            wanted.sort();
            let covered = leading.iter().any(|index| {
                index.len() >= wanted.len() && {
                    let mut head = index[..wanted.len()].to_vec();
                    head.sort();
                    head == wanted
                }
            });
            if !covered {
                unindexed.push(format!("{table}({})", columns.join(", ")));
            }
        }
    }
    assert!(
        unindexed.is_empty(),
        "foreign keys with no index:\n{}",
        unindexed.join("\n")
    );
}

/// A state column and the values its CHECK must list, read from the enum
/// that reads and writes it.
struct StateColumn {
    table: &'static str,
    column: &'static str,
    values: Vec<&'static str>,
}

fn state<T: Copy>(
    table: &'static str,
    column: &'static str,
    all: &[T],
    text: fn(T) -> &'static str,
) -> StateColumn {
    StateColumn {
        table,
        column,
        values: all.iter().map(|value| text(*value)).collect(),
    }
}

/// Every state column held to its enum.
#[rustfmt::skip]
fn state_columns() -> Vec<StateColumn> {
    use droppedneedle::appearance::{CssThemeVisibility, ThemeChoice, TrackPopularityFlames};
    use droppedneedle::cards::models::{
        CardFeedFormat, CardStock, CustomCardKind, CustomCardScope, CustomCardSource,
    };
    use droppedneedle::layouts::models::WidgetWidth;
    use droppedneedle_acquire::dispatch::DispatchOrigin;
    use droppedneedle_acquire::downloads::landing_rows::ImportOutcome;
    use droppedneedle_acquire::downloads::quarantine::QuarantineReason;
    use droppedneedle_acquire::downloads::state::{AttemptDisposition, AttemptState, TaskStatus};
    use droppedneedle_acquire::drop_import::store::{DropItemStatus, DropJobSource, DropJobStatus};
    use droppedneedle_acquire::held::store::{EntryOrigin, EntryState, FileState, HeldRoot};
    use droppedneedle_acquire::reason::Reason;
    use droppedneedle_acquire::requests::batches::models::{BatchOutcome, BatchSource};
    use droppedneedle_acquire::requests::ledger::{ApprovalState, RequestStatus, WatchKind, WatchState};
    use droppedneedle_acquire::requests::models::RequestKind;
    use droppedneedle_acquire::search_jobs::store::JobStatus;
    use droppedneedle_acquire::spotify_sync::models::{SyncFailure, SyncHold};
    use droppedneedle_auth::federated::password_import::HashScheme;
    use droppedneedle_auth::session::store::SessionKind;
    use droppedneedle_auth::users::models::{ApiKeyScope, LibraryMode};
    use droppedneedle_library::holdings::HoldingState;
    use droppedneedle_auth::users::roles::Role;
    use droppedneedle_catalog::collections::models::{AlbumPick, FiledKind, SourceAlbumKind};
    use droppedneedle_catalog::collections::rotation::RotationIdea;
    use droppedneedle_catalog::collections::store::favorites::FavoriteKind;
    use droppedneedle_catalog::collections::store::ratings::RatedKind;
    use droppedneedle_catalog::concerts::matching::{Confidence, MatchBasis};
    use droppedneedle_catalog::concerts::models::{ConcertStatus, EventSource};
    use droppedneedle_catalog::concerts::store::CheckOutcome;
    use droppedneedle_catalog::discover::cache::PageKind;
    use droppedneedle_catalog::discover::engine::candidate::{BandLinkRole, CandidateKind, PathKind, PathSource};
    use droppedneedle_catalog::discover::listening::band_links::{BandLinkKind, LinkDirection};
    use droppedneedle_catalog::discover::engine::taste::Trend;
    use droppedneedle_catalog::discover::feedback::{FeedbackKind, FeedbackTarget};
    use droppedneedle_catalog::discover::facts::{FactKind, FactSource, ListSource, MeteredSource, Outcome};
    use droppedneedle_catalog::discover::models::{MixTrackKind, TimeMixTrackKind, TimeSlot};
    use droppedneedle_catalog::discover::record::MadeFrom;
    use droppedneedle_catalog::discover::tunings::TuningKind;
    use droppedneedle_catalog::discover::engine::weekly::{Depth, SetDay, ShortReason};
    use droppedneedle_catalog::discover::scheduler::Feature;
    use droppedneedle_compat::jellyfin::ids::IdKind;
    use droppedneedle_compat::shares::ShareKind;
    use droppedneedle_kernel::events::JamPersonState;
    use droppedneedle_kernel::jobs::queue::State as QueueState;
    use droppedneedle_kernel::layouts::PageKey;
    use droppedneedle_kernel::runtime_config::ingest::IngestOutcome;
    use droppedneedle_library::activity::store::EventStream;
    use droppedneedle_library::catalog_actions::ActionKind;
    use droppedneedle_library::contrib::models::{
        AttemptState as IdentificationAttemptState, ContributionState, ResultSource,
    };
    use droppedneedle_library::corrections::models::{
        AlbumAliasKind, ArtistAliasKind, MergeCandidateState,
    };
    use droppedneedle_library::identify::artist_links::{CreditState, ProofSubject};
    use droppedneedle_library::identify::merged_ids::CheckState;
    use droppedneedle_library::identify::models::{
        FingerprintState, IdentifyKind, JobState, MatchFlagState, ReviewState,
    };
    use droppedneedle_library::identity::DecisionSource;
    use droppedneedle_library::identity::remap::RemapOrigin;
    use droppedneedle_library::jobs::models::Control;
    use droppedneedle_library::loudness::LoudnessOutcome;
    use droppedneedle_library::sound::{CuratedSoundTag, SoundOutcome};
    use droppedneedle_library::jobs::{
        ControlRequest, ManagementPhase, OperationKind, OperationState, WorkState,
    };
    use droppedneedle_library::management::models::{
        Eligibility, JobMode, Origin, OverrideMode, TagScope,
    };
    use droppedneedle_library::management::takeover::Cause;
    use droppedneedle_library::publish::OutputKind;
    use droppedneedle_library::publish::journal::{JournalKind, JournalState, MgmtState};
    use droppedneedle_library::publish::snapshots::BlobOwner;
    use droppedneedle_library::repairs::models::{FindingState, Phase as RepairPhase, Purpose};
    use droppedneedle_library::scan::RevisionKind;
    use droppedneedle_library::scan::models::{
        ArtistKind, ArtworkSource, Availability, EffectivePolicy, EndPassName, GenreSource, GroupingSource,
        InventoryState, Phase as StartedPhase, RequestedControl, ScanKind, ScanPhase, ScanState, ScanTrigger, ScopeDiscoveryState, TagProvenance, Verdict,
    };
    use droppedneedle_library::scan::sqlite_store::retag_pairs::{RetagPairReason, RetagPairState};
    use droppedneedle_library::tags::lyrics::LyricsSource;
    use droppedneedle_media::history::{HistoryImportSource, HistoryImportState};
    use droppedneedle_media::playback::events::{PlayClient, PlayEnd, PlayOrigin, PlaySource};
    use droppedneedle_media::playback::forwarding::Service as ScrobbleService;
    use droppedneedle_media::playback::ports::Visibility;
    use droppedneedle_media::scrobblers::models::ScrobblerProblem;
    use droppedneedle_media::remotes::folders::FolderMode;
    use droppedneedle_tool::export::sections::{LinkMode, RefKind};
    use droppedneedle_tool::import::report::ExitCode;

    vec![
        // acquire
        state("acquire_discovery_batch_items", "outcome", &BatchOutcome::ALL, BatchOutcome::as_str),
        state("acquire_discovery_batches", "made_from", &MadeFrom::ALL, MadeFrom::as_str),
        state("acquire_discovery_batches", "request_kind", &RequestKind::ALL, RequestKind::as_str),
        state("acquire_discovery_batches", "source", &BatchSource::ALL, BatchSource::as_str),
        state("acquire_held_entries", "origin", &EntryOrigin::ALL, EntryOrigin::as_str),
        state("acquire_held_entries", "state", &EntryState::ALL, EntryState::as_str),
        state("acquire_held_files", "reason", &Reason::HELD, Reason::code),
        state("acquire_held_files", "root", &HeldRoot::ALL, HeldRoot::as_str),
        state("acquire_held_files", "state", &FileState::ALL, FileState::as_str),
        state("acquire_playlist_syncs", "failure", &SyncFailure::ALL, SyncFailure::as_str),
        state("acquire_playlist_syncs", "grant_state", &ApprovalState::ALL, ApprovalState::as_str),
        state("acquire_playlist_syncs", "hold", &SyncHold::ALL, SyncHold::as_str),
        state("auto_download_approvals", "state", &ApprovalState::ALL, ApprovalState::as_str),
        state("download_attempts", "disposition", &AttemptDisposition::ALL, AttemptDisposition::as_str),
        state("download_attempts", "state", &AttemptState::ALL, AttemptState::as_str),
        state("download_import_decisions", "outcome", &ImportOutcome::ALL, ImportOutcome::as_str),
        state("download_quarantine", "reason", &QuarantineReason::ALL, QuarantineReason::as_str),
        state("download_tasks", "origin", &DispatchOrigin::ALL, DispatchOrigin::as_str),
        state("download_tasks", "status", &TaskStatus::ALL, TaskStatus::as_str),
        state("drop_import_items", "status", &DropItemStatus::ALL, DropItemStatus::as_str),
        state("drop_import_jobs", "status", &DropJobStatus::ALL, DropJobStatus::as_str),
        state("drop_import_jobs", "source", &DropJobSource::ALL, DropJobSource::as_str),
        state("personal_mix_approvals", "state", &ApprovalState::ALL, ApprovalState::as_str),
        state("request_history", "origin", &DispatchOrigin::ALL, DispatchOrigin::as_str),
        state("request_history", "request_kind", &RequestKind::ALL, RequestKind::as_str),
        state("request_history", "status", &RequestStatus::ALL, RequestStatus::as_str),
        state("request_history_requesters", "made_from", &MadeFrom::ALL, MadeFrom::as_str),
        state("search_jobs", "status", &JobStatus::ALL, JobStatus::as_str),
        state("wanted_watches", "kind", &WatchKind::ALL, WatchKind::as_str),
        state("wanted_watches", "state", &WatchState::ALL, WatchState::as_str),
        // catalog
        state("catalog_artist_event_checks", "last_status", &CheckOutcome::ALL, CheckOutcome::as_str),
        state("catalog_artist_event_checks", "source", &EventSource::ALL, EventSource::as_str),
        state("catalog_artist_event_resolutions", "match_basis", &MatchBasis::ALL, MatchBasis::as_str),
        state("catalog_artist_event_resolutions", "source", &EventSource::ALL, EventSource::as_str),
        state("catalog_artist_event_source_ids", "source", &EventSource::ALL, EventSource::as_str),
        state("catalog_artist_neighbours", "source", &ListSource::ALL, ListSource::as_str),
        state("catalog_background_read_days", "source", &MeteredSource::ALL, MeteredSource::as_str),
        state("catalog_band_links", "direction", &LinkDirection::ALL, LinkDirection::as_str),
        state("catalog_band_links", "kind", &BandLinkKind::ALL, BandLinkKind::as_str),
        state("catalog_cached_pages", "page", &PageKind::ALL, PageKind::as_str),
        state("catalog_mix_tracks", "kind", &MixTrackKind::ALL, MixTrackKind::as_str),
        state("catalog_time_mix_tracks", "kind", &TimeMixTrackKind::ALL, TimeMixTrackKind::as_str),
        state("catalog_time_mixes", "slot", &TimeSlot::ALL, TimeSlot::as_str),
        state("catalog_discover_activity", "feature", &Feature::ALL, Feature::as_str),
        state("catalog_discover_candidate_paths", "fact_role", &BandLinkRole::ALL, BandLinkRole::as_str),
        state("catalog_discover_candidate_paths", "kind", &PathKind::ALL, PathKind::as_str),
        state("catalog_discover_candidate_paths", "source", &PathSource::ALL, PathSource::as_str),
        state("catalog_discover_candidates", "kind", &CandidateKind::ALL, CandidateKind::as_str),
        state("catalog_discover_feedback", "kind", &FeedbackKind::ALL, FeedbackKind::as_str),
        state("catalog_discover_feedback", "made_from", &MadeFrom::ALL, MadeFrom::as_str),
        state("catalog_discover_feedback", "target", &FeedbackTarget::ALL, FeedbackTarget::as_str),
        state("catalog_discover_picks", "feedback_kind", &FeedbackKind::ALL, FeedbackKind::as_str),
        state("catalog_discover_picks", "first_surface", &MadeFrom::ALL, MadeFrom::as_str),
        state("catalog_discover_picks", "requested_from", &MadeFrom::ALL, MadeFrom::as_str),
        state("catalog_discover_pool_builds", "depth", &Depth::ALL, Depth::as_str),
        state("catalog_discover_prefs", "depth", &Depth::ALL, Depth::as_str),
        state("catalog_discover_prefs", "set_day", &SetDay::ALL, SetDay::as_str),
        state("catalog_discover_tunings", "kind", &TuningKind::ALL, TuningKind::as_str),
        state("catalog_fact_fetches", "kind", &FactKind::ALL, FactKind::as_str),
        state("catalog_fact_fetches", "outcome", &Outcome::ALL, Outcome::as_str),
        state("catalog_fact_fetches", "source", &FactSource::ALL, FactSource::as_str),
        state("catalog_jam_people", "state", &JamPersonState::ALL, JamPersonState::as_str),
        state("catalog_live_event_feed", "match_confidence", &Confidence::ALL, Confidence::as_str),
        state("catalog_live_event_feed", "source", &EventSource::ALL, EventSource::as_str),
        state("catalog_live_event_feed", "status", &ConcertStatus::ALL, ConcertStatus::as_str),
        state("catalog_playlist_source_songs", "album_kind", &SourceAlbumKind::ALL, SourceAlbumKind::as_str),
        state("catalog_playlist_source_songs", "album_pick", &AlbumPick::ALL, AlbumPick::as_str),
        state("catalog_playlist_source_songs", "filed_kind", &FiledKind::ALL, FiledKind::as_str),
        state("catalog_rotation_lists", "idea", &RotationIdea::ALL, RotationIdea::as_str),
        state("catalog_taste_groups", "trend", &Trend::ALL, Trend::as_str),
        state("catalog_user_favorites", "item_kind", &FavoriteKind::ALL, FavoriteKind::as_str),
        state("catalog_user_ratings", "item_kind", &RatedKind::ALL, RatedKind::as_str),
        state("media_server_play_counts", "item_kind", &RatedKind::ALL, RatedKind::as_str),
        state("catalog_weekly_sets", "depth", &Depth::ALL, Depth::as_str),
        state("catalog_weekly_sets", "short_reason", &ShortReason::ALL, ShortReason::as_str),
        // compat
        state("compat_jellyfin_ids", "kind", &IdKind::ALL, IdKind::as_str),
        state("compat_shares", "kind", &ShareKind::ALL, ShareKind::as_str),
        // kernel
        state("config_ingests", "outcome", &IngestOutcome::ALL, IngestOutcome::as_str),
        state("durable_jobs", "state", &QueueState::ALL, QueueState::as_str),
        // media
        state("media_history_imports", "source", &HistoryImportSource::ALL, HistoryImportSource::as_str),
        state("media_history_imports", "state", &HistoryImportState::ALL, HistoryImportState::as_str),
        state("media_navidrome_folder_preferences", "mode", &FolderMode::ALL, FolderMode::as_str),
        state("media_playback_events", "came_from", &PlayOrigin::ALL, PlayOrigin::as_str),
        state("media_playback_events", "client", &PlayClient::ALL, PlayClient::as_str),
        state("media_playback_events", "ended_by", &PlayEnd::ALL, PlayEnd::as_str),
        state("media_playback_events", "source", &PlaySource::ALL, PlaySource::as_str),
        state("media_scrobble_status", "service", &ScrobbleService::ALL, ScrobbleService::as_str),
        state("media_scrobbler_links", "problem", &ScrobblerProblem::ALL, ScrobblerProblem::as_str),
        state("user_listening_prefs", "now_playing_visibility", &Visibility::ALL, Visibility::as_str),
        // tool
        state("import_pending_links", "mode", &LinkMode::ALL, LinkMode::as_str),
        state("import_pending_links", "ref_kind", &RefKind::ALL, RefKind::as_str),
        state("import_runs", "exit_code", &ExitCode::ALL, ExitCode::as_str),
        // app
        state("app_card_feeds", "format", &CardFeedFormat::ALL, CardFeedFormat::as_str),
        state("app_custom_cards", "default_width", &WidgetWidth::ALL, WidgetWidth::as_str),
        state("app_custom_cards", "kind", &CustomCardKind::ALL, CustomCardKind::as_str),
        state("app_custom_cards", "scope", &CustomCardScope::ALL, CustomCardScope::as_str),
        state("app_custom_cards", "source_kind", &CustomCardSource::ALL, CustomCardSource::as_str),
        state("app_custom_cards", "stock", &CardStock::ALL, CardStock::as_str),
        state("app_page_layouts", "page", &PageKey::ALL, PageKey::as_str),
        state("app_shared_page_layouts", "page", &PageKey::ALL, PageKey::as_str),
        state("app_user_appearances", "theme", &ThemeChoice::ALL, ThemeChoice::as_str),
        state("app_user_appearances", "track_popularity_flames", &TrackPopularityFlames::ALL, TrackPopularityFlames::as_str),
        state("app_css_themes", "visibility", &CssThemeVisibility::ALL, CssThemeVisibility::as_str),
        state("app_notification_targets", "scope", &droppedneedle::notifications::NotificationScope::ALL, droppedneedle::notifications::NotificationScope::as_str),
        state("app_notification_targets", "kind", &droppedneedle::notifications::NotificationKind::ALL, droppedneedle::notifications::NotificationKind::as_str),
        state("app_notification_targets", "last_error_code", &droppedneedle::notifications::DeliveryErrorCode::ALL, droppedneedle::notifications::DeliveryErrorCode::as_str),
        state("app_notification_outbox", "event_kind", &droppedneedle::notifications::NotificationEventKind::ALL, droppedneedle::notifications::NotificationEventKind::as_str),
        // auth
        state("auth_api_keys", "scope", &ApiKeyScope::ALL, ApiKeyScope::as_str),
        state("auth_providers", "hash_scheme", &HashScheme::ALL, |scheme| scheme.as_tag()),
        state("auth_tokens", "session_kind", &SessionKind::ALL, SessionKind::as_str),
        state("auth_users", "library_mode", &LibraryMode::ALL, LibraryMode::as_str),
        state("auth_users", "role", &Role::ALL, Role::as_str),
        // library
        state("library_album_match_state", "state", &MatchFlagState::ALL, MatchFlagState::as_str),
        state("library_album_takeovers", "cause", &Cause::ALL, Cause::as_str),
        state("library_artist_credit_proofs", "subject_kind", &ProofSubject::ALL, ProofSubject::as_str),
        state("library_artist_reconciliation_state", "state", &CreditState::ALL, CreditState::as_str),
        state("library_audio_fingerprint_outcomes", "state", &FingerprintState::ALL, FingerprintState::as_str),
        state("library_catalog_actions", "action_kind", &ActionKind::ALL, ActionKind::as_str),
        state("library_contribution_drafts", "result_source", &ResultSource::ALL, ResultSource::as_str),
        state("library_contribution_drafts", "state", &ContributionState::ALL, ContributionState::as_str),
        state("library_edition_remap_queue", "origin", &RemapOrigin::ALL, RemapOrigin::as_str),
        state("library_event_stream_revisions", "stream_kind", &EventStream::ALL, EventStream::as_str),
        state("library_identification_attempts", "state", &IdentificationAttemptState::ALL, IdentificationAttemptState::as_str),
        state("library_identify_artist_id_checks", "state", &CheckState::ALL, CheckState::as_str),
        state("library_identify_jobs", "kind", &IdentifyKind::ALL, IdentifyKind::as_str),
        state("library_identify_jobs", "state", &JobState::ALL, JobState::as_str),
        state("library_identify_reviews", "state", &ReviewState::ALL, ReviewState::as_str),
        state("library_identity_repair_findings", "state", &FindingState::ALL, FindingState::as_str),
        state("library_loudness_measurements", "outcome", &LoudnessOutcome::ALL, LoudnessOutcome::as_str),
        state("library_sound_analyses", "outcome", &SoundOutcome::ALL, SoundOutcome::as_str),
        state("library_track_sound_tags", "tag_slug", &CuratedSoundTag::ALL, CuratedSoundTag::as_str),
        state("library_management_job_snapshots", "mode", &JobMode::ALL, JobMode::as_str),
        state("library_management_job_snapshots", "origin", &Origin::ALL, Origin::as_str),
        state("library_management_job_snapshots", "phase", &ManagementPhase::ALL, ManagementPhase::as_str),
        state("library_management_overrides", "mode", &OverrideMode::ALL, OverrideMode::as_str),
        state("library_management_overrides", "subject_kind", &TagScope::ALL, TagScope::as_str),
        state("library_management_plan_items", "eligibility", &Eligibility::ALL, Eligibility::as_str),
        state("library_operation_control_idempotency", "control", &Control::ALL, Control::as_str),
        state("library_operation_jobs", "control_request", &ControlRequest::ALL, ControlRequest::as_str),
        state("library_operation_jobs", "kind", &OperationKind::ALL, OperationKind::as_str),
        state("library_operation_jobs", "state", &OperationState::ALL, OperationState::as_str),
        state("library_operation_work", "state", &WorkState::ALL, WorkState::as_str),
        state("library_publish_journal", "commit_as", &MgmtState::ALL, MgmtState::as_str),
        state("library_publish_journal", "kind", &JournalKind::ALL, JournalKind::as_str),
        state("library_publish_journal", "state", &JournalState::ALL, JournalState::as_str),
        state("library_publish_blob_refs", "owner_kind", &BlobOwner::ALL, BlobOwner::as_str),
        state("library_publish_outputs", "kind", &OutputKind::ALL, OutputKind::as_str),
        state("library_repair_snapshots", "phase", &RepairPhase::ALL, RepairPhase::as_str),
        state("library_repair_snapshots", "purpose", &Purpose::ALL, Purpose::as_str),
        state("library_retag_pairs", "reason", &RetagPairReason::ALL, RetagPairReason::as_str),
        state("library_retag_pairs", "state", &RetagPairState::ALL, RetagPairState::as_str),
        state("library_scan_failures", "phase", &StartedPhase::ALL, StartedPhase::as_str),
        state("library_scan_inventory", "comparison_result", &Verdict::ALL, Verdict::as_str),
        state("library_scan_inventory", "effective_policy", &EffectivePolicy::ALL, EffectivePolicy::as_str),
        state("library_scan_inventory", "processing_state", &InventoryState::ALL, InventoryState::as_str),
        state("library_scan_run_scopes", "discovery_state", &ScopeDiscoveryState::ALL, ScopeDiscoveryState::as_str),
        state("library_scan_run_scopes", "effective_policy", &EffectivePolicy::ALL, EffectivePolicy::as_str),
        state("library_scan_runs", "kind", &ScanKind::ALL, ScanKind::as_str),
        state("library_scan_runs", "next_end_pass", &EndPassName::ALL, EndPassName::as_str),
        state("library_scan_runs", "phase", &ScanPhase::ALL, ScanPhase::as_str),
        state("library_scan_runs", "requested_control", &RequestedControl::ALL, RequestedControl::as_str),
        state("library_scan_runs", "resume_phase", &ScanPhase::ALL, ScanPhase::as_str),
        state("library_scan_runs", "state", &ScanState::ALL, ScanState::as_str),
        state("library_scan_runs", "trigger", &ScanTrigger::ALL, ScanTrigger::as_str),
        state("library_user_albums", "state", &HoldingState::ALL, HoldingState::as_str),
        state("local_album_aliases", "kind", &AlbumAliasKind::ALL, AlbumAliasKind::as_str),
        state("local_album_artwork", "source", &ArtworkSource::ALL, ArtworkSource::as_str),
        state("local_album_external_identities", "decision_source", &DecisionSource::ALL, DecisionSource::as_str),
        state("local_albums", "grouping_source", &GroupingSource::ALL, GroupingSource::as_str),
        state("local_artist_aliases", "kind", &ArtistAliasKind::ALL, ArtistAliasKind::as_str),
        state("local_artist_external_identities", "decision_source", &DecisionSource::ALL, DecisionSource::as_str),
        state("local_artist_merge_candidates", "state", &MergeCandidateState::ALL, MergeCandidateState::as_str),
        state("local_artists", "kind", &ArtistKind::ALL, ArtistKind::as_str),
        state("local_track_external_identities", "decision_source", &DecisionSource::ALL, DecisionSource::as_str),
        state("local_track_genres", "source", &GenreSource::ALL, GenreSource::as_str),
        state("local_track_lyrics", "source", &LyricsSource::ALL, LyricsSource::as_str),
        state("local_tracks", "album_artist_provenance", &TagProvenance::ALL, TagProvenance::as_str),
        state("local_tracks", "album_title_provenance", &TagProvenance::ALL, TagProvenance::as_str),
        state("local_tracks", "applied_policy", &EffectivePolicy::ALL, EffectivePolicy::as_str),
        state("local_tracks", "availability", &Availability::ALL, Availability::as_str),
        state("local_tracks", "membership_source", &GroupingSource::ALL, GroupingSource::as_str),
        state("local_tracks", "stat_revision_kind", &RevisionKind::ALL, RevisionKind::as_str),
        state("local_tracks", "title_provenance", &TagProvenance::ALL, TagProvenance::as_str),
        state(
            "catalog_smart_playlists",
            "sort",
            &droppedneedle_catalog::local::rules::SmartPlaylistSort::ALL,
            droppedneedle_catalog::local::rules::SmartPlaylistSort::as_str,
        ),
        state(
            "catalog_smart_playlists",
            "sort_order",
            &droppedneedle_catalog::local::models::ListOrder::ALL,
            droppedneedle_catalog::local::models::ListOrder::as_str,
        ),
    ]
}

/// Why a download source column holds no closed set.
const DOWNLOAD_SOURCE: &str = "a download source; a plugin's is plugin:<name>";

/// State-like TEXT columns not held to an enum, with the reason: they hold
/// something else, or a set with no end.
#[rustfmt::skip]
const NOT_STATE: &[(&str, &str, &str)] = &[
    ("acquire_held_files", "source", DOWNLOAD_SOURCE),
    ("auth_oidc_states", "state", "a random sign-in token"),
    ("auto_download_approvals", "source", "a label for what filed the ask, carried from v2 as written"),
    ("catalog_cached_pages", "source", "the MusicBrainz source's cache namespace"),
    ("catalog_discover_activity", "source", "the MusicBrainz source's cache namespace"),
    ("catalog_user_favorite_names", "item_kind", "its foreign key holds it to catalog_user_favorites"),
    ("download_attempts", "source", DOWNLOAD_SOURCE),
    ("download_quarantine", "source", DOWNLOAD_SOURCE),
    ("download_tasks", "source", DOWNLOAD_SOURCE),
    ("durable_jobs", "kind", "a job kind each area names"),
    ("library_play_history", "source", "where a play was reported from, carried from v2 as written"),
    ("spotify_auth_requests", "state", "a random sign-in token"),
    ("library_management_baselines", "restore_status", "v2's, carried by the upgrade; nothing reads it"),
    ("library_management_blobs", "kind", "v2's, carried by the upgrade; nothing reads it"),
    ("library_management_metadata_snapshots", "entity_kind", "a provider's entity type"),
    ("local_album_artists", "role", "credits carried from v2 keep v2's role names"),
    ("local_album_external_identities", "provider_source_mode", "v2's, carried by the upgrade; nothing reads it"),
    ("local_artist_external_identities", "provider_source_mode", "v2's, carried by the upgrade; nothing reads it"),
    ("local_entity_source_links", "decision_source", "v2's, carried by the upgrade; nothing reads it"),
    ("local_track_artists", "role", "credits carried from v2 keep v2's role names"),
    ("local_track_external_identities", "provider_source_mode", "v2's, carried by the upgrade; nothing reads it"),
    ("local_tracks", "ingest_source", "how a file came in; v2's rows and provenance name their own"),
    ("wanted_seen_candidates", "source", DOWNLOAD_SOURCE),
];

/// Every state column's CHECK lists exactly its enum's values. A column
/// counts as state when it has a `CHECK (column IN (...))` list or is TEXT
/// with a name ending in a state word; each is registered with its enum or
/// exempt with a reason.
#[test]
fn every_state_column_lists_exactly_its_enums_values() {
    let named_state =
        Regex::new(r"(^|_)(state|status|phase|role|kind|mode|source|origin|disposition)$").unwrap();
    // `column NOT IN (...)` matches with `NOT` as the column, and is skipped.
    let listed_values =
        Regex::new(r#"(?i)\b"?(\w+)"?\s+IN\s*\(\s*('[^']*'(?:\s*,\s*'[^']*')*)\s*\)"#).unwrap();
    let connection = migrated();
    let tables: Vec<(String, String)> = connection
        .prepare(
            "SELECT name, sql FROM sqlite_master WHERE type = 'table' \
             AND sql NOT LIKE 'CREATE VIRTUAL%' AND name NOT LIKE 'sqlite_%' \
             AND name NOT LIKE 'local_tracks_fts_%' ORDER BY name",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();

    let mut checked: BTreeMap<(String, String), std::collections::BTreeSet<String>> =
        BTreeMap::new();
    let mut columns = std::collections::BTreeSet::new();
    let mut state_like = std::collections::BTreeSet::new();
    for (table, sql) in &tables {
        for found in listed_values.captures_iter(sql) {
            if found[1].eq_ignore_ascii_case("not") {
                continue;
            }
            let values = found[2]
                .split(',')
                .map(|value| value.trim().trim_matches('\'').to_owned());
            checked
                .entry((table.clone(), found[1].to_owned()))
                .or_default()
                .extend(values);
        }
        let info: Vec<(String, String)> = connection
            .prepare("SELECT name, upper(type) FROM pragma_table_info(?1)")
            .unwrap()
            .query_map([table], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        for (column, kind) in info {
            if kind == "TEXT" && named_state.is_match(&column) {
                state_like.insert((table.clone(), column.clone()));
            }
            columns.insert((table.clone(), column));
        }
    }

    let mut problems = Vec::new();
    let registered = state_columns();
    let mut entries: Vec<(&str, &str, &str)> = registered
        .iter()
        .map(|row| (row.table, row.column, "registered"))
        .collect();
    entries.extend(
        NOT_STATE
            .iter()
            .map(|(table, column, _)| (*table, *column, "not state")),
    );
    let mut accounted = BTreeMap::new();
    for (table, column, list) in entries {
        let key = (table.to_owned(), column.to_owned());
        if !columns.contains(&key) {
            problems.push(format!("{table}.{column} ({list}) is not in the schema"));
        }
        if let Some(earlier) = accounted.insert(key, list) {
            problems.push(format!(
                "{table}.{column} is listed as {earlier} and as {list}"
            ));
        }
    }

    for row in &registered {
        let wanted: std::collections::BTreeSet<String> =
            row.values.iter().map(|value| (*value).to_owned()).collect();
        if wanted.len() != row.values.len() {
            problems.push(format!(
                "{}.{}: its enum spells two values the same",
                row.table, row.column
            ));
        }
        match checked.get(&(row.table.to_owned(), row.column.to_owned())) {
            None => problems.push(format!("{}.{} has no CHECK list", row.table, row.column)),
            Some(listed) if *listed != wanted => problems.push(format!(
                "{}.{}: only the CHECK lists {:?}, only the enum has {:?}",
                row.table,
                row.column,
                listed.difference(&wanted).collect::<Vec<_>>(),
                wanted.difference(listed).collect::<Vec<_>>(),
            )),
            Some(_) => {}
        }
    }
    for key in checked.keys().chain(state_like.iter()) {
        if !accounted.contains_key(key) {
            problems.push(format!(
                "{}.{} holds a state: register its enum here, or say why it is not one",
                key.0, key.1
            ));
        }
    }
    problems.sort();
    problems.dedup();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

// ---------------------------------------------------------------------------
// Declared statements prepare against the schema, and raw SQL stays out of
// the areas that have moved theirs into `sql.rs`.
// ---------------------------------------------------------------------------

/// A crate's list of its `sql.rs` files.
type StatementFiles = fn() -> Vec<StatementFile>;

/// Every crate that holds a `sql.rs`, by its folder under `server/` (`.`
/// for the server crate), with the function that lists its files.
const REGISTRIES: &[(&str, StatementFiles)] = &[
    (
        "kernel",
        droppedneedle_kernel::test_support::statement_files,
    ),
    ("auth", droppedneedle_auth::test_support::statement_files),
    (
        "catalog",
        droppedneedle_catalog::test_support::statement_files,
    ),
    (
        "acquire",
        droppedneedle_acquire::test_support::statement_files,
    ),
    (
        "library",
        droppedneedle_library::test_support::statement_files,
    ),
    (
        "plugins",
        droppedneedle_plugins::test_support::statement_files,
    ),
    ("media", droppedneedle_media::test_support::statement_files),
    (
        "compat",
        droppedneedle_compat::test_support::statement_files,
    ),
    ("tool", droppedneedle_tool::test_support::statement_files),
    (".", droppedneedle::test_support::statement_files),
];

/// The crate name of a folder under `server/`.
fn crate_of(folder: &str) -> String {
    if folder == "." {
        "droppedneedle".to_owned()
    } else {
        format!("droppedneedle_{folder}")
    }
}

/// The crate folder of a `sql.rs` on disk and the module it must register
/// as: `catalog/src/a/sql.rs` is `droppedneedle_catalog::a::sql`, and
/// `src/a/sql.rs` is `droppedneedle::a::sql`.
fn module_of(path: &str) -> (&str, String) {
    let (folder, rest) = match path.strip_prefix("src/") {
        Some(rest) => (".", rest),
        None => path.split_once("/src/").expect("a source path"),
    };
    let module = rest.trim_end_matches(".rs").replace('/', "::");
    (folder, format!("{}::{module}", crate_of(folder)))
}

/// Declarations written in a `sql.rs`: every `NAME = ...` line, inside the
/// `sql!` block or a constant beside it.
fn declarations_in(text: &str) -> usize {
    let (code, _) = split_literals(text);
    Regex::new(
        r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?(?:(?:const|static|fragment|family)\s+)?[A-Z][A-Z0-9_]*\s*(?::[^=\n]*)?=[^=>]",
    )
    .unwrap()
    .find_iter(&code)
    .count()
}

/// The importer's statements run on the target with the export bundle
/// attached.
const IMPORT_MODULE: &str = "droppedneedle_tool::import::";

/// A copy of the migrated template with a bundle attached that holds every
/// column of every section spec.
fn import_target(dir: &crate::common::ScratchDir) -> rusqlite::Connection {
    let bundle_path = dir.join("bundle.db");
    let bundle = rusqlite::Connection::open(&bundle_path).expect("bundle opens");
    for section in droppedneedle_tool::export::sections::ALL {
        let columns = section
            .columns
            .iter()
            .map(|column| format!("\"{}\"", column.name))
            .collect::<Vec<_>>()
            .join(", ");
        bundle
            .execute_batch(&format!("CREATE TABLE \"{}\" ({columns})", section.name))
            .expect("section table builds");
    }
    drop(bundle);
    let path = dir.join("import-target.db");
    crate::common::migrated_db(&path);
    let target = rusqlite::Connection::open(&path).expect("template copy opens");
    target
        .execute(
            "ATTACH DATABASE ?1 AS bundle",
            [bundle_path.to_string_lossy()],
        )
        .expect("bundle attaches");
    target
}

/// Prepare one statement, and refuse a text holding more than one.
fn prepare_one(connection: &rusqlite::Connection, name: &str, text: &str) -> Option<String> {
    use rusqlite::fallible_iterator::FallibleIterator as _;
    let mut batch = rusqlite::Batch::new(connection, text);
    match batch.next() {
        Err(error) => Some(format!("{name}: {error}")),
        Ok(None) => Some(format!("{name}: holds no statement")),
        Ok(Some(_)) => match batch.next() {
            Ok(None) => None,
            Ok(Some(_)) => Some(format!("{name}: holds more than one statement")),
            Err(error) => Some(format!("{name}: holds more than one statement ({error})")),
        },
    }
}

/// A `row` reads by position, so the columns a statement answers must be the
/// struct's fields, by name and in order.
fn row_mismatch(
    connection: &rusqlite::Connection,
    shape: &droppedneedle_kernel::db::statement::RowShape,
    statement: &str,
    text: &str,
) -> Option<String> {
    let prepared = connection.prepare(text).ok()?;
    let answers: Vec<&str> = prepared.column_names().collect();
    (answers != shape.columns()).then(|| {
        format!(
            "{} reads {}: the statement answers {answers:?}, the struct has {:?}",
            shape.name(),
            statement,
            shape.columns()
        )
    })
}

/// Decision 5: every declared statement, and every statement a family can
/// make, prepares against the migrated schema, or a `schema = V2` block's
/// against the v2 fixture database, or the importer's against the migrated
/// schema with a bundle attached, so a renamed column or a dropped table
/// fails here. Every `sql.rs` on disk is registered under the
/// module its path names, with as many declarations as its text holds.
/// Preparing does not check how many values a call site binds, that a
/// column list matches its row mapper, or the query plan.
#[test]
fn every_registered_statement_prepares() {
    let started = Instant::now();
    let mut wrong = Vec::new();

    let mut on_disk = BTreeMap::new();
    for source in workspace_sources() {
        if !is_sql_file(&source.path) {
            continue;
        }
        let (folder, module) = module_of(&source.path);
        if !REGISTRIES.iter().any(|(row, _)| *row == folder) {
            wrong.push(format!(
                "{}: crate folder `{folder}` holds a sql.rs and has no row here",
                source.path
            ));
        }
        on_disk.insert(module, (source.path.clone(), declarations_in(&source.text)));
    }

    let mut registered = BTreeMap::new();
    for (folder, list) in REGISTRIES {
        let files = list();
        if files.is_empty() {
            wrong.push(format!("`{folder}` has a row but lists no sql.rs"));
        }
        for file in files {
            if !file.module.starts_with(&format!("{}::", crate_of(folder))) {
                wrong.push(format!(
                    "{}: listed by `{folder}`, another crate",
                    file.module
                ));
            }
            if registered
                .insert(file.module, (file.schema, file.declared))
                .is_some()
            {
                wrong.push(format!("{}: listed twice", file.module));
            }
        }
    }

    for (module, (path, written)) in &on_disk {
        match registered.get(module.as_str()) {
            None => wrong.push(format!("{path}: missing from its crate's list of sql.rs files")),
            Some((_, declared))
                if declared.iter().filter(|one| !matches!(one, Declared::Row(_))).count()
                    != *written =>
            {
                wrong.push(format!(
                    "{path}: {written} declarations written, {} registered; declare SQL only inside its sql! block",
                    declared.len()
                ))
            }
            Some(_) => {}
        }
    }
    for module in registered.keys() {
        if !on_disk.contains_key(*module) {
            wrong.push(format!(
                "{module}: registered, but no sql.rs is at its path (a sql.rs is never reached through #[path])"
            ));
        }
    }

    let dir = crate::common::ScratchDir::new("statements");
    let path = dir.join("app.db");
    crate::common::migrated_db(&path);
    let app = rusqlite::Connection::open(&path).expect("template copy opens");
    let v2_root = dir.join("v2");
    droppedneedle_tool::test_support::fixture::build_v2_fixture(&v2_root)
        .expect("v2 fixture builds");
    let v2 = rusqlite::Connection::open(v2_root.join("cache").join("library.db"))
        .expect("v2 fixture opens");
    let cache =
        rusqlite::Connection::open(dir.join("metadata-cache.db")).expect("cache file opens");
    cache
        .execute_batch(droppedneedle_kernel::db::cache::SCHEMA)
        .expect("cache schema builds");
    let import = import_target(&dir);
    let (mut statements, mut families, mut made) = (0, 0, 0);
    for (module, schema, declared) in registered.iter().flat_map(|(module, (schema, declared))| {
        declared.iter().map(move |one| (*module, *schema, one))
    }) {
        let connection = match schema {
            Schema::App if module.starts_with(IMPORT_MODULE) => &import,
            Schema::App => &app,
            Schema::V2 => &v2,
            Schema::Cache => &cache,
        };
        match declared {
            Declared::Statement(statement) => {
                statements += 1;
                wrong.extend(prepare_one(connection, statement.name(), statement.text()));
            }
            Declared::Family(family) => {
                families += 1;
                match family.texts() {
                    Err(combinations) => wrong.push(format!(
                        "{}: {combinations} combinations, over the limit; split the family",
                        family.name()
                    )),
                    Ok(texts) => {
                        for (at, text) in texts.iter().enumerate() {
                            made += 1;
                            let name = format!("{} (combination {at})", family.name());
                            wrong.extend(prepare_one(connection, &name, text));
                        }
                    }
                }
            }
            Declared::Row(shape) => {
                for statement in shape.statements() {
                    wrong.extend(row_mismatch(
                        connection,
                        shape,
                        statement.name(),
                        statement.text(),
                    ));
                }
                for family in shape.families() {
                    for text in family.texts().unwrap_or_default() {
                        wrong.extend(row_mismatch(connection, shape, family.name(), &text));
                    }
                }
            }
            Declared::Fragment(_) => {}
        }
    }
    eprintln!(
        "prepared {statements} statements and {families} families ({made} statements) from {} files in {:?}",
        registered.len(),
        started.elapsed()
    );
    assert!(wrong.is_empty(), "declared SQL:\n{}", wrong.join("\n"));
}

/// The registered statements that read every indexed track on purpose:
/// the library-wide track list, its total, the key of the track at a
/// position in it and how many tracks each letter files (each over the
/// whole filtered list, in its sort order), the newest and oldest
/// imports, a random pick, the genres (everyone's, which a person's view
/// takes some albums' from) and one genre's tracks and total,
/// the playable totals across every folder, and the player apps' track
/// lists, totals and unplayed halves over the whole library (one album's
/// or one exact title's are families of their own, checked here), and
/// their lists of every track and genre. Also the upgrade worklist, which
/// reads every owned album's tracks to find each album's worst file, the
/// whole owned set (Weekly Mix's, and the groups the upgrade sweep leaves
/// to a person), which reads every tagged track for albums owned through
/// their tags, and the quota's library total, which sums every indexed track (10 ms on 100k
/// tracks). The acquire reads of one release group's or one recording's
/// tracks (the album and recording quality checks and "the library holds
/// it") walk only because no index covers lowered release-group or
/// recording ids; the expression indexes that cover them take them off
/// this list. The library's four: the scan's pass over every indexed track
/// of a live album, the continuation sweep's walk of every missing track
/// when no album is named, the remap sweep over every identified album's
/// tracks, and the loudness loop's look for the tracks it has not measured,
/// newest first, a background read about every 20 files.
/// Sound analysis's four: its look for the tracks it has not analysed, as
/// loudness's, about every 10 files; at a pass's end, the check for tracks
/// left under a folder that is not there and the drop of an old version's
/// rows once the new one covers every track; and the coverage counts on its
/// settings card, which an admin has open. (`VECTORS`, `SEARCH_TRACKS`, and
/// `LAST_NOT_ANALYSED` now drive from `idx_library_sound_analyses_serving`
/// and `idx_library_sound_analyses_failed` and seek `local_tracks` by key.)
/// Discover's five: radio's two track reads and the Daily Mixes' tracks by
/// a taste's artists (once a day for each active person, in the
/// background), which filter on ids worked out per track over the whole
/// library, the check for any local file, which stops at the first row, and
/// the owned groups with their album artist links, which read every tagged
/// track for albums owned through their tags.
/// The library policy settings' three: the save preview's totals, which count
/// every track under the scopes asked about, the list of folders the catalog
/// holds tracks for, and the check for any track, which stops at the first
/// row. An admin opens these by hand.
/// The duplicates list, a curator's page that lists groups across the whole
/// library: it reads every tagged file to find the groups' owners.
/// The playlist import's one read: every live track once, to build the index
/// it matches the file's entries against, on a request a person started.
/// The lists on rotation's reads by a fact of every track (the newest, the
/// unplayed, the lossless, the long, one decade's and the decades' counts),
/// once a day for each active person, in the background.
/// The support bundle's counts, which count every track once when an admin
/// downloads it.
/// The library management overview's per-root counts and the Review updates
/// stale-rules selection, which share one album-state query that scans every
/// indexed track across configured roots when an admin opens the overview or
/// builds a Review updates plan.
const TRACK_WALKS: &[&str] = &[
    "droppedneedle_catalog::collections::rotation::sql::ADDED_RECENTLY",
    "droppedneedle_catalog::collections::rotation::sql::NEVER_PLAYED",
    "droppedneedle_catalog::collections::rotation::sql::LOSSLESS",
    "droppedneedle_catalog::collections::rotation::sql::LONG_ONES",
    "droppedneedle_catalog::collections::rotation::sql::DECADE",
    "droppedneedle_catalog::collections::rotation::sql::DECADE_SONGS",
    "droppedneedle_library::scan::sql::ALBUM_TRACKS",
    "droppedneedle_library::corrections::sql::CANDIDATE_ALBUMS",
    "droppedneedle_library::corrections::sql::CANDIDATES",
    "droppedneedle_library::duplicates::sql::DUPLICATE_ALBUMS",
    "droppedneedle_library::management::sql::OVERVIEW_ROOT_COUNTS",
    "droppedneedle_library::management::sql::OVERVIEW_STALE_RULES_ALBUMS",
    "droppedneedle_library::management::sql::LIVE_GENRE_CATALOG_ALBUMS",
    "droppedneedle_library::management::sql::LIVE_GENRE_CATALOG_ALBUMS_ROOT",
    "droppedneedle_library::loudness::sql::DUE",
    "droppedneedle_library::sound::sql::DUE",
    "droppedneedle_library::sound::sql::ANY_DUE",
    "droppedneedle_library::sound::sql::DROP_OLD_VERSIONS",
    "droppedneedle_library::sound::sql::COVERAGE",
    "droppedneedle_catalog::local::sql::TRACK_PAGE_LIKE",
    "droppedneedle_catalog::local::sql::TRACK_PAGE_WORDS",
    "droppedneedle_catalog::local::sql::TRACK_KEY_AT_LIKE",
    "droppedneedle_catalog::local::sql::TRACK_KEY_AT_WORDS",
    "droppedneedle_catalog::local::sql::TRACK_LETTERS_LIKE",
    "droppedneedle_catalog::local::sql::TRACK_LETTERS_WORDS",
    "droppedneedle_catalog::local::sql::TRACK_COUNT_LIKE",
    "droppedneedle_catalog::local::sql::TRACK_COUNT_WORDS",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_PAGE_LIKE",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_PAGE_WORDS",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_KEY_AT_LIKE",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_KEY_AT_WORDS",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_LETTERS_LIKE",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_LETTERS_WORDS",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_COUNT_LIKE",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_COUNT_WORDS",
    "droppedneedle_catalog::local::rules::sql::SMART_PLAYLIST_CATALOG_COUNT",
    "droppedneedle_catalog::local::rules::sql::SMART_PLAYLIST_CATALOG_COVERS",
    "droppedneedle_catalog::local::sql::GENRES",
    "droppedneedle_catalog::local::sql::PLAYABLE_COUNTS",
    "droppedneedle_catalog::local::sql::IMPORT_TRACKS",
    "droppedneedle_catalog::local::sql::PLAYER_TRACK_PAGE",
    "droppedneedle_catalog::local::view::tracks::sql::VIEW_TRACK_MARKS",
    "droppedneedle_catalog::local::sql::PLAYER_TRACK_COUNT",
    "droppedneedle_catalog::local::sql::PLAYER_TRACKS_UNPLAYED",
    "droppedneedle_catalog::local::sql::PLAYER_TRACKS_UNPLAYED_COUNT",
    "droppedneedle_compat::jellyfin::ids::sql::NEW_TRACKS",
    "droppedneedle_acquire::flows::sql::CUTOFF_UNMET",
    "droppedneedle_acquire::flows::sql::FLAGGED_GROUPS",
    "droppedneedle_catalog::local::sql::OWNED_GROUPS",
    "droppedneedle_acquire::requests::sql::LIBRARY_BYTES",
    "droppedneedle_catalog::discover::radio::sql::RADIO_TRACKS_BY_ARTISTS",
    "droppedneedle_catalog::discover::radio::sql::RADIO_TRACKS_OF_ALBUMS",
    "droppedneedle_catalog::discover::sql::HAS_LOCAL_FILES",
    "droppedneedle_catalog::discover::sql::MIX_ARTIST_TRACKS",
    "droppedneedle_catalog::discover::page::sql::ALL_OWNERS",
    "droppedneedle::settings::sql::SCOPE_TOTALS",
    "droppedneedle::settings::sql::CATALOG_ROOTS",
    "droppedneedle::settings::sql::ANY_TRACK",
    "droppedneedle::admin::sql::BUNDLE_COUNTS",
];

/// A person's view read from every album, where no index holds what it
/// keeps. An own library holding most of the server leaves out a few
/// albums, so its other side (`RestAlbums`) and its artists counted as
/// everyone's less that side (`LessRestAlbums`) start from every album;
/// what is in nobody's library (`Nobody`, an admin's view) is tested album
/// by album. `VIEW_ALBUM_FORMATS [Everything]` is `ALBUM_FORMAT_COUNTS`,
/// and `VIEW_RECENT_ALBUM_IDS` walks the creation index to a full page.
const VIEW_ALBUM_WALKS: &[&str] = &[
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_PAGE_LIKE [RestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_PAGE_WORDS [RestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_KEY_AT_LIKE [RestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_KEY_AT_WORDS [RestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_LETTERS_LIKE [RestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_LETTERS_WORDS [RestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_COUNT_LIKE [RestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_COUNT_WORDS [RestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::artists::sql::SMART_ARTIST_CATALOG_PAGE [RestAlbums|LessRestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::artists::sql::SMART_ARTIST_CATALOG_KEY_AT [RestAlbums|LessRestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::artists::sql::SMART_ARTIST_CATALOG_LETTERS [RestAlbums|LessRestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::artists::sql::SMART_ARTIST_CATALOG_SCOPE_COUNT [RestAlbums|LessRestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::artists::sql::SMART_ARTIST_CATALOG_TOTALS [RestAlbums|LessRestAlbums|Nobody]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_COUNT [RestAlbums]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_LETTERS [RestAlbums]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_FEW_REMOVED_OFFSET_PAGE [WalkWholeNotIn]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_FILTERED_COUNT [WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|RestOwn]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_FILTERED_PAGE [WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|RestOwn]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_FORMAT_PAGE [WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|RestOwn]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_Q_PAGE [WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|RestOwn]",
    "droppedneedle_catalog::local::view::tallies::sql::VIEW_ALBUM_FORMATS [Everything|RestAlbums|Nobody]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_OVERFETCH_PAGE [Everything|WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|NotMineOwn|NotMineWhole|NotMine|Nobody]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_PAGE [WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|RestOwn]",
    "droppedneedle_catalog::local::view::artists::sql::VIEW_ARTIST_COUNT_PAGE [LessRestAlbums]",
    "droppedneedle_catalog::local::view::tallies::sql::VIEW_DECADE_COVER [RestAlbums]",
    "droppedneedle_catalog::local::view::tallies::sql::VIEW_DECADES [RestAlbums]",
    "droppedneedle_catalog::local::view::tallies::sql::VIEW_GENRES [RestAlbums|Nobody]",
    "droppedneedle_catalog::local::view::tallies::sql::VIEW_STATS_DELTA [RestAlbums]",
    "droppedneedle_catalog::local::view::tracks::sql::VIEW_TRACK_COUNT [RestAlbums]",
    "droppedneedle_catalog::local::view::tracks::sql::VIEW_TRACK_LETTERS [RestAlbums]",
    "droppedneedle_catalog::local::view::tallies::sql::VIEW_TRACK_FORMATS [RestAlbums|Nobody]",
    "droppedneedle_catalog::local::view::sql::VIEW_RECENT_ALBUM_IDS",
];

/// The genres' `Everything` combination, which is `GENRES`, plus the lean
/// narrowed track walks (`Walk*|Rest`) that stop at a full page on their sort index.
const VIEW_TRACK_WALKS: &[&str] = &[
    "droppedneedle_catalog::local::view::tallies::sql::VIEW_GENRES [Everything]",
    "droppedneedle_catalog::local::view::tracks::sql::VIEW_TRACK_FEW_REMOVED_OFFSET_PAGE [WalkWholeNotIn]",
    "droppedneedle_catalog::local::view::tracks::sql::VIEW_TRACK_FORMAT_PAGE [WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|RestOwn]",
    "droppedneedle_catalog::local::view::tracks::sql::VIEW_TRACK_KEY_AT [WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|RestOwn]",
    "droppedneedle_catalog::local::view::tracks::sql::VIEW_TRACK_PAGE [WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|RestOwn]",
    "droppedneedle_catalog::local::view::tracks::sql::VIEW_GENRE_TRACK_WALK [WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|RestOwn]",
];

/// Statements allowed to walk a guarded table, for one reason. An entry
/// `NAME [A|B]` allows only the combinations of family `NAME` whose label
/// holds choice `A` or `B`.
type Allowlist = &'static [&'static str];

/// Whether allowlist `entry` covers combination `label` of statement `name`.
fn allows(entry: &str, name: &str, label: &str) -> bool {
    match entry.split_once(" [") {
        None => entry == name,
        Some((family, choices)) => {
            family == name
                && choices
                    .trim_end_matches(']')
                    .split('|')
                    .any(|choice| label_items(label).contains(&choice))
        }
    }
}

/// The seven large tables guarded against walks when the planner has no
/// statistics, each with its low-cardinality columns and its allowlists. An
/// index range constrained only by low-cardinality columns (`state=?`,
/// `root_id=?`) reads a large share of the table, so it counts as a walk.
const GUARDED_SCAN_TABLES: &[(&str, &[&str], &[Allowlist])] = &[
    (
        "local_tracks",
        &["availability", "root_id"],
        &[
            TRACK_WALKS,
            VIEW_TRACK_WALKS,
            TRACK_ROOT_LONG_READS,
            TRACK_ROOT_ADMIN_READS,
            TRACK_WRITE_BREAKS,
        ],
    ),
    (
        "local_albums",
        &["root_id"],
        &[ALBUM_WALKS, VIEW_ALBUM_WALKS, ALBUM_ROOT_ADMIN_READS],
    ),
    ("library_play_history", &[], &[PLAY_HISTORY_WALKS]),
    ("media_imported_listens", &[], &[IMPORTED_LISTENS_WALKS]),
    (
        "download_tasks",
        &["status"],
        &[
            DOWNLOAD_TASK_WALKS,
            DOWNLOAD_LIVE_TASK_READS,
            DOWNLOAD_SETTLED_TASK_READS,
            DOWNLOAD_WRITE_BREAKS,
        ],
    ),
    ("catalog_playlist_tracks", &[], &[PLAYLIST_TRACK_WALKS]),
    (
        "library_identify_jobs",
        &["state", "priority"],
        &[
            IDENTIFY_JOB_WALKS,
            IDENTIFY_LIVE_JOB_READS,
            IDENTIFY_LIVE_JOB_WRITES,
            IDENTIFY_FINISHED_JOB_READS,
        ],
    ),
];

/// Background reads of one root's tracks on `read_long`. The catalog map
/// is the root's indexed rows by design. The scan's scope checks count or
/// list one scope, but the root form (`?2 = '.' OR ...`) leaves the index
/// no path range, so a sub-scope reads the whole root. The publisher's
/// check before a folder rename looks for tracks outside the folder
/// through `substr(lower(...))`, which no index ranges over.
const TRACK_ROOT_LONG_READS: &[&str] = &[
    "droppedneedle_library::scan::sql::LOAD_CATALOG_MAP",
    "droppedneedle_library::scan::sql::INDEXED_COUNT_IN_SCOPE",
    "droppedneedle_library::scan::sql::VANISH_COUNTS",
    "droppedneedle_library::scan::sql::SUB_SCOPE_VANISH_COUNTS",
    "droppedneedle_library::scan::sql::ROWS_FOUND_AT_TWINS",
    "droppedneedle_library::scan::sql::MISSING_CATALOG_PATHS",
    "droppedneedle_library::publish::sql::SUBTREE_OUTSIDE_TRACKS",
];

/// Admin reads over whole roots on the read pool: the held folders' track
/// counts, and Library Management's overview and activation sample over
/// the roots its rules cover. An admin opens these by hand.
const TRACK_ROOT_ADMIN_READS: &[&str] = &[
    "droppedneedle_library::scan::sql::LIST_HELD_SCOPES",
    "droppedneedle_library::management::sql::OVERVIEW_RULED_ALBUMS",
    "droppedneedle_library::management::sql::OVERVIEW_RULED_ALBUM_TRACKS",
    "droppedneedle_library::management::sql::ACTIVATION_PREFLIGHT_ALBUMS",
];

/// Known contract break, logged to fix: the removed-root cleanup's
/// Foreground write reads and sorts every track of the root for each
/// chunk (`ORDER BY id LIMIT`), and its last chunk walks the root again
/// for the rows it drops.
const TRACK_WRITE_BREAKS: &[&str] = &[
    "droppedneedle_library::sql::REMOVED_ROOT_INDEXED_TRACK_IDS",
    "droppedneedle_library::sql::DROP_ROOT_UNJUDGED_NON_INDEXED",
];

/// Intentional full scans of `local_albums`: catalog browse/count/letter/year
/// pages, search LIKE queries, Discover shelves/anniversaries/release marks,
/// library management and repair scope walks (including the overview's
/// per-root counts and the Review updates stale-rules selection, which share
/// one album-state query), reconcile/identify backfills, Jellyfin new/retired
/// reads, support bundle counts, and the duplicates list (it finds albums that
/// own no release group).
const ALBUM_WALKS: &[&str] = &[
    "droppedneedle::admin::sql::BUNDLE_COUNTS",
    "droppedneedle_catalog::discover::engine::sources::sql::SET_SHELVES",
    "droppedneedle_catalog::discover::home::sql::ANNIVERSARY_ALBUMS",
    "droppedneedle_catalog::discover::home::sql::RECENT_ALBUMS",
    "droppedneedle_catalog::discover::sql::RELEASE_MARKS",
    "droppedneedle_catalog::local::rules::albums::sql::SMART_ALBUM_CATALOG_COUNT",
    "droppedneedle_catalog::local::rules::albums::sql::SMART_ALBUM_CATALOG_KEY_AT",
    "droppedneedle_catalog::local::rules::albums::sql::SMART_ALBUM_CATALOG_LETTERS",
    "droppedneedle_catalog::local::rules::albums::sql::SMART_ALBUM_CATALOG_PAGE",
    "droppedneedle_catalog::local::sql::ALBUM_COUNT",
    "droppedneedle_catalog::local::sql::ALBUM_FORMAT_COUNTS",
    "droppedneedle_catalog::local::sql::ALBUM_KEY_AT",
    "droppedneedle_catalog::local::sql::ALBUM_LETTERS",
    "droppedneedle_catalog::local::sql::ALBUM_PAGE",
    "droppedneedle_catalog::local::sql::PLAYER_ALBUM_COUNT",
    "droppedneedle_catalog::local::sql::PLAYER_ALBUM_PAGE",
    "droppedneedle_catalog::local::sql::PLAYER_ALBUMS_UNPLAYED",
    "droppedneedle_catalog::local::sql::PLAYER_ALBUMS_UNPLAYED_COUNT",
    "droppedneedle_catalog::local::sql::PLAYER_ALBUM_YEARS",
    "droppedneedle_catalog::local::sql::RECENT_ALBUM_IDS",
    "droppedneedle_catalog::local::sql::STATS",
    "droppedneedle_catalog::local::sql::STATS_EXTRAS",
    "droppedneedle_catalog::search::sql::ALBUM_HITS",
    "droppedneedle_compat::jellyfin::ids::sql::NEW_ALBUMS",
    "droppedneedle_compat::jellyfin::ids::sql::RETIRED_ALBUMS",
    "droppedneedle_library::duplicates::sql::DUPLICATE_ALBUMS",
    "droppedneedle_library::identify::sql::RELOOK_DUE",
    "droppedneedle_library::management::sql::ALBUMS_OF_ARTISTS",
    "droppedneedle_library::management::sql::FILTERED_ALBUMS",
    "droppedneedle_library::management::sql::OVERVIEW_ROOT_COUNTS",
    "droppedneedle_library::management::sql::OVERVIEW_STALE_RULES_ALBUMS",
    "droppedneedle_library::reconcile::sql::GROUP_OWNED_ALBUMS",
    "droppedneedle_library::repairs::sql::COUNT_REPAIR_SCOPE",
    "droppedneedle_library::repairs::sql::EMPTY_DUPLICATE_CANDIDATES",
    "droppedneedle_library::repairs::sql::HYGIENE_CANDIDATES_EXIST",
    "droppedneedle_library::repairs::sql::QUEUE_REPAIR_WORK",
    "droppedneedle_library::repairs::sql::TRACK_ID_BACKFILL_ALBUMS",
];

/// Library Management's selection of every album in the roots an admin
/// picked, a read on the pool.
const ALBUM_ROOT_ADMIN_READS: &[&str] =
    &["droppedneedle_library::management::sql::ALBUMS_OF_ROOTS"];

/// Every registered statement on `library_play_history` reaches rows by key.
const PLAY_HISTORY_WALKS: &[&str] = &[];

/// Every registered statement on `media_imported_listens` reaches rows by key.
const IMPORTED_LISTENS_WALKS: &[&str] = &[];

/// Intentional scans of `download_tasks`: queue page/count and activity counts
/// over their dedicated partial/covering indexes, plus admin reason-code audit.
const DOWNLOAD_TASK_WALKS: &[&str] = &[
    "droppedneedle_acquire::downloads::sql::ACTIVITY_COUNTS",
    "droppedneedle_acquire::downloads::sql::QUEUE_COUNT",
    "droppedneedle_acquire::downloads::sql::QUEUE_PAGE",
    "droppedneedle_acquire::downloads::sql::STORED_REASONS",
];

/// Reads of live download tasks (queued, downloading, processing), a set
/// bounded by open work: the worker's queue and live view with their
/// attempts, startup recovery, and the one-download-per-album checks. The
/// retry steps also ask for a live twin inside their writes.
const DOWNLOAD_LIVE_TASK_READS: &[&str] = &[
    "droppedneedle_acquire::downloads::sql::QUEUED_FOR_WORKER",
    "droppedneedle_acquire::downloads::sql::TASKS_IN",
    "droppedneedle_acquire::downloads::sql::ATTEMPTS_OF_TASKS_IN",
    "droppedneedle_acquire::downloads::sql::LIVE_TWIN",
    "droppedneedle_acquire::downloads::sql::LIVE_IN_GROUP",
];

/// Pooled reads over settled tasks by status, which grow with history
/// (rows are never deleted): the settle pass's candidates, the bulk retry
/// and stop actions' newest failed tasks, the Downloads summary's recently
/// landed albums (every completed task ever, logged to fix) and the
/// upgrade sweep's history, a background read.
const DOWNLOAD_SETTLED_TASK_READS: &[&str] = &[
    "droppedneedle_acquire::downloads::sql::SETTLEABLE",
    "droppedneedle_acquire::downloads::sql::NEWEST_UNSETTLED",
    "droppedneedle_acquire::downloads::sql::LANDED_ALBUMS",
    "droppedneedle_acquire::flows::sql::UPGRADE_HISTORY",
];

/// Known contract break, logged to fix: writes that walk every failed or
/// settled task ever. An album's removal (a Background write) cancels its
/// failed tasks through a status range, and Clear history (a Foreground
/// write) lists every settled task and every retry candidate, hidden ones
/// included. The retry pass also reads the retry candidates on the pool.
const DOWNLOAD_WRITE_BREAKS: &[&str] = &[
    "droppedneedle_acquire::downloads::sql::PURGE_ALBUM_TASKS",
    "droppedneedle_acquire::downloads::sql::SHOWN_SETTLED_TASK_IDS",
    "droppedneedle_acquire::downloads::sql::RETRYABLE",
];

/// Intentional scans of `library_identify_jobs`, which holds every
/// identification ever run: the scan diagnostics download's job counts by
/// state, one read when an admin presses it.
const IDENTIFY_JOB_WALKS: &[&str] = &["droppedneedle_library::repairs::sql::EXPORT_JOB_COUNTS"];

/// The Activity card's pooled reads of live jobs and failures: live,
/// failed and attention counts, totals, the next priority, the latest
/// failure and the jobs waiting on one. A set bounded by open work, plus
/// the failure rows (a small share of all jobs).
const IDENTIFY_LIVE_JOB_READS: &[&str] = &[
    "droppedneedle_library::activity::sql::JOB_COUNTS_BY_LIVE_STATE",
    "droppedneedle_library::activity::sql::JOB_TOTALS",
    "droppedneedle_library::activity::sql::NEXT_JOB_PRIORITY",
    "droppedneedle_library::activity::sql::FAILED_JOBS",
    "droppedneedle_library::activity::sql::WAITING_FAILURE_COUNTS",
    "droppedneedle_library::activity::sql::WAITING_JOBS_WITH_FAILURE",
];

/// Writes bounded by open work. The claim takes the first due job of each
/// live state (`LIMIT 1` per state, its plan pinned by
/// `scan_lookups_reach_albums_and_moves_by_key`); recovery requeues
/// running jobs at boot; the outage path reads jobs waiting in attention
/// and checks the live ones; an album's removal checks for a running job.
const IDENTIFY_LIVE_JOB_WRITES: &[&str] = &[
    "droppedneedle_library::identify::sql::NEXT_CLAIMABLE_JOB",
    "droppedneedle_library::identify::sql::RECOVER",
    "droppedneedle_library::identify::sql::OUTAGE_PROBE",
    "droppedneedle_library::identify::sql::REQUEUE_WAITED_OUT",
    "droppedneedle_library::removal::sql::HAS_LIVE_WORK",
];

/// The hygiene follow-up's pooled reads of finished jobs after its
/// watermark: with no `updated_at` index each page reads and sorts every
/// finished job (logged to fix).
const IDENTIFY_FINISHED_JOB_READS: &[&str] = &[
    "droppedneedle_library::repairs::sql::NEWEST_IDENTIFIED",
    "droppedneedle_library::repairs::sql::IDENTIFIED_AFTER",
];

/// Intentional scans of `catalog_playlist_tracks`: background playlist-to-local
/// relinking and album-cover cleanup on removal.
const PLAYLIST_TRACK_WALKS: &[&str] = &[
    "droppedneedle_catalog::collections::sql::PLAYLISTS_TO_LINK",
    "droppedneedle_library::removal::sql::CLEAR_PLAYLIST_ALBUM_COVERS",
];

/// Every statement that links a playlist entry to a library file
/// (`catalog_playlist_tracks.library_file_id`), with how the linked album
/// reaches the owner's library. A song in a person's own playlist puts its
/// album in their library, so each linking path says how it does that.
const PLAYLIST_FILE_LINKS: &[(&str, &str)] = &[
    (
        "droppedneedle_catalog::collections::sql::INSERT_ENTRY",
        "insert_entries, insert_source_entries and rewrite_entries hand the entries they \
         inserted to hold_listed_albums (holdings::from_playlist)",
    ),
    (
        "droppedneedle_catalog::collections::sql::LINK_LIBRARY_COPY",
        "link_library_copies hands the entries it linked to hold_listed_albums",
    ),
    (
        "droppedneedle_library::corrections::sql::REPOINT_PLAYLIST_ROWS",
        "a continuation moves a link to the track that took its place, and \
         follow_moved_albums gives the old album's holders the new one",
    ),
];

/// Every registered statement, read whole (fragments and macros
/// expanded), that sets `catalog_playlist_tracks.library_file_id` to a
/// file is listed in [`PLAYLIST_FILE_LINKS`], so a new linking path fails
/// until it says how the album lands. Clearing a link (`= NULL`) is not
/// linking.
#[test]
fn every_playlist_file_link_is_listed() {
    let writes = Regex::new(
        r"(?i)\b(?:INSERT(?:\s+OR\s+\w+)?\s+INTO|REPLACE\s+INTO|UPDATE(?:\s+OR\s+\w+)?)\s+(?:main\s*\.\s*)?catalog_playlist_tracks\b",
    )
    .unwrap();
    let inserted = Regex::new(r"(?i)\b(?:INSERT|REPLACE)\b[^(]*\(([^)]*)\)").unwrap();
    let assigned =
        Regex::new(r"(?i)(?:\bSET|,)\s*(?:\w+\.)?library_file_id\s*=\s*([^\s,)]+)").unwrap();
    let mut found = std::collections::BTreeSet::new();
    for (_, list) in REGISTRIES {
        for file in list() {
            if !matches!(file.schema, Schema::App) {
                continue;
            }
            for declared in file.declared {
                let (name, texts) = match declared {
                    Declared::Statement(one) => (one.name(), vec![one.text().to_owned()]),
                    Declared::Family(family) => (family.name(), family.texts().unwrap_or_default()),
                    Declared::Fragment(_) | Declared::Row(_) => continue,
                };
                for text in texts {
                    if !writes.is_match(&text) {
                        continue;
                    }
                    let links = inserted
                        .captures(&text)
                        .is_some_and(|columns| columns[1].contains("library_file_id"))
                        || assigned
                            .captures_iter(&text)
                            .any(|value| !value[1].eq_ignore_ascii_case("NULL"));
                    if links {
                        found.insert(name.to_owned());
                    }
                }
            }
        }
    }
    let listed: std::collections::BTreeSet<String> = PLAYLIST_FILE_LINKS
        .iter()
        .map(|(name, _)| (*name).to_owned())
        .collect();
    assert_eq!(
        found, listed,
        "a statement that links a playlist entry to a library file must put the album in \
         the owner's library and be listed in PLAYLIST_FILE_LINKS"
    );
}

/// Every registered SQL statement that changes `local_tracks.local_album_id`
/// on existing rows, with how each person's `added` albums follow the moved
/// songs. Migration 0230 dropped the per-track trigger in favour of
/// statement-level calls, so any new mover fails until it calls
/// `holdings::follow_moved_albums` or `holdings::follow_album` and is listed
/// here.
const TRACK_ALBUM_MOVES: &[(&str, &str)] = &[
    (
        "droppedneedle_library::corrections::sql::LOCK_TRACKS_TO_ALBUM",
        "membership::regroup retires emptied sources via follow_album and calls \
         follow_moved_albums for live sources",
    ),
    (
        "droppedneedle_library::corrections::sql::MOVE_ALBUM_TRACKS",
        "retag_merge::merge_album calls retire -> retarget_references -> follow_album",
    ),
    (
        "droppedneedle_library::corrections::sql::SET_TRACK_ALBUM",
        "reset::reset calls follow_moved_albums for every destination album that took tracks",
    ),
    (
        "droppedneedle_library::identity::sql::MOVE_TRACK_TO",
        "fold::undo_fold calls follow_moved_albums for (target, source)",
    ),
    (
        "droppedneedle_library::identity::sql::RESTORE_MEMBERSHIP",
        "copies::undo_copy_join calls follow_moved_albums for (survivor, copy)",
    ),
    (
        "droppedneedle_library::repairs::sql::MOVE_TRACKS_TO_ALBUM",
        "repairs::hygiene calls retire -> retarget_references -> follow_album",
    ),
    (
        "droppedneedle_library::scan::sql::MOVE_ALBUM_TRACKS",
        "scan::follow_regrouped calls retarget_references -> follow_album",
    ),
    (
        "droppedneedle_library::scan::sql::WRITE_TRACK_ROW",
        "scan::write_window and scan::adopt_file call follow_moved_albums when moved_from is set",
    ),
];

/// Every registered statement, read whole (fragments and macros expanded),
/// that updates `local_tracks.local_album_id` on existing rows (via `UPDATE`
/// or `INSERT ... ON CONFLICT DO UPDATE`) is listed in [`TRACK_ALBUM_MOVES`],
/// so a new track-moving path fails until it carries each person's `added`
/// albums along.
#[test]
fn every_track_album_move_is_listed() {
    let update_tracks = Regex::new(
        r#"(?is)\bUPDATE(?:\s+OR\s+\w+)?\s+(?:main\s*\.\s*)?(?:"local_tracks"|`local_tracks`|\[local_tracks\]|\blocal_tracks\b).*\bSET\b"#,
    )
    .unwrap();
    let upsert_tracks = Regex::new(
        r#"(?is)\bINSERT(?:\s+OR\s+\w+)?\s+INTO\s+(?:main\s*\.\s*)?(?:"local_tracks"|`local_tracks`|\[local_tracks\]|\blocal_tracks\b).*\bDO\s+UPDATE\s+SET\b"#,
    )
    .unwrap();
    let assigned = Regex::new(
        r#"(?is)(?:\bSET|,)\s*(?:(?:"local_album_id"|`local_album_id`|\[local_album_id\]|\blocal_album_id\b)\s*=|\([^)=]*(?:"local_album_id"|`local_album_id`|\[local_album_id\]|\blocal_album_id\b)[^)=]*\)\s*=)"#,
    )
    .unwrap();
    let mut found = std::collections::BTreeSet::new();
    for (_, list) in REGISTRIES {
        for file in list() {
            if !matches!(file.schema, Schema::App) {
                continue;
            }
            for declared in file.declared {
                let (name, texts) = match declared {
                    Declared::Statement(one) => (one.name(), vec![one.text().to_owned()]),
                    Declared::Family(family) => (
                        family.name(),
                        family.texts().expect("statement family texts must build"),
                    ),
                    Declared::Fragment(_) | Declared::Row(_) => continue,
                };
                for text in texts {
                    if (update_tracks.is_match(&text) || upsert_tracks.is_match(&text))
                        && assigned.is_match(&text)
                    {
                        found.insert(name.to_owned());
                    }
                }
            }
        }
    }
    let listed: std::collections::BTreeSet<String> = TRACK_ALBUM_MOVES
        .iter()
        .map(|(name, _)| (*name).to_owned())
        .collect();
    assert_eq!(
        found, listed,
        "a statement that updates local_tracks.local_album_id must carry per-user holdings \
         and be listed in TRACK_ALBUM_MOVES"
    );
}

/// Before the first ANALYZE (a fresh install) the planner has no
/// statistics, and an index led by `availability` can look as good as a
/// key: a read of one album's tracks then walks every indexed track. Every
/// registered statement outside the stale-checked allowlists in
/// [`GUARDED_SCAN_TABLES`] reaches all seven large tables (`local_tracks`,
/// `local_albums`, `library_play_history`, `media_imported_listens`,
/// `download_tasks`, `catalog_playlist_tracks`, `library_identify_jobs`)
/// by a key: never a `SCAN`, whichever index it walks, and never an index
/// range constrained only by the table's low-cardinality columns. The
/// importer's statements are left out: they run offline on the bundle's
/// rows.
#[test]
fn registered_statements_reach_tracks_by_key() {
    let dir = crate::common::ScratchDir::new("track-plans");
    let path = dir.join("app.db");
    crate::common::migrated_db(&path);
    let app = rusqlite::Connection::open(&path).expect("template copy opens");
    let has_stats: bool = app
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'sqlite_stat1')",
            [],
            |row| row.get(0),
        )
        .expect("schema reads");
    assert!(!has_stats, "the template holds no planner statistics");
    let index_tables: BTreeMap<String, String> = app
        .prepare(
            "SELECT il.name, m.name FROM sqlite_schema AS m, pragma_index_list(m.name) AS il \
             WHERE m.type = 'table'",
        )
        .expect("index list prepares")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("index list reads")
        .collect::<Result<_, _>>()
        .expect("index rows read");

    let keyword = Regex::new(
        r"(?i)^(where|join|left|right|full|inner|outer|cross|on|set|indexed|group|order|limit|union|intersect|except|using|values|returning|natural|not|and|or|select|from|as)$",
    )
    .unwrap();
    let scan_re = Regex::new(r"^SCAN (\S+)(?: USING (?:COVERING )?INDEX (\S+))?").unwrap();
    let search_re = Regex::new(r"^SEARCH \S+ USING (?:COVERING )?INDEX (\S+) \((.*)\)$").unwrap();
    let column_re = Regex::new(r"^\w+").unwrap();

    let mut table_rules: Vec<_> = GUARDED_SCAN_TABLES
        .iter()
        .map(|(table, low_keys, lists)| {
            let alias_re = Regex::new(&format!(
                r"(?i)(?:FROM|JOIN|UPDATE|INTO|,)\s+{table}(?:\s+AS)?\s+([a-z_][a-z0-9_]*)"
            ))
            .unwrap();
            let allowed = lists
                .iter()
                .flat_map(|list| list.iter().map(|entry| (*entry, false)));
            (*table, *low_keys, alias_re, allowed.collect::<Vec<_>>())
        })
        .collect();
    let table_of = |index: &str| -> &str {
        index_tables
            .get(index)
            .unwrap_or_else(|| panic!("plan names index {index}, missing from the schema"))
    };

    let mut checked = 0;
    let mut wrong = Vec::new();
    for (_, list) in REGISTRIES {
        for file in list() {
            if !matches!(file.schema, Schema::App) || file.module.starts_with(IMPORT_MODULE) {
                continue;
            }
            for declared in file.declared {
                let (name, texts) = match declared {
                    Declared::Statement(one) => {
                        (one.name(), vec![(String::new(), one.text().to_owned())])
                    }
                    Declared::Family(family) => {
                        (family.name(), family.combinations().unwrap_or_default())
                    }
                    Declared::Fragment(_) | Declared::Row(_) => continue,
                };
                for (label, text) in texts {
                    let aliases_per_table: Vec<Vec<String>> = table_rules
                        .iter()
                        .map(|(table, _, alias_re, _)| {
                            let mut names = vec![(*table).to_owned()];
                            names.extend(
                                alias_re
                                    .captures_iter(&text)
                                    .map(|found| found[1].to_owned())
                                    .filter(|found| !keyword.is_match(found)),
                            );
                            names
                        })
                        .collect();
                    let mut statement = app
                        .prepare(&format!("EXPLAIN QUERY PLAN {text}"))
                        .expect("registered statement prepares");
                    let mut rows = statement.raw_query();
                    while let Some(row) = rows.next().expect("plan row reads") {
                        let detail: String = row.get(3).expect("plan detail reads");
                        for (at, (table, low_keys, _, allowed)) in
                            table_rules.iter_mut().enumerate()
                        {
                            // A plain scan names only an alias; an index names its table.
                            let walks = if let Some(found) = scan_re.captures(&detail) {
                                match found.get(2) {
                                    Some(index) => table_of(index.as_str()) == *table,
                                    None => {
                                        aliases_per_table[at].iter().any(|one| *one == found[1])
                                    }
                                }
                            } else if let Some(found) = search_re.captures(&detail) {
                                table_of(&found[1]) == *table
                                    && found[2].split(" AND ").all(|term| {
                                        column_re.find(term).is_some_and(|column| {
                                            low_keys.contains(&column.as_str())
                                        })
                                    })
                            } else {
                                false
                            };
                            if walks {
                                match allowed
                                    .iter_mut()
                                    .find(|(entry, _)| allows(entry, name, &label))
                                {
                                    Some((_, used)) => *used = true,
                                    None => {
                                        wrong.push(format!("[{table}] {name} {label}: {detail}"))
                                    }
                                }
                            }
                        }
                    }
                    checked += 1;
                }
            }
        }
    }
    for (table, _, _, allowed) in &table_rules {
        for (entry, used) in allowed {
            if !used {
                wrong.push(format!(
                    "[{table}] {entry}: listed in allowlist, but no longer walks {table} (or no longer exists); remove the entry"
                ));
            }
        }
    }
    assert!(checked > 0, "no statement checked");
    assert!(
        wrong.is_empty(),
        "statements that walk guarded large tables with no statistics:\n{}",
        wrong.join("\n")
    );
}

/// With no statistics (every first scan), the scan's per-file album lookup
/// and the run end's moved-track check reach their rows by key. The album
/// lookup never walks the live albums (`retired_into_album_id IS NULL`
/// holds for nearly all of them), and the moved-track check never walks
/// every move of the run for each track. Either walk grows with the rows
/// already there: the first made a 100,000-file first scan five times
/// slower by its end, the second makes a large retag's run end quadratic.
/// The discovery count seeks each scope's current files instead of walking
/// every inventory row of the run: inside the write it ran past the budget
/// on a 500,000-file library (#900). An index window's already-handled
/// check is reached by key and the compilation pre-pass reads a folder by
/// depth, so splitting a window that ran out of time makes it cheaper.
/// Lifting a held folder reads only the tracks that went missing in the
/// run, never the whole root once per held folder.
#[test]
fn scan_lookups_reach_albums_and_moves_by_key() {
    let dir = crate::common::ScratchDir::new("scan-plans");
    let path = dir.join("app.db");
    crate::common::migrated_db(&path);
    let app = rusqlite::Connection::open(&path).expect("template copy opens");
    let walks = [
        (
            "droppedneedle_library::scan::sql::ALBUMS_FOR_GROUPING",
            Regex::new(r"^SCAN local_albums|idx_local_albums_retired").unwrap(),
        ),
        (
            "droppedneedle_library::scan::sql::DEPARTED_FROM",
            Regex::new(r"^SEARCH m USING (?:COVERING )?INDEX \w+ \(run_id=\?\)$").unwrap(),
        ),
        (
            "droppedneedle_library::scan::sql::REGROUPED_COUNTS",
            Regex::new(r"^SEARCH m USING (?:COVERING )?INDEX \w+ \(run_id=\?\)$").unwrap(),
        ),
        (
            "droppedneedle_library::scan::sql::STAMP_DEPARTURE_ARRIVAL",
            Regex::new(r"^SCAN|\(run_id=\?\)$").unwrap(),
        ),
        (
            "droppedneedle_library::scan::sql::DROP_RETURNED_DEPARTURE",
            Regex::new(r"^SCAN|\(run_id=\?\)$").unwrap(),
        ),
        (
            "droppedneedle_library::identify::sql::INPUT_ALREADY_HANDLED",
            Regex::new(r"idx_identify_jobs_claim \(state=\?\)|^SCAN library_identify_jobs")
                .unwrap(),
        ),
        (
            "droppedneedle_library::scan::sql::FOLDER_FILES",
            Regex::new(
                r"^SCAN t\b|^SEARCH t USING (?:COVERING )?INDEX \w+ \((?:root_id=\?|root_id=\? AND <expr>=\?|root_id=\? AND relative_path.*)\)$",
            )
            .unwrap(),
        ),
        (
            "droppedneedle_library::scan::sql::FOLDER_PATHS",
            Regex::new(
                r"^SCAN t\b|^SEARCH t USING (?:COVERING )?INDEX \w+ \((?:root_id=\?|root_id=\? AND <expr>=\?|root_id=\? AND relative_path.*)\)$",
            )
            .unwrap(),
        ),
        (
            "droppedneedle_library::scan::sql::ROOT_FILES",
            Regex::new(r"^SCAN t\b|^SEARCH t USING (?:COVERING )?INDEX \w+ \(root_id=\?\)$")
                .unwrap(),
        ),
        (
            "droppedneedle_library::scan::sql::ROOT_PATHS",
            Regex::new(r"^SCAN t\b|^SEARCH t USING (?:COVERING )?INDEX \w+ \(root_id=\?\)$")
                .unwrap(),
        ),
        (
            "droppedneedle_library::identify::sql::NEXT_CLAIMABLE_JOB",
            Regex::new(
                r"MULTI-INDEX OR|^SCAN library_identify_jobs|FOR LAST \d+ TERMS OF ORDER BY",
            )
            .unwrap(),
        ),
        (
            "droppedneedle_library::scan::sql::CURRENT_INVENTORY_COUNT",
            Regex::new(r"^(?:SCAN i\b|SEARCH i USING (?:COVERING )?INDEX \w+ \(run_id=\?\)$)")
                .unwrap(),
        ),
    ];
    let texts: BTreeMap<&str, String> = droppedneedle_library::test_support::statement_files()
        .into_iter()
        .flat_map(|file| file.declared)
        .filter_map(|declared| match declared {
            Declared::Statement(one) => Some((one.name(), one.text().to_owned())),
            _ => None,
        })
        .collect();
    let mut wrong = Vec::new();
    let mut check = |walks: &[(&str, Regex)]| {
        for (name, walk) in walks {
            let Some(text) = texts.get(name) else {
                wrong.push(format!("{name}: not registered"));
                continue;
            };
            let mut statement = app
                .prepare(&format!("EXPLAIN QUERY PLAN {text}"))
                .expect("registered statement prepares");
            let mut rows = statement.raw_query();
            while let Some(row) = rows.next().expect("plan row reads") {
                let detail: String = row.get(3).expect("plan detail reads");
                if walk.is_match(&detail) {
                    wrong.push(format!("{name}: {detail}"));
                }
            }
        }
    };
    check(&walks);
    // After an upgrade the analyze pass reaches a new index one step at a
    // time: until then the other indexes have statistics and it has none.
    // The hold-lift check must still read only the tracks the run lost.
    app.execute_batch(
        "ANALYZE library_scan_held_scopes; \
         INSERT INTO sqlite_stat1 VALUES \
         ('local_tracks', 'idx_local_tracks_availability', '300000 150000 1000 1'); \
         ANALYZE sqlite_schema;",
    )
    .expect("statistics load");
    let hold_walk = || {
        Regex::new(r"^SCAN t\b|^SEARCH t USING (?:COVERING )?INDEX \w+ \(root_id=\?\)$").unwrap()
    };
    check(&[
        (
            "droppedneedle_library::scan::sql::SETTLED_HOLD_KEYS",
            hold_walk(),
        ),
        ("droppedneedle_library::scan::sql::ROWS_LET_GO", hold_walk()),
    ]);
    assert!(
        wrong.is_empty(),
        "scan lookups that walk:\n{}",
        wrong.join("\n")
    );
}

/// The runner's `-- no-transaction` path and the table-rebuild recipe in the
/// kernel's `db::migrate` module doc, proven on a parent that cascade,
/// restrict and set-null children point at.
mod rebuild {
    use std::path::{Path, PathBuf};

    use droppedneedle_kernel::db::{Chain, Migration, SchemaError, migrate, open_connection};
    use regex::Regex;
    use rusqlite::Connection;

    use crate::common::ScratchDir;

    const BASE: &str = r#"
CREATE TABLE p (id TEXT PRIMARY KEY, name TEXT NOT NULL) STRICT;
CREATE INDEX p_name ON p (name);
CREATE TABLE p_log (id TEXT NOT NULL, name TEXT NOT NULL) STRICT;
CREATE TRIGGER p_renamed AFTER UPDATE OF name ON p
BEGIN INSERT INTO p_log (id, name) VALUES (NEW.id, NEW.name); END;
CREATE TABLE c_cascade (id INTEGER PRIMARY KEY,
    p_id TEXT NOT NULL REFERENCES p (id) ON DELETE CASCADE) STRICT;
CREATE INDEX c_cascade_p ON c_cascade (p_id);
CREATE TABLE c_restrict (id INTEGER PRIMARY KEY,
    p_id TEXT NOT NULL REFERENCES p (id) ON DELETE RESTRICT) STRICT;
CREATE INDEX c_restrict_p ON c_restrict (p_id);
CREATE TABLE c_set_null (id INTEGER PRIMARY KEY,
    p_id TEXT REFERENCES p (id) ON DELETE SET NULL) STRICT;
CREATE INDEX c_set_null_p ON c_set_null (p_id);
CREATE TABLE c_keyed (p_id TEXT NOT NULL REFERENCES p (id) ON DELETE CASCADE,
    tag TEXT NOT NULL, PRIMARY KEY (p_id, tag)) STRICT, WITHOUT ROWID;
CREATE TABLE other (id INTEGER PRIMARY KEY) STRICT;
CREATE TABLE other_child (id INTEGER PRIMARY KEY, other_id INTEGER REFERENCES other (id)) STRICT;
CREATE INDEX other_child_other ON other_child (other_id);
PRAGMA user_version = 1;
"#;

    const RECIPE: &str = r#"-- no-transaction
PRAGMA foreign_keys=OFF;
BEGIN IMMEDIATE;
CREATE TEMP TABLE rebuild_guard (ok INTEGER NOT NULL CHECK (ok = 1)) STRICT;
INSERT INTO rebuild_guard SELECT (SELECT foreign_keys FROM pragma_foreign_keys) = 0;
INSERT INTO rebuild_guard SELECT (SELECT user_version FROM pragma_user_version) < 2;
CREATE TEMP TABLE rebuild_orphans AS
    SELECT "table" AS child, rowid AS row, parent, fkid FROM pragma_foreign_key_check;
CREATE TABLE p_new (id TEXT PRIMARY KEY, name TEXT NOT NULL,
    added_at INTEGER NOT NULL DEFAULT 0) STRICT;
INSERT INTO p_new (rowid, id, name, added_at) SELECT rowid, id, name, 0 FROM p;
DROP TABLE p;
ALTER TABLE p_new RENAME TO p;
CREATE INDEX p_name ON p (name);
CREATE TRIGGER p_renamed AFTER UPDATE OF name ON p
BEGIN INSERT INTO p_log (id, name) VALUES (NEW.id, NEW.name); END;
INSERT INTO rebuild_guard SELECT NOT EXISTS (
    SELECT 1 FROM (
        SELECT "table" AS child, rowid AS row, parent, fkid, COUNT(*) AS n
        FROM pragma_foreign_key_check GROUP BY 1, 2, 3, 4) AS now
    WHERE now.n > (SELECT COUNT(*) FROM rebuild_orphans AS before
        WHERE before.child = now.child AND before.row IS now.row
            AND before.parent = now.parent AND before.fkid = now.fkid));
DROP TABLE rebuild_guard;
DROP TABLE rebuild_orphans;
PRAGMA user_version = 2;
COMMIT;
PRAGMA foreign_keys=ON;
"#;

    const FK_OFF_GUARD: &str =
        "INSERT INTO rebuild_guard SELECT (SELECT foreign_keys FROM pragma_foreign_keys) = 0;\n";

    fn step(version: i64, sql: &str) -> Migration<'_> {
        Migration {
            version,
            name: "step",
            sql,
        }
    }

    fn run(
        connection: Connection,
        migrations: &[Migration<'_>],
    ) -> Result<Connection, SchemaError> {
        migrate(connection, &Chain::new(migrations, None))
    }

    fn rebuilt_by(recipe: &str) -> [Migration<'_>; 2] {
        [step(1, BASE), step(2, recipe)]
    }

    /// A file database at the base, on a connection opened as boot opens
    /// one: foreign keys on.
    fn based(dir: &ScratchDir) -> (Connection, PathBuf) {
        let path = dir.join("rebuild.db");
        let connection = run(open_connection(&path).unwrap(), &[step(1, BASE)]).unwrap();
        (connection, path)
    }

    /// Parents inserted out of key order, so rowid order is not key order.
    fn seed(connection: &Connection, restrict: bool) {
        let mut sql = String::from(
            "INSERT INTO p (id, name) VALUES ('c', 'Cee'), ('a', 'Ay'), ('b', 'Bee');
             INSERT INTO c_cascade (id, p_id) VALUES (1, 'a'), (2, 'b'), (3, 'c');
             INSERT INTO c_set_null (id, p_id) VALUES (1, 'a'), (2, 'c');",
        );
        if restrict {
            sql.push_str("INSERT INTO c_restrict (id, p_id) VALUES (1, 'b'), (2, 'c');");
        }
        connection.execute_batch(&sql).unwrap();
    }

    /// One orphan in a table the rebuild never touches.
    fn seed_unrelated_orphan(connection: &Connection) {
        connection
            .execute_batch(
                "PRAGMA foreign_keys = OFF;
                 INSERT INTO other_child (id, other_id) VALUES (1, 99);
                 PRAGMA foreign_keys = ON;",
            )
            .unwrap();
    }

    type Child = (i64, Option<String>);

    fn rows(connection: &Connection, sql: &str) -> Vec<Child> {
        connection
            .prepare(sql)
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn children(connection: &Connection) -> Vec<Vec<Child>> {
        ["c_cascade", "c_restrict", "c_set_null"]
            .iter()
            .map(|table| {
                rows(
                    connection,
                    &format!("SELECT id, p_id FROM {table} ORDER BY id"),
                )
            })
            .collect()
    }

    /// Every schema row except the rebuilt table's own `CREATE TABLE`.
    fn schema_but_p(connection: &Connection) -> Vec<(String, String, String, String)> {
        connection
            .prepare(
                "SELECT type, name, tbl_name, COALESCE(sql, '') FROM sqlite_schema \
                 WHERE NOT (type = 'table' AND name = 'p') ORDER BY type, name",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn scalar(connection: &Connection, sql: &str) -> i64 {
        super::scalar(connection, sql)
    }

    /// Every row of every table and the stamp, read over a connection of
    /// its own.
    fn snapshot(path: &Path) -> Vec<String> {
        let connection = Connection::open(path).unwrap();
        let stamp: i64 = scalar(&connection, "PRAGMA user_version");
        let mut out = vec![format!("user_version {stamp}")];
        let schema: Vec<(String, String, Option<String>)> = connection
            .prepare("SELECT type, name, sql FROM sqlite_schema ORDER BY type, name")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        for (kind, name, sql) in schema {
            out.push(format!("{kind} {name} {sql:?}"));
            if kind != "table" {
                continue;
            }
            let mut statement = connection
                .prepare(&format!("SELECT * FROM \"{name}\""))
                .unwrap();
            let width = statement.column_count();
            let mut table: Vec<String> = statement
                .query_map([], |row| {
                    (0..width)
                        .map(|at| row.get::<_, rusqlite::types::Value>(at))
                        .collect::<Result<Vec<_>, _>>()
                        .map(|values| format!("{name} {values:?}"))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect();
            table.sort();
            out.extend(table);
        }
        out
    }

    fn execute_failure(error: SchemaError) -> String {
        match error {
            SchemaError::Failed { version: 2, source } => source.to_string(),
            other => panic!("expected migration 2 to fail, got {other:?}"),
        }
    }

    /// The recipe rebuilds the parent through the production runner: every
    /// child row stays and points at its parent, the rest of the schema is
    /// unchanged, rowid order holds, foreign keys are back on for the same
    /// connection, and the keys still act.
    #[test]
    fn the_recipe_rebuilds_a_parent_and_keeps_every_child() {
        let dir = ScratchDir::new("rebuild-keep");
        let (connection, _) = based(&dir);
        seed(&connection, true);
        let children_before = children(&connection);
        let schema_before = schema_but_p(&connection);
        let order_before = rows(&connection, "SELECT rowid, id FROM p ORDER BY rowid");

        let connection = run(connection, &rebuilt_by(RECIPE)).unwrap();

        assert_eq!(children(&connection), children_before, "no child row moved");
        assert_eq!(
            scalar(&connection, "SELECT COUNT(*) FROM pragma_foreign_key_check"),
            0,
            "every child points at its parent"
        );
        assert_eq!(
            schema_but_p(&connection),
            schema_before,
            "indexes, triggers and the children's schema are unchanged"
        );
        assert_eq!(
            rows(&connection, "SELECT rowid, id FROM p ORDER BY rowid"),
            order_before
        );
        assert_eq!(scalar(&connection, "PRAGMA foreign_keys"), 1);
        assert_eq!(scalar(&connection, "PRAGMA user_version"), 2);
        assert_eq!(
            super::column_names(&connection, "p"),
            ["id", "name", "added_at"],
            "the rebuild took effect"
        );

        connection
            .execute("DELETE FROM p WHERE id = 'a'", [])
            .unwrap();
        assert_eq!(
            scalar(
                &connection,
                "SELECT COUNT(*) FROM c_cascade WHERE p_id = 'a'"
            ),
            0,
            "the cascade fires"
        );
        assert_eq!(
            rows(&connection, "SELECT id, p_id FROM c_set_null WHERE id = 1"),
            [(1, None)],
            "set null fires"
        );
        assert!(
            connection
                .execute("DELETE FROM p WHERE id = 'b'", [])
                .is_err(),
            "restrict still refuses"
        );
        connection
            .execute("UPDATE p SET name = 'Cy' WHERE id = 'c'", [])
            .unwrap();
        assert_eq!(
            scalar(&connection, "SELECT COUNT(*) FROM p_log"),
            1,
            "the trigger fires"
        );
    }

    /// An old orphan in another table does not block the rebuild; a rebuild
    /// that makes a new orphan is refused and leaves the database exactly
    /// as it was, its stamp included. A WITHOUT ROWID child reports every
    /// orphan with a NULL rowid, so one old orphan there must not let a new
    /// one through either.
    #[test]
    fn a_rebuild_refuses_every_new_orphan() {
        let dir = ScratchDir::new("rebuild-orphan");
        let (connection, _) = based(&dir);
        seed(&connection, true);
        seed_unrelated_orphan(&connection);
        let connection = run(connection, &rebuilt_by(RECIPE)).unwrap();
        assert_eq!(scalar(&connection, "PRAGMA user_version"), 2);

        let dir = ScratchDir::new("rebuild-new-orphan");
        let (connection, path) = based(&dir);
        seed(&connection, true);
        seed_unrelated_orphan(&connection);
        let before = snapshot(&path);
        let orphaning = RECIPE.replace("0 FROM p;", "0 FROM p WHERE id <> 'a';");
        assert_ne!(orphaning, RECIPE);

        let error = run(connection, &rebuilt_by(&orphaning)).unwrap_err();
        assert!(
            execute_failure(error).contains("CHECK constraint failed"),
            "the guard after the copy refuses"
        );
        assert_eq!(snapshot(&path), before, "the database is as it was");

        let dir = ScratchDir::new("rebuild-keyed-orphan");
        let (connection, path) = based(&dir);
        connection
            .execute_batch(
                "INSERT INTO p (id, name) VALUES ('c', 'Cee'), ('a', 'Ay'), ('b', 'Bee');
                 INSERT INTO c_keyed (p_id, tag) VALUES ('a', 'x'), ('b', 'x');
                 PRAGMA foreign_keys = OFF;
                 INSERT INTO c_keyed (p_id, tag) VALUES ('gone', 'x');
                 PRAGMA foreign_keys = ON;",
            )
            .unwrap();
        let before = snapshot(&path);
        let orphaning = RECIPE.replace("0 FROM p;", "0 FROM p WHERE id <> 'a';");

        let error = run(connection, &rebuilt_by(&orphaning)).unwrap_err();
        assert!(
            execute_failure(error).contains("CHECK constraint failed"),
            "without rowid: the guard after the copy refuses"
        );
        assert_eq!(
            snapshot(&path),
            before,
            "without rowid: the database is as it was"
        );
    }

    /// The naive versions of the recipe fail, so each step it adds is
    /// needed.
    #[test]
    fn the_naive_rebuilds_fail() {
        // Without the first line and its own BEGIN and COMMIT, the file runs
        // inside the runner's transaction, where foreign_keys=OFF does
        // nothing and DROP TABLE empties the children. The guard that
        // foreign keys are off is what catches that, so it goes too.
        let wrapped = RECIPE
            .replace("-- no-transaction\n", "")
            .replace("BEGIN IMMEDIATE;\n", "")
            .replace("COMMIT;\n", "")
            .replace(FK_OFF_GUARD, "");
        let dir = ScratchDir::new("rebuild-naive-wrapped");
        let (connection, _) = based(&dir);
        seed(&connection, false);
        let connection = run(connection, &rebuilt_by(&wrapped)).unwrap();
        assert_eq!(
            scalar(&connection, "SELECT COUNT(*) FROM c_cascade"),
            0,
            "the children cascade"
        );
        assert_eq!(
            scalar(
                &connection,
                "SELECT COUNT(*) FROM c_set_null WHERE p_id IS NULL"
            ),
            2,
            "the set-null children lose their parent"
        );

        // With that guard kept, the same wrapped file is refused instead.
        let guarded = wrapped.replace(
            "CREATE TEMP TABLE rebuild_orphans",
            &format!("{FK_OFF_GUARD}CREATE TEMP TABLE rebuild_orphans"),
        );
        let dir = ScratchDir::new("rebuild-naive-guarded");
        let (connection, path) = based(&dir);
        seed(&connection, true);
        let error = run(connection, &rebuilt_by(&guarded)).unwrap_err();
        assert!(execute_failure(error).contains("CHECK constraint failed"));
        let connection = Connection::open(&path).unwrap();
        assert_eq!(scalar(&connection, "SELECT COUNT(*) FROM c_cascade"), 3);
        drop(connection);

        // Renaming the old table first: SQLite rewrites every child's
        // REFERENCES to the old name, so its drop leaves them pointing at
        // nothing, and the guard after the copy refuses.
        let renamed_first = RECIPE.replace(
            "DROP TABLE p;\nALTER TABLE p_new RENAME TO p;\n",
            "ALTER TABLE p RENAME TO p_old;\nALTER TABLE p_new RENAME TO p;\nDROP TABLE p_old;\n",
        );
        assert_ne!(renamed_first, RECIPE);
        let dir = ScratchDir::new("rebuild-naive-renamed");
        let (connection, path) = based(&dir);
        seed(&connection, true);
        let before = snapshot(&path);
        let error = run(connection, &rebuilt_by(&renamed_first)).unwrap_err();
        assert!(execute_failure(error).contains("CHECK constraint failed"));
        assert_eq!(snapshot(&path), before);
        // Without that guard it commits, and the children name the old table.
        let after_copy =
            Regex::new(r"(?s)INSERT INTO rebuild_guard SELECT NOT EXISTS \(.*?\);\n").unwrap();
        let unguarded = after_copy.replace(&renamed_first, "").into_owned();
        assert_ne!(unguarded, renamed_first);
        let connection = run(open_connection(&path).unwrap(), &rebuilt_by(&unguarded)).unwrap();
        let child: String = connection
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE name = 'c_cascade'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(child.contains("p_old"), "{child}");

        // The recipe run inside the runner's transaction fails on its own
        // BEGIN and changes nothing.
        let inside = RECIPE.replace("-- no-transaction\n", "");
        let dir = ScratchDir::new("rebuild-naive-inside");
        let (connection, path) = based(&dir);
        seed(&connection, true);
        let before = snapshot(&path);
        let error = run(connection, &rebuilt_by(&inside)).unwrap_err();
        let error = execute_failure(error);
        assert!(
            error.contains("cannot start a transaction within a transaction"),
            "{error}"
        );
        assert_eq!(snapshot(&path), before);
    }

    /// The stamp is the only record. A no-transaction file whose COMMIT
    /// landed before a restart is not run again (its own guard would refuse
    /// a second run), and a stamp past the newest file is refused with
    /// nothing changed.
    #[test]
    fn a_committed_file_never_runs_again() {
        let dir = ScratchDir::new("rebuild-committed");
        let (connection, path) = based(&dir);
        seed(&connection, true);
        connection.execute_batch(RECIPE).unwrap();
        drop(connection);
        let committed = snapshot(&path);
        let rerun = Connection::open(&path)
            .unwrap()
            .execute_batch(RECIPE)
            .unwrap_err();
        assert!(
            rerun.to_string().contains("CHECK constraint failed"),
            "the file refuses to run twice"
        );

        let connection = run(open_connection(&path).unwrap(), &rebuilt_by(RECIPE)).unwrap();
        assert_eq!(scalar(&connection, "SELECT COUNT(*) FROM c_cascade"), 3);
        assert_eq!(scalar(&connection, "PRAGMA foreign_keys"), 1);
        drop(connection);
        assert_eq!(snapshot(&path), committed);

        let connection = Connection::open(&path).unwrap();
        connection.pragma_update(None, "user_version", 3).unwrap();
        drop(connection);
        let ahead = snapshot(&path);
        let error = run(open_connection(&path).unwrap(), &rebuilt_by(RECIPE)).unwrap_err();
        assert!(
            matches!(
                error,
                SchemaError::TooNew {
                    found: 3,
                    latest: 2
                }
            ),
            "{error:?}"
        );
        assert_eq!(snapshot(&path), ahead, "nothing changed");
    }

    /// What is wrong with a no-transaction file's shape, by the recipe.
    fn shape_problems(migration: &Migration<'_>) -> Vec<String> {
        let lines: Vec<&str> = migration
            .sql
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        let mut problems = Vec::new();
        let opening = [
            "-- no-transaction",
            "PRAGMA foreign_keys=OFF;",
            "BEGIN IMMEDIATE;",
        ];
        if lines.get(..3) != Some(&opening[..]) {
            problems.push("does not open with the recipe's three lines".to_owned());
        }
        let commits: Vec<usize> = (0..lines.len())
            .filter(|at| lines[*at] == "COMMIT;")
            .collect();
        let stamp = format!("PRAGMA user_version = {};", migration.version);
        match commits[..] {
            [at] if at > 0 && lines[at - 1] == stamp => {}
            [_] => problems.push(format!("COMMIT is not preceded by `{stamp}`")),
            _ => problems.push(format!("has {} COMMIT lines, not one", commits.len())),
        }
        if lines.last() != Some(&"PRAGMA foreign_keys=ON;") {
            problems.push("does not end with `PRAGMA foreign_keys=ON;`".to_owned());
        }
        problems
    }

    /// Every shipped no-transaction migration has the recipe's shape, and
    /// every migration that sets foreign keys is one.
    #[test]
    fn no_transaction_migrations_follow_the_recipe() {
        assert_eq!(shape_problems(&step(2, RECIPE)), Vec::<String>::new());
        assert_eq!(shape_problems(&step(3, RECIPE)).len(), 1);

        let sets_foreign_keys = Regex::new(r"(?i)PRAGMA\s+foreign_keys\s*=").unwrap();
        let mut wrong = Vec::new();
        for migration in droppedneedle_kernel::schema::MIGRATIONS {
            if migration.no_transaction() {
                for problem in shape_problems(migration) {
                    wrong.push(format!("{}: {problem}", migration.version));
                }
            } else if sets_foreign_keys.is_match(migration.sql) {
                wrong.push(format!(
                    "{}: sets foreign_keys without `-- no-transaction`",
                    migration.version
                ));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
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

/// 0186 adds the 10 targeted lookup/partial indexes and drops the 9 strictly
/// redundant indexes cleanly when upgrading from 0185.
#[test]
fn efficiency_indexes_upgrade_adds_targeted_and_drops_redundant() {
    let dir = ScratchDir::new("efficiency-indexes-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 186)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 185);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 186);

    let indexes = texts(
        &connection,
        "SELECT name FROM sqlite_master WHERE type = 'index'",
        [],
    );
    for added in [
        "idx_catalog_playlist_tracks_album_id",
        "idx_library_publish_journal_open",
        "idx_management_plan_bundle",
        "idx_durable_jobs_prune",
        "idx_durable_jobs_active",
        "idx_download_tasks_search_job_id",
        "idx_download_attempts_warnings",
        "idx_local_artists_converged_mbid",
        "idx_library_operation_jobs_recent",
        "idx_auth_tokens_revoked",
    ] {
        assert!(
            indexes.iter().any(|name| name == added),
            "expected index {added} to exist after 0186"
        );
    }
    for dropped in [
        "idx_local_albums_search",
        "idx_management_plan_cursor",
        "idx_management_baseline_track",
        "idx_management_metadata_lookup",
        "idx_download_tasks_user",
        "idx_quarantine_lookup",
        "idx_acquire_followed_artists_user",
        "idx_scan_failures_run",
        "idx_plugin_tick_state_plugin",
    ] {
        assert!(
            !indexes.iter().any(|name| name == dropped),
            "expected redundant index {dropped} to be dropped by 0186"
        );
    }
}

/// 0188 adds `sidebar_expanded` to `app_user_appearances`, defaulting existing
/// rows to 0 (collapsed), allowing 0 and 1, and refusing values outside 0/1.
#[test]
fn sidebar_expanded_upgrade_defaults_existing_rows_and_checks_bounds() {
    let dir = ScratchDir::new("sidebar-expanded-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 188)
        .expect("migration 0188 must be registered");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 187);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'Ada', 1);
             INSERT INTO app_user_appearances
                 (user_id, theme, custom_css, custom_css_enabled, updated_at)
             VALUES ('u1', 'dark', 'a {}', 1, 10);",
        )
        .unwrap();
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 188);

    let row: (Option<String>, String, i64, i64) = connection
        .query_row(
            "SELECT theme, custom_css, custom_css_enabled, sidebar_expanded \
             FROM app_user_appearances WHERE user_id = 'u1'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(row, (Some("dark".to_owned()), "a {}".to_owned(), 1, 0));

    connection
        .execute(
            "UPDATE app_user_appearances SET sidebar_expanded = 1 WHERE user_id = 'u1'",
            [],
        )
        .unwrap();
    assert_eq!(
        scalar(
            &connection,
            "SELECT sidebar_expanded FROM app_user_appearances WHERE user_id = 'u1'"
        ),
        1
    );
    connection
        .execute(
            "UPDATE app_user_appearances SET sidebar_expanded = 0 WHERE user_id = 'u1'",
            [],
        )
        .unwrap();
    assert_eq!(
        scalar(
            &connection,
            "SELECT sidebar_expanded FROM app_user_appearances WHERE user_id = 'u1'"
        ),
        0
    );

    for bad in [-1_i64, 2] {
        let err = connection
            .execute(
                "UPDATE app_user_appearances SET sidebar_expanded = ?1 WHERE user_id = 'u1'",
                [bad],
            )
            .unwrap_err();
        assert!(
            err.to_string().contains("CHECK constraint failed"),
            "sidebar_expanded = {bad}: {err}"
        );
    }
}

/// 0189 adds the covering `(provider, entity_kind, expires_at, payload_sha256)`
/// index on `library_management_metadata_snapshots`, drops the unused
/// `idx_management_metadata_expiry` index, and keeps the chunked expired-snapshot
/// prune query on the covering index even after `PRAGMA analysis_limit=1000; ANALYZE;`.
#[test]
fn metadata_snapshots_expiry_index_upgrade_covers_prune_query() {
    let dir = ScratchDir::new("metadata-snapshots-expiry-index-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 189)
        .expect("migration 0189 must be registered");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 188);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let mut connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 189);

    let indexes = texts(
        &connection,
        "SELECT name FROM sqlite_master WHERE type = 'index'",
        [],
    );
    assert!(
        indexes
            .iter()
            .any(|name| name == "idx_management_metadata_provider_kind_expiry"),
        "expected idx_management_metadata_provider_kind_expiry to exist after 0189"
    );
    assert!(
        !indexes
            .iter()
            .any(|name| name == "idx_management_metadata_expiry"),
        "expected unused idx_management_metadata_expiry to be dropped by 0189"
    );

    // Seed enough rows that `PRAGMA analysis_limit=1000; ANALYZE;` produces
    // real sqlite_stat1 entries for both snapshots and album identities.
    {
        let tx = connection.transaction().unwrap();
        tx.execute(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
             VALUES ('ar-1', 'Artist', 'artist', 'person', 1, 1)",
            [],
        )
        .unwrap();
        let input_hash = "a".repeat(64);
        let mut snap_stmt = tx
            .prepare(
                "INSERT INTO library_management_metadata_snapshots
                 (id, provider, entity_kind, entity_id, input_hash,
                  canonical_payload_json, payload_sha256, fetched_at, expires_at)
                 VALUES (?1, 'musicbrainz', 'release', ?2, ?3, '{}', ?4, ?5, ?6)",
            )
            .unwrap();
        for i in 0..2000usize {
            let expires_at = if i < 100 { 100_i64 } else { 10_000_000_i64 };
            snap_stmt
                .execute(rusqlite::params![
                    format!("snap-{i}"),
                    format!("rel-{i}"),
                    input_hash,
                    format!("{i:064x}"),
                    10_i64,
                    expires_at,
                ])
                .unwrap();
        }
        drop(snap_stmt);
        let mut album_stmt = tx
            .prepare(
                "INSERT INTO local_albums
                 (id, root_id, grouping_key, title, title_folded, album_artist_id,
                  grouping_source, created_at, updated_at)
                 VALUES (?1, 'r-1', ?2, 'T', 't', 'ar-1', 'automatic', 1, 1)",
            )
            .unwrap();
        let mut ident_stmt = tx
            .prepare(
                "INSERT INTO local_album_external_identities
                 (local_album_id, provider, release_group_mbid, release_mbid,
                  decision_source, selected_at)
                 VALUES (?1, 'musicbrainz', ?2, ?3, 'automatic', 1)",
            )
            .unwrap();
        for i in 0..500usize {
            let album_id = format!("al-{i}");
            album_stmt
                .execute(rusqlite::params![album_id, format!("gk-{i}")])
                .unwrap();
            ident_stmt
                .execute(rusqlite::params![
                    album_id,
                    format!("rg-{i}"),
                    format!("rel-{i}"),
                ])
                .unwrap();
        }
        drop(album_stmt);
        drop(ident_stmt);
        tx.commit().unwrap();
    }
    connection
        .execute_batch("PRAGMA analysis_limit = 1000; ANALYZE;")
        .unwrap();

    let prune_sql = droppedneedle_library::test_support::statement_files()
        .into_iter()
        .flat_map(|file| file.declared)
        .find_map(|declared| match declared {
            Declared::Statement(one)
                if one.name()
                    == "droppedneedle_library::sql::PRUNE_EXPIRED_METADATA_SNAPSHOTS_CHUNK" =>
            {
                Some(one.text().to_owned())
            }
            _ => None,
        })
        .expect("PRUNE_EXPIRED_METADATA_SNAPSHOTS_CHUNK must be registered");

    let mut plan_stmt = connection
        .prepare(&format!("EXPLAIN QUERY PLAN {prune_sql}"))
        .unwrap();
    let mut rows = plan_stmt.raw_query();
    let mut lines = Vec::new();
    while let Some(row) = rows.next().unwrap() {
        lines.push(row.get::<_, String>(3).unwrap());
    }
    let plan = lines.join("\n");
    assert!(
        plan.contains("COVERING INDEX idx_management_metadata_provider_kind_expiry"),
        "expected covering expiry index in query plan:\n{plan}"
    );
    assert!(
        plan.contains("idx_local_album_identity_release_lower"),
        "expected idx_local_album_identity_release_lower in query plan:\n{plan}"
    );
}

#[test]
fn lastfm_scrobbling_only_upgrade_strips_read_tables_and_preserves_scrobbling() {
    use droppedneedle_catalog::discover::models::{EvidenceSource, PickEvidence};

    let dir = ScratchDir::new("lastfm-scrobbling-only-upgrade");
    let path = dir.join("app.db");

    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 190)
        .unwrap();
    migrate_file(&path, &Chain::new(&MIGRATIONS[..at], None)).unwrap();

    {
        let connection = Connection::open(&path).unwrap();
        assert_eq!(scalar(&connection, "PRAGMA user_version"), 189);

        connection
            .execute_batch(
                "INSERT INTO auth_users (id, username, display_name, role, created_at)
                 VALUES ('u-1', 'harvey', 'Harvey', 'admin', 100);

                 INSERT INTO user_listening_prefs
                     (user_id, primary_music_source, scrobble_to_lastfm, scrobble_to_listenbrainz,
                      navidrome_handles_external_scrobbles, now_playing_visibility, updated_at,
                      auto_request_personal_mix)
                 VALUES ('u-1', 'lastfm', 1, 1, 0, 'track_hidden', 1234, 1);

                 INSERT INTO user_connections
                     (user_id, service, connection_data, enabled, created_at, updated_at)
                 VALUES ('u-1', 'lastfm', '{\"username\":\"lfm-user\"}', 1, 200, 300);

                 INSERT INTO catalog_artist_neighbours
                     (artist_mbid, source, rank, neighbour_mbid, neighbour_name, score)
                 VALUES
                     ('a-1', 'lastfm', 0, 'n-lfm', 'Last.fm Neighbour', 0.9),
                     ('a-1', 'listenbrainz_labs', 0, 'n-lb', 'LB Neighbour', 0.8);

                 INSERT INTO catalog_fact_fetches
                     (artist_mbid, kind, source, outcome, fetched_at, failures, due_at, read_at)
                 VALUES
                     ('a-1', 'neighbours', 'lastfm', 'found', 10, 0, 20, 10),
                     ('a-1', 'neighbours', 'listenbrainz_labs', 'found', 10, 0, 20, 10);

                 INSERT INTO catalog_discover_candidates
                     (user_id, release_group_mbid_lower, rank, kind, title, artist_mbid,
                      artist_name, credited_artist_mbids, support, group_support)
                 VALUES
                     ('u-1', 'rg-only-lfm', 0, 'new_artist', 'Only LFM',
                      'ar-1', 'Artist 1', '[]', 1.0, 1.0),
                     ('u-1', 'rg-mixed', 1, 'new_artist', 'Mixed',
                      'ar-2', 'Artist 2', '[]', 1.0, 1.0);

                 INSERT INTO catalog_discover_candidate_paths
                     (user_id, release_group_mbid_lower, path_no, kind, source, fetched_at,
                      artist_mbid, artist_name, named_by_labs, named_by_lastfm, link_closest_new,
                      fact_role, via_mbid, via_name, fact_artist_name)
                 VALUES
                     ('u-1', 'rg-only-lfm', 0, 'seed', 'lastfm', 10,
                      'seed-1', 'Seed 1', 0, 1, 0, NULL, NULL, NULL, NULL),
                     ('u-1', 'rg-mixed', 0, 'seed', 'lastfm', 10,
                      'seed-1', 'Seed 1', 0, 1, 0, NULL, NULL, NULL, NULL),
                     ('u-1', 'rg-mixed', 1, 'seed', 'listenbrainz_labs', 10,
                      'seed-1', 'Seed 1', 1, 1, 1, NULL, NULL, NULL, NULL),
                     ('u-1', 'rg-mixed', 2, 'fact', 'musicbrainz', 10,
                      'seed-1', 'Seed 1', 0, 0, 0, 'shared_member', 'via-1', 'Member', 'Band');

                 INSERT INTO catalog_cached_pages
                     (user_id, page, source, lastfm, listenbrainz, payload, built_at)
                 VALUES ('u-1', 'discover', 'musicbrainz.org', 1, 1, X'7B7D', 500);

                 INSERT INTO catalog_discover_tunings
                     (user_id, kind, target, target_name, created_at)
                 VALUES
                     ('u-1', 'not_this_source', 'lastfm', 'Last.fm', 10),
                     ('u-1', 'not_this_source', 'listenbrainz', 'ListenBrainz', 10),
                     ('u-1', 'less_from_seed', 'ar-9', 'Artist 9', 10);

                 INSERT INTO local_artists
                     (id, display_name, folded_name, kind, created_at, updated_at)
                 VALUES ('la-1', 'Local Artist', 'local artist', 'person', 1, 1);

                 INSERT INTO local_albums
                     (id, root_id, grouping_key, title, title_folded, album_artist_id,
                      grouping_source, created_at, updated_at)
                 VALUES ('lal-1', 'r-1', 'gk-1', 'Local Album', 'local album', 'la-1',
                         'automatic', 1, 1);

                 INSERT INTO local_tracks
                     (id, local_album_id, root_id, file_path, relative_path, path_hash,
                      file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                      album_title, album_title_folded, file_format, availability, ingest_source,
                      imported_at, membership_source)
                 VALUES ('lt-1', 'lal-1', 'r-1', '/m/track.flac', 'track.flac', 'h1',
                         1024, 1, 's1', 'Track', 'track', 'Local Album', 'local album',
                         'flac', 'indexed', 'scan', 1, 'automatic');

                 INSERT INTO local_track_genres
                     (local_track_id, position, name, folded_name, source, weight)
                 VALUES ('lt-1', 0, 'Indie Rock', 'indie rock', 'lastfm', 85);

                 INSERT INTO catalog_weekly_sets
                     (user_id, week_start_at, built_at, plays_counted, seeds, shelf_artists,
                      shelf_albums, linked, tastes)
                 VALUES ('u-1', 1000, 1001, 50, 5, 1, 1, 1, '[]');",
            )
            .unwrap();

        let legacy_evidence = serde_json::json!({
            "release_group_mbid": "rg-legacy",
            "title": "Legacy Pick",
            "artist_name": "Legacy Artist",
            "reason": {
                "kind": "source",
                "line": "Recommended by Last.fm",
                "artists": []
            },
            "seeds": [],
            "new_to_you": {
                "no_plays": true,
                "not_in_library": true
            },
            "listeners": 1200,
            "listeners_source": "lastfm",
            "found_by": "source_pick",
            "source": "lastfm",
            "source_read_at": 1000
        })
        .to_string();
        connection
            .execute(
                "INSERT INTO catalog_weekly_set_picks
                     (user_id, week_start_at, pick_no, release_group_mbid_lower,
                      release_group_mbid, title, artist_mbid, artist_name, reason_line, evidence)
                 VALUES ('u-1', 1000, 1, 'rg-legacy', 'RG-LEGACY', 'Legacy Pick',
                         'ar-legacy', 'Legacy Artist', 'Recommended by Last.fm', ?1)",
                [legacy_evidence],
            )
            .unwrap();
    }

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 190);

    // 1. user_listening_prefs drops primary_music_source and preserves all 7 surviving columns.
    let pref_cols = texts(
        &connection,
        "SELECT name FROM pragma_table_info('user_listening_prefs')",
        [],
    );
    assert!(!pref_cols.iter().any(|c| c == "primary_music_source"));
    let pref: (i64, i64, i64, String, i64, i64) = connection
        .query_row(
            "SELECT scrobble_to_lastfm, scrobble_to_listenbrainz,
                    navidrome_handles_external_scrobbles, now_playing_visibility,
                    updated_at, auto_request_personal_mix
             FROM user_listening_prefs WHERE user_id = 'u-1'",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(pref, (1, 1, 0, "track_hidden".to_owned(), 1234, 1));

    // 2. catalog_artist_neighbours, catalog_fact_fetches, and catalog_discover_candidate_paths
    // strip 'lastfm' rows, enforce narrowed CHECKs, recreate indexes, and prune orphan candidates.
    assert_eq!(
        texts(
            &connection,
            "SELECT source FROM catalog_artist_neighbours",
            [],
        ),
        vec!["listenbrainz_labs"]
    );
    assert!(
        connection
            .execute(
                "INSERT INTO catalog_artist_neighbours
                     (artist_mbid, source, rank, neighbour_mbid, score)
                 VALUES ('a-2', 'lastfm', 0, 'n-2', 0.5)",
                [],
            )
            .is_err()
    );

    assert_eq!(
        texts(&connection, "SELECT source FROM catalog_fact_fetches", []),
        vec!["listenbrainz_labs"]
    );
    assert!(
        connection
            .execute(
                "INSERT INTO catalog_fact_fetches
                     (artist_mbid, kind, source, due_at, read_at)
                 VALUES ('a-2', 'neighbours', 'lastfm', 1, 1)",
                [],
            )
            .is_err()
    );
    let fetch_indexes = texts(
        &connection,
        "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'catalog_fact_fetches'",
        [],
    );
    assert!(
        fetch_indexes
            .iter()
            .any(|n| n == "catalog_fact_fetches_due")
    );
    assert!(
        fetch_indexes
            .iter()
            .any(|n| n == "catalog_fact_fetches_read")
    );

    let path_cols = texts(
        &connection,
        "SELECT name FROM pragma_table_info('catalog_discover_candidate_paths')",
        [],
    );
    assert!(!path_cols.iter().any(|c| c == "named_by_lastfm"));
    assert_eq!(
        texts(
            &connection,
            "SELECT release_group_mbid_lower FROM catalog_discover_candidates",
            [],
        ),
        vec!["rg-mixed"]
    );
    assert_eq!(
        texts(
            &connection,
            "SELECT source FROM catalog_discover_candidate_paths ORDER BY path_no",
            [],
        ),
        vec!["listenbrainz_labs", "musicbrainz"]
    );
    let band_link: (String, String, String, String) = connection
        .query_row(
            "SELECT fact_role, via_mbid, via_name, fact_artist_name
             FROM catalog_discover_candidate_paths
             WHERE path_no = 2",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .expect("band-link columns survive 0190 rebuild");
    assert_eq!(
        band_link,
        (
            "shared_member".to_owned(),
            "via-1".to_owned(),
            "Member".to_owned(),
            "Band".to_owned(),
        )
    );
    assert!(
        connection
            .execute(
                "INSERT INTO catalog_discover_candidate_paths
                     (user_id, release_group_mbid_lower, path_no, kind, source, named_by_labs)
                 VALUES ('u-1', 'rg-mixed', 9, 'seed', 'lastfm', 0)",
                [],
            )
            .is_err()
    );

    // 3. catalog_cached_pages drops `lastfm`, keeps `source` and `listenbrainz`, and starts empty.
    let cache_cols = texts(
        &connection,
        "SELECT name FROM pragma_table_info('catalog_cached_pages')",
        [],
    );
    assert!(!cache_cols.iter().any(|c| c == "lastfm"));
    assert!(cache_cols.iter().any(|c| c == "source"));
    assert!(cache_cols.iter().any(|c| c == "listenbrainz"));
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM catalog_cached_pages"),
        0
    );

    // 4. catalog_discover_tunings deletes not_this_source='lastfm' and keeps the rest.
    let tunings = texts(
        &connection,
        "SELECT kind || ':' || target FROM catalog_discover_tunings ORDER BY kind, target",
        [],
    );
    assert_eq!(
        tunings,
        vec!["less_from_seed:ar-9", "not_this_source:listenbrainz",]
    );

    // 5. user_connections (`service = 'lastfm'`) survives untouched.
    let conn_data: String = connection
        .query_row(
            "SELECT connection_data FROM user_connections
             WHERE user_id = 'u-1' AND service = 'lastfm'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(conn_data, "{\"username\":\"lfm-user\"}");

    // 6. local_track_genres (`source = 'lastfm'`) survives untouched.
    let track_genre_source: String = connection
        .query_row(
            "SELECT source FROM local_track_genres
             WHERE local_track_id = 'lt-1' AND position = 0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(track_genre_source, "lastfm");

    // 7. Historical catalog_weekly_set_picks evidence with source='lastfm' still decodes.
    let stored_evidence: String = connection
        .query_row(
            "SELECT evidence FROM catalog_weekly_set_picks
             WHERE user_id = 'u-1' AND week_start_at = 1000 AND pick_no = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let decoded: PickEvidence = serde_json::from_str(&stored_evidence).unwrap();
    assert_eq!(decoded.source, EvidenceSource::Lastfm);
    assert_eq!(decoded.listeners_source, Some(EvidenceSource::Lastfm));
}

/// 0191 adds `media_scrobble_status`, empty, STRICT, enforcing the service
/// list and cascading with the account.
#[test]
fn media_scrobble_status_upgrade_adds_one_empty_table() {
    let dir = ScratchDir::new("media-scrobble-status-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 191)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 190);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at)
                 VALUES ('u1', 'One', 1), ('u2', 'Two', 1);",
        )
        .unwrap();
    let before_schema = schema_rows(&connection);
    let users = table_rows(&connection, "auth_users", "rowid, *");
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 191);
    assert_eq!(table_rows(&connection, "auth_users", "rowid, *"), users);
    let mut after_schema = schema_rows(&connection);
    let added = "media_scrobble_status";
    let table_sql = after_schema
        .iter()
        .find(|(_, name, _, _)| name == added)
        .and_then(|(_, _, _, sql)| sql.clone());
    assert!(
        table_sql
            .as_deref()
            .is_some_and(|sql| sql.ends_with("STRICT")),
        "{table_sql:?}"
    );
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM media_scrobble_status"),
        0,
        "starts empty"
    );
    after_schema.retain(|(_, _, table, _)| table != added);
    assert_eq!(after_schema, before_schema, "nothing else changes");

    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             INSERT INTO media_scrobble_status
                 (user_id, service, last_scrobbled_at, last_error_code, last_error_at, updated_at)
             VALUES
                 ('u1', 'lastfm', 1000, NULL, NULL, 1000),
                 ('u1', 'listenbrainz', NULL, 'CREDENTIAL_REFUSED', 2000, 2000),
                 ('u2', 'lastfm', 3000, NULL, NULL, 3000);",
        )
        .unwrap();
    for bad in [
        "INSERT INTO media_scrobble_status (user_id, service, updated_at) \
             VALUES ('u1', 'spotify', 1)",
        "INSERT INTO media_scrobble_status (user_id, service, updated_at) \
             VALUES ('ghost', 'lastfm', 1)",
        "INSERT INTO media_scrobble_status (user_id, service, updated_at) \
             VALUES ('u1', 'lastfm', 1)",
    ] {
        assert!(connection.execute(bad, []).is_err(), "{bad}");
    }
    connection
        .execute("DELETE FROM auth_users WHERE id = 'u1'", [])
        .unwrap();
    assert_eq!(
        texts(
            &connection,
            "SELECT user_id || ':' || service FROM media_scrobble_status",
            []
        ),
        ["u2:lastfm"],
        "rows cascade with their account"
    );
}

/// 0192 adds `auth_api_keys`, empty, STRICT, enforcing the scope list,
/// revoked flag, unique token hash, and cascading with the owning account.
#[test]
fn api_keys_upgrade_adds_one_empty_table() {
    let dir = ScratchDir::new("api-keys-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 192)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 191);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, role, created_at)
                 VALUES ('u1', 'Admin One', 'admin', 1), ('u2', 'Admin Two', 'admin', 1);",
        )
        .unwrap();
    let before_schema = schema_rows(&connection);
    let users = table_rows(&connection, "auth_users", "rowid, *");
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 192);
    assert_eq!(table_rows(&connection, "auth_users", "rowid, *"), users);
    let mut after_schema = schema_rows(&connection);
    let added = "auth_api_keys";
    let table_sql = after_schema
        .iter()
        .find(|(_, name, _, _)| name == added)
        .and_then(|(_, _, _, sql)| sql.clone());
    assert!(
        table_sql
            .as_deref()
            .is_some_and(|sql| sql.ends_with("STRICT")),
        "{table_sql:?}"
    );
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM auth_api_keys"),
        0,
        "starts empty"
    );
    after_schema.retain(|(_, _, table, _)| table != added);
    assert_eq!(after_schema, before_schema, "nothing else changes");

    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             INSERT INTO auth_api_keys
                 (id, user_id, name, key_prefix, token_hash, scope, created_at, expires_at, last_used_at, revoked)
             VALUES
                 ('k1', 'u1', 'Homepage', 'dnk_12345678', 'hash-1', 'stats_health', 1000, NULL, NULL, 0),
                 ('k2', 'u2', 'Script', 'dnk_abcdefgh', 'hash-2', 'full_access', 2000, 9000, 3000, 0);",
        )
        .unwrap();
    for bad in [
        "INSERT INTO auth_api_keys (id, user_id, name, key_prefix, token_hash, scope, created_at) \
             VALUES ('b1', 'u1', 'Bad scope', 'dnk_00000000', 'h-bad-1', 'admin', 1)",
        "INSERT INTO auth_api_keys (id, user_id, name, key_prefix, token_hash, scope, created_at, revoked) \
             VALUES ('b2', 'u1', 'Bad revoked', 'dnk_00000000', 'h-bad-2', 'read_only', 1, 2)",
        "INSERT INTO auth_api_keys (id, user_id, name, key_prefix, token_hash, scope, created_at) \
             VALUES ('b3', 'ghost', 'Ghost user', 'dnk_00000000', 'h-bad-3', 'read_only', 1)",
        "INSERT INTO auth_api_keys (id, user_id, name, key_prefix, token_hash, scope, created_at) \
             VALUES ('b4', 'u1', 'Dup hash', 'dnk_00000000', 'hash-1', 'read_only', 1)",
    ] {
        assert!(connection.execute(bad, []).is_err(), "{bad}");
    }
    connection
        .execute("DELETE FROM auth_users WHERE id = 'u1'", [])
        .unwrap();
    assert_eq!(
        texts(&connection, "SELECT id FROM auth_api_keys", []),
        ["k2"],
        "rows cascade with their account"
    );
}

#[test]
fn library_publish_swaps_and_sidecars_upgrade_preserves_journal_and_triggers() {
    let dir = ScratchDir::new("upgrade-0193");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 193)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 192);

    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             INSERT INTO library_publish_operations (bundle_id, bundle_json, applied_by_user_id, created_at)
                 VALUES ('b1', '{}', NULL, 1000);
             INSERT INTO library_publish_journal
                 (rowid, id, bundle_id, kind, source_root, source_rel, dest_root, dest_rel,
                  staged, backup, source_sha256, staged_sha256, track_id, state, seq, commit_as)
             VALUES
                 (41, 'j-audio', 'b1', 'audio', 'r1', 'a.flac', 'r1', 'b.flac',
                  '/tmp/s1', NULL, 'sha-src', 'sha-dst', 't1', 'published', 2, 'managed'),
                 (42, 'j-out', 'b1', 'output', NULL, NULL, 'r1', 'cover.jpg',
                  '/tmp/s2', NULL, NULL, 'sha-out', 't1', 'published', 1, NULL);
             INSERT INTO library_publish_outputs
                 (journal_id, bundle_id, item_index, output_index, track_id, dest_root, dest_rel, sha256, size, kind)
             VALUES ('j-out', 'b1', 0, 0, 't1', 'r1', 'cover.jpg', 'sha-out', 123, 'artwork');
             INSERT INTO library_publish_replacements
                 (journal_id, replaced_rel, replaced_sha256, replaced_track_id, recycle_to)
             VALUES ('j-audio', 'b.flac', 'sha-old', NULL, '/tmp/bin/b.flac');",
        )
        .unwrap();
    let fence_before = scalar(
        &connection,
        "SELECT revision FROM library_scan_fences WHERE singleton = 1",
    );
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch("PRAGMA foreign_keys = ON;")
        .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 193);

    // Rowids and columns preserved; source_backup defaults to NULL.
    let audio_rowid: i64 = connection
        .query_row(
            "SELECT rowid FROM library_publish_journal WHERE id = 'j-audio'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(audio_rowid, 41);
    let source_backup: Option<String> = connection
        .query_row(
            "SELECT source_backup FROM library_publish_journal WHERE id = 'j-audio'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(source_backup, None);

    // All 5 journal indexes and partial playback events index exist.
    let journal_indexes = texts(
        &connection,
        "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'library_publish_journal' AND sql IS NOT NULL ORDER BY name",
        [],
    );
    assert_eq!(
        journal_indexes,
        [
            "idx_library_publish_journal_bundle",
            "idx_library_publish_journal_fence",
            "idx_library_publish_journal_open",
            "idx_library_publish_journal_state",
            "idx_library_publish_journal_track",
        ]
    );
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_media_playback_events_local_track_id'"
        ),
        1
    );

    // All 3 journal triggers exist and fire properly.
    let journal_triggers = texts(
        &connection,
        "SELECT name FROM sqlite_master WHERE type = 'trigger' AND tbl_name = 'library_publish_journal' ORDER BY name",
        [],
    );
    assert_eq!(
        journal_triggers,
        [
            "trg_library_publish_journal_fence_insert",
            "trg_library_publish_journal_fence_state",
            "trg_library_publish_outputs_landed",
        ]
    );

    // New kind='dir_rename', commit_as='undone', and source_backup accepted.
    connection
        .execute_batch(
            "INSERT INTO library_publish_journal
                 (id, bundle_id, kind, source_root, source_rel, dest_root, dest_rel,
                  staged, backup, source_backup, source_sha256, staged_sha256, track_id, state, seq, commit_as)
             VALUES
                 ('j-dir', 'b1', 'dir_rename', 'r1', 'artist', 'r1', 'Artist',
                  '/tmp/d1', NULL, NULL, '', '', NULL, 'staged', 0, NULL),
                 ('j-undo', 'b1', 'audio', 'r1', 'b.flac', 'r1', 'a.flac',
                  '/tmp/u1', NULL, '/tmp/swap-bak', 'sha-dst', 'sha-src', 't2', 'staged', 0, 'undone');",
        )
        .unwrap();
    let fence_after_insert = scalar(
        &connection,
        "SELECT revision FROM library_scan_fences WHERE singleton = 1",
    );
    assert!(
        fence_after_insert > fence_before,
        "fence insert trigger fired"
    );

    // Fence state trigger fires on state transition.
    connection
        .execute(
            "UPDATE library_publish_journal SET state = 'committed' WHERE id = 'j-audio'",
            [],
        )
        .unwrap();
    let fence_after_update = scalar(
        &connection,
        "SELECT revision FROM library_scan_fences WHERE singleton = 1",
    );
    assert!(
        fence_after_update > fence_after_insert,
        "fence state trigger fired"
    );

    // Child FK cascades remain intact after rebuild.
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM library_publish_replacements WHERE journal_id = 'j-audio'"
        ),
        1
    );
    connection
        .execute(
            "DELETE FROM library_publish_journal WHERE id = 'j-audio'",
            [],
        )
        .unwrap();
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM library_publish_replacements WHERE journal_id = 'j-audio'"
        ),
        0
    );

    // library_publish_sidecar_baselines is STRICT and indexed.
    let sidecar_sql: String = connection
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'library_publish_sidecar_baselines'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(sidecar_sql.ends_with("STRICT"), "{sidecar_sql}");
    connection
        .execute(
            "INSERT INTO library_publish_sidecar_baselines
                 (track_id, original_root, original_rel, current_root, current_rel,
                  original_sha256, original_size_bytes, blob_sha256, created_at)
             VALUES ('t1', 'r1', 'a.lrc', 'r1', 'b.lrc', 'sha1', 42, NULL, 1000)",
            [],
        )
        .unwrap();
    assert!(
        connection
            .execute(
                "INSERT INTO library_publish_sidecar_baselines
                     (track_id, original_root, original_rel, current_root, current_rel,
                      original_sha256, original_size_bytes, blob_sha256, created_at)
                 VALUES ('t1', 'r1', 'bad.lrc', 'r1', 'bad.lrc', 'sha1', -1, NULL, 1000)",
                [],
            )
            .is_err(),
        "negative size rejected"
    );
}

/// 0194 adds `compat_shares` and `compat_share_tracks`, empty and STRICT:
/// a share goes with its owner's account and its songs with the share.
#[test]
fn shares_upgrade_adds_two_empty_tables() {
    let dir = ScratchDir::new("shares-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 194)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 193);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, role, created_at)
                 VALUES ('u1', 'One', 'trusted', 1), ('u2', 'Two', 'admin', 1);",
        )
        .unwrap();
    let before_schema = schema_rows(&connection);
    let users = table_rows(&connection, "auth_users", "rowid, *");
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 194);
    assert_eq!(table_rows(&connection, "auth_users", "rowid, *"), users);
    let mut after_schema = schema_rows(&connection);
    for added in ["compat_shares", "compat_share_tracks"] {
        let table_sql = after_schema
            .iter()
            .find(|(_, name, _, _)| name == added)
            .and_then(|(_, _, _, sql)| sql.clone());
        assert!(
            table_sql
                .as_deref()
                .is_some_and(|sql| sql.ends_with("STRICT")),
            "{added}: {table_sql:?}"
        );
        assert_eq!(
            scalar(&connection, &format!("SELECT COUNT(*) FROM {added}")),
            0,
            "{added} starts empty"
        );
    }
    after_schema
        .retain(|(_, _, table, _)| table != "compat_shares" && table != "compat_share_tracks");
    assert_eq!(after_schema, before_schema, "nothing else changes");

    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             INSERT INTO compat_shares (id, user_id, created_at, expires_at) VALUES
                 (1, 'u1', 1, 2), (2, 'u2', 1, 2);
             INSERT INTO compat_share_tracks (share_id, position, file_id) VALUES
                 (1, 0, 't1'), (1, 1, 't2'), (2, 0, 't1');",
        )
        .unwrap();
    assert!(
        connection
            .execute(
                "INSERT INTO compat_shares (user_id, created_at, expires_at) VALUES ('ghost', 1, 2)",
                [],
            )
            .is_err(),
        "a share needs an account"
    );
    connection
        .execute("DELETE FROM auth_users WHERE id = 'u1'", [])
        .unwrap();
    assert_eq!(
        texts(
            &connection,
            "SELECT share_id || ':' || file_id FROM compat_share_tracks",
            []
        ),
        ["2:t1"],
        "shares and their songs cascade with their account"
    );
}

/// 0195 lets a list on rotation be Needle Drop: the rows, their playlists
/// and the one-list-a-playlist index come across unchanged, the table is
/// still STRICT, and an idea outside the list is still refused.
#[test]
fn needle_drop_list_upgrade_keeps_the_rows() {
    let dir = ScratchDir::new("needle-drop-list-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 195)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1);
             INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id)
                 VALUES ('p1', 'Lossless', 1, 1, 'u1');
             INSERT INTO catalog_rotation_lists (user_id, idea, playlist_id, pinned, match_count,
                 last_live_at, checked_at) VALUES ('u1', 'lossless', 'p1', 1, 30, 5, 6);
             INSERT INTO catalog_rotation_lists (user_id, idea, decade, match_count)
                 VALUES ('u1', 'decade', 1990, 25);",
        )
        .unwrap();
    assert!(
        connection
            .execute_batch(
                "INSERT INTO catalog_rotation_lists (user_id, idea) VALUES ('u1', 'needle_drop')"
            )
            .is_err(),
        "before 0195 Needle Drop is refused"
    );
    let rows = table_rows(&connection, "catalog_rotation_lists", "rowid, *");
    let before_schema = schema_rows(&connection);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch("PRAGMA foreign_keys = ON")
        .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 195);
    assert_eq!(
        table_rows(&connection, "catalog_rotation_lists", "rowid, *"),
        rows
    );
    let after_schema = schema_rows(&connection);
    let names = |schema: &[(String, String, String, Option<String>)]| {
        let mut names: Vec<String> = schema.iter().map(|(_, name, _, _)| name.clone()).collect();
        names.sort();
        names
    };
    assert_eq!(
        names(&after_schema),
        names(&before_schema),
        "the same tables and indexes"
    );
    let table_sql = after_schema
        .iter()
        .find(|(_, name, _, _)| name == "catalog_rotation_lists")
        .and_then(|(_, _, _, sql)| sql.clone())
        .unwrap_or_default();
    assert!(table_sql.ends_with("STRICT"), "{table_sql}");
    connection
        .execute_batch(
            "INSERT INTO catalog_rotation_lists (user_id, idea) VALUES ('u1', 'needle_drop')",
        )
        .expect("Needle Drop is stored");
    for refused in [
        "INSERT INTO catalog_rotation_lists (user_id, idea) VALUES ('u1', 'mood')",
        "INSERT INTO catalog_rotation_lists (user_id, idea, playlist_id)
             VALUES ('u1', 'five_stars', 'p1')",
    ] {
        assert!(connection.execute_batch(refused).is_err(), "{refused}");
    }
}

/// 0196 adds `year_review_include_listens` to `user_listening_prefs`,
/// defaulting existing rows to off (0) and rejecting values outside 0/1.
#[test]
fn year_review_include_listens_upgrade_keeps_the_rows() {
    let dir = ScratchDir::new("year-review-include-listens-upgrade");
    let path = dir.join("app.db");
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 196)
        .unwrap();
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1);
             INSERT INTO user_listening_prefs (user_id, scrobble_to_lastfm, updated_at)
                 VALUES ('u1', 1, 42);",
        )
        .unwrap();
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 196);
    assert_eq!(
        scalar(
            &connection,
            "SELECT year_review_include_listens FROM user_listening_prefs WHERE user_id = 'u1'"
        ),
        0
    );
    assert_eq!(
        scalar(
            &connection,
            "SELECT scrobble_to_lastfm FROM user_listening_prefs WHERE user_id = 'u1'"
        ),
        1
    );
    connection
        .execute(
            "UPDATE user_listening_prefs SET year_review_include_listens = 1 WHERE user_id = 'u1'",
            [],
        )
        .expect("1 is accepted");
    assert!(
        connection
            .execute(
                "UPDATE user_listening_prefs SET year_review_include_listens = 2 \
                 WHERE user_id = 'u1'",
                [],
            )
            .is_err(),
        "values outside 0/1 are refused"
    );
}

/// 0197 adds each person's playlist folders and placements, empty, and
/// changes nothing else: every playlist shows at the top as before.
#[test]
fn playlist_folders_upgrade_adds_empty_tables() {
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 197)
        .unwrap();
    let dir = ScratchDir::new("playlist-folders");
    let path = dir.join("app.db");
    let connection = migrate(
        Connection::open(&path).unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(
        scalar(&connection, "PRAGMA user_version"),
        MIGRATIONS[at - 1].version
    );
    let before_schema = schema_rows(&connection);
    drop(connection);

    migrate_file(&path, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    let connection = Connection::open(&path).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 197);
    let mut after = schema_rows(&connection);
    after.retain(|(_, _, table, _)| {
        table != "catalog_playlist_folders" && table != "catalog_playlist_placements"
    });
    assert_eq!(after, before_schema, "nothing else changes");
    for table in ["catalog_playlist_folders", "catalog_playlist_placements"] {
        assert_eq!(
            scalar(&connection, &format!("SELECT COUNT(*) FROM {table}")),
            0
        );
    }
}

/// 0199 adds `track_popularity_flames` to `app_user_appearances`: a saved
/// row keeps its fields and shows every flame, and only the three choices
/// are stored.
#[test]
fn track_popularity_upgrade_defaults_existing_appearance() {
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 199)
        .expect("migration 0199 must be registered");
    let connection = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'Ada', 1);
             INSERT INTO app_user_appearances
                 (user_id, theme, custom_css, updated_at, sidebar_expanded)
             VALUES ('u1', 'dark', 'a {}', 10, 1);",
        )
        .unwrap();
    let kept = "rowid, user_id, theme, custom_css, custom_css_enabled, css_saved_at, \
                sidebar_expanded, updated_at";
    let rows = table_rows(&connection, "app_user_appearances", kept);

    let connection = migrate(connection, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 199);
    let flames = texts(
        &connection,
        "SELECT track_popularity_flames FROM app_user_appearances WHERE user_id = 'u1'",
        [],
    );
    assert_eq!(flames, ["all"]);
    assert_eq!(
        table_rows(&connection, "app_user_appearances", kept),
        rows,
        "the saved fields are kept"
    );
    for (value, kept) in [
        ("off", true),
        ("standouts", true),
        ("all", true),
        ("some", false),
    ] {
        let stored = connection.execute(
            "UPDATE app_user_appearances SET track_popularity_flames = ?1 WHERE user_id = 'u1'",
            [value],
        );
        assert_eq!(stored.is_ok(), kept, "{value}");
    }
}

/// 0200 indexes each listener's plays filed under an artist, by listener,
/// artist and time, holding only the plays with an artist; the plays
/// already kept stay as they were.
#[test]
fn play_history_user_artist_upgrade_indexes_artist_plays() {
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 200)
        .expect("migration 0200 must be registered");
    let connection = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'Ada', 1);
             INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
             VALUES ('a1', 'Aurora', 'aurora', 'person', 1, 1);
             INSERT INTO library_play_history
                 (id, user_id, local_artist_id, track_name, artist_name, played_at)
             VALUES ('p1', 'u1', 'a1', 'Song', 'Aurora', 10),
                    ('p2', 'u1', NULL, 'Song', 'Someone', 20);",
        )
        .unwrap();
    let kept = "rowid, id, user_id, local_artist_id, played_at";
    let rows = table_rows(&connection, "library_play_history", kept);

    let connection = migrate(connection, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 200);
    assert_eq!(table_rows(&connection, "library_play_history", kept), rows);
    let index = "idx_play_history_user_artist";
    let partial = texts(
        &connection,
        "SELECT tbl_name || ' ' || partial FROM sqlite_master
         JOIN pragma_index_list(tbl_name) ON pragma_index_list.name = sqlite_master.name
         WHERE sqlite_master.name = ?1",
        [index],
    );
    let columns = texts(
        &connection,
        "SELECT name FROM pragma_index_info(?1) ORDER BY seqno",
        [index],
    );
    assert_eq!(partial, ["library_play_history 1"]);
    assert_eq!(columns, ["user_id", "local_artist_id", "played_at"]);
}

/// 0201 updates the artist-count and artist-album-credit read models so
/// every artist in `local_album_artists` owns the album, backfills existing
/// co-album-artists through the shared refresh views, and keeps both read
/// models accurate across subsequent inserts, updates and deletes.
#[test]
fn multi_album_artist_ownership_upgrade_backfills_and_tracks_credits() {
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 201)
        .expect("migration 0201 must be registered");
    let connection = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 200);

    connection
        .execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) VALUES
                 ('alan', 'Alan Menken', 'alan menken', 'person', 1, 1),
                 ('howard', 'Howard Ashman', 'howard ashman', 'person', 2, 2),
                 ('tim', 'Tim Rice', 'tim rice', 'person', 3, 3),
                 ('robin', 'Robin Williams', 'robin williams', 'person', 4, 4),
                 ('new_co', 'New Co', 'new co', 'person', 5, 5);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_name, album_artist_name_folded, album_artist_id, year,
                 grouping_source, created_at, updated_at) VALUES
                 ('al1', 'r1', 'g1', 'Aladdin', 'aladdin',
                  'Alan Menken, Howard Ashman & Tim Rice', 'alan menken, howard ashman & tim rice',
                  'alan', 1992, 'automatic', 10, 10);
             INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) VALUES
                 ('al1', 0, 'alan', 'main'),
                 ('al1', 1, 'howard', 'main'),
                 ('al1', 2, 'tim', 'main');
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
                 path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                 artist_name, artist_name_folded, album_title, album_title_folded,
                 album_artist_name, album_artist_name_folded, disc_number, track_number, year,
                 duration_seconds, file_format, availability, ingest_source, imported_at,
                 membership_source) VALUES
                 ('t1', 'al1', 'r1', '/m/01.flac', '01.flac', 'h1', 1000, 1, 's1',
                  'Friend Like Me', 'friend like me', 'Robin Williams', 'robin williams',
                  'Aladdin', 'aladdin', 'Alan Menken, Howard Ashman & Tim Rice',
                  'alan menken, howard ashman & tim rice', 1, 1, 1992, 148.0, 'flac',
                  'indexed', 'scan', 10, 'automatic');
             INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) VALUES
                 ('t1', 0, 'alan', 'main'),
                 ('t1', 1, 'howard', 'main'),
                 ('t1', 2, 'robin', 'guest');",
        )
        .unwrap();

    let counts = |conn: &Connection| {
        texts(
            conn,
            "SELECT local_artist_id || ':' || album_count || ':' || appearance_count \
             FROM library_artist_counts ORDER BY local_artist_id",
            [],
        )
    };
    let credits = |conn: &Connection| {
        texts(
            conn,
            "SELECT local_artist_id || ':' || local_album_id || ':' || indexed_tracks || ':' || live || ':' || appearance \
             FROM library_artist_album_credits ORDER BY local_artist_id, local_album_id",
            [],
        )
    };

    // Before 0201: co-album-artists have album_count = 0 and Howard is counted as an appearance.
    assert_eq!(
        counts(&connection),
        ["alan:1:0", "howard:0:1", "robin:0:1", "tim:0:0"]
    );
    assert_eq!(
        credits(&connection),
        ["alan:al1:1:1:0", "howard:al1:1:1:1", "robin:al1:1:1:1"]
    );

    let connection = migrate(connection, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 201);

    // After 0201 backfill: Alan, Howard and Tim each own 1 album; Howard is no longer an appearance;
    // track-only guest Robin stays an appearance.
    assert_eq!(
        counts(&connection),
        ["alan:1:0", "howard:1:0", "robin:0:1", "tim:1:0"]
    );
    assert_eq!(
        credits(&connection),
        ["alan:al1:1:1:0", "howard:al1:1:1:0", "robin:al1:1:1:1"]
    );

    // Live INSERT on local_album_artists for an artist already in library_artist_counts with an appearance.
    connection
        .execute(
            "INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) \
             VALUES ('al1', 3, 'robin', 'main')",
            [],
        )
        .unwrap();
    assert_eq!(
        counts(&connection),
        ["alan:1:0", "howard:1:0", "robin:1:0", "tim:1:0"]
    );
    assert_eq!(
        credits(&connection),
        ["alan:al1:1:1:0", "howard:al1:1:1:0", "robin:al1:1:1:0"]
    );

    // Live UPDATE on local_album_artists moves ownership from Robin to New Co.
    connection
        .execute(
            "UPDATE local_album_artists SET local_artist_id = 'new_co' \
             WHERE local_album_id = 'al1' AND position = 3",
            [],
        )
        .unwrap();
    assert_eq!(
        counts(&connection),
        [
            "alan:1:0",
            "howard:1:0",
            "new_co:1:0",
            "robin:0:1",
            "tim:1:0"
        ]
    );
    assert_eq!(
        credits(&connection),
        ["alan:al1:1:1:0", "howard:al1:1:1:0", "robin:al1:1:1:1"]
    );

    // Live DELETE on local_album_artists removes New Co (no track credits) and restores Howard's appearance.
    connection
        .execute_batch(
            "DELETE FROM local_album_artists WHERE local_album_id = 'al1' AND position = 3;
             DELETE FROM local_album_artists WHERE local_album_id = 'al1' AND position = 1;",
        )
        .unwrap();
    assert_eq!(
        counts(&connection),
        ["alan:1:0", "howard:0:1", "robin:0:1", "tim:1:0"]
    );
    assert_eq!(
        credits(&connection),
        ["alan:al1:1:1:0", "howard:al1:1:1:1", "robin:al1:1:1:1"]
    );
}

/// 0202 adds `cleared_at` to `download_tasks`: tasks from before stay
/// shown, the shown ones get a partial index, and hiding or showing a task
/// moves the activity revisions once, as a delete did.
#[test]
fn download_tasks_cleared_at_upgrade_keeps_tasks_shown() {
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 202)
        .expect("migration 0202 must be registered");
    let connection = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1);
             INSERT INTO download_tasks (id, user_id, release_group_mbid, artist_name,
                 album_title, status, created_at, updated_at)
             VALUES ('t1', 'u1', 'rg-1', 'Band', 'LP', 'failed', 1, 1);",
        )
        .unwrap();

    let connection = migrate(connection, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 202);
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM download_tasks WHERE cleared_at IS NULL"
        ),
        1,
        "a task from before is shown"
    );
    assert_eq!(
        texts(
            &connection,
            "SELECT sql FROM sqlite_master WHERE name = 'idx_download_tasks_shown'",
            [],
        )
        .len(),
        1
    );

    let revisions = |conn: &Connection| {
        (
            scalar(
                conn,
                "SELECT revision FROM download_activity_global_revision WHERE singleton = 1",
            ),
            scalar(
                conn,
                "SELECT revision FROM download_activity_user_revisions WHERE user_id = 'u1'",
            ),
        )
    };
    let before = revisions(&connection);
    let hide = "UPDATE download_tasks SET cleared_at = 5 WHERE id = 't1'";
    connection.execute(hide, []).unwrap();
    assert_eq!(revisions(&connection), (before.0 + 1, before.1 + 1));
    connection.execute(hide, []).unwrap();
    assert_eq!(
        revisions(&connection),
        (before.0 + 1, before.1 + 1),
        "no change, no bump"
    );
    connection
        .execute(
            "UPDATE download_tasks SET cleared_at = NULL WHERE id = 't1'",
            [],
        )
        .unwrap();
    assert_eq!(revisions(&connection), (before.0 + 2, before.1 + 2));
}

/// Migrations that only add, drop or rebuild indexes change nothing else.
/// Each row names the indexes a migration takes away and the indexes it
/// leaves new or rebuilt, with their key columns (`<expr>` for an
/// expression) and whether each is partial (none is unique); the schema
/// before and after it must differ by exactly those. 0203 indexes a scan's
/// inventory by scope; 0225 counts the day's backlog looks by creation time
/// and reads a root's tracks at most one folder deep; 0226 rebuilds the
/// claim index in claim order; 0227 reads a root's tracks by folder depth
/// in place of 0225's root-top index.
#[test]
fn index_only_upgrades_change_only_their_indexes() {
    type Index<'a> = (&'a str, &'a str, &'a [&'a str], bool);
    /// A migration, the indexes it takes away, and the ones it creates.
    type Case<'a> = (i64, &'a [(&'a str, &'a str)], &'a [Index<'a>]);
    let cases: [Case; 4] = [
        (
            203,
            &[],
            &[(
                "idx_scan_inventory_scope",
                "library_scan_inventory",
                &[
                    "run_id",
                    "root_id",
                    "scope_relative_path",
                    "discovery_generation",
                ],
                false,
            )],
        ),
        (
            225,
            &[],
            &[
                (
                    "idx_identify_jobs_historical_created",
                    "library_identify_jobs",
                    &["created_at"],
                    true,
                ),
                (
                    "idx_local_tracks_root_top",
                    "local_tracks",
                    &["root_id", "relative_path"],
                    true,
                ),
            ],
        ),
        (
            226,
            &[("idx_identify_jobs_claim", "library_identify_jobs")],
            &[(
                "idx_identify_jobs_claim",
                "library_identify_jobs",
                &["state", "priority", "created_at", "not_before_at"],
                false,
            )],
        ),
        (
            227,
            &[("idx_local_tracks_root_top", "local_tracks")],
            &[(
                "idx_local_tracks_root_depth",
                "local_tracks",
                &["root_id", "<expr>", "relative_path"],
                false,
            )],
        ),
    ];
    for (version, dropped, created) in cases {
        let at = MIGRATIONS
            .iter()
            .position(|migration| migration.version == version)
            .unwrap_or_else(|| panic!("migration {version} must be registered"));
        let connection = migrate(
            Connection::open_in_memory().unwrap(),
            &Chain::new(&MIGRATIONS[..at], None),
        )
        .unwrap();
        let before = schema_rows(&connection);
        let connection = migrate(connection, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
        assert_eq!(scalar(&connection, "PRAGMA user_version"), version);
        let after = schema_rows(&connection);
        let index = |(kind, name, table, _): &(String, String, String, Option<String>)| {
            assert_eq!(kind, "index", "{version} changes {name}");
            (name.clone(), table.clone())
        };
        let gone: Vec<_> = before
            .iter()
            .filter(|row| !after.contains(row))
            .map(index)
            .collect();
        let new: Vec<_> = after
            .iter()
            .filter(|row| !before.contains(row))
            .map(index)
            .collect();
        let owned = |name: &str, table: &str| (name.to_owned(), table.to_owned());
        let dropped: Vec<_> = dropped
            .iter()
            .map(|(name, table)| owned(name, table))
            .collect();
        let created_names: Vec<_> = created
            .iter()
            .map(|(name, table, _, _)| owned(name, table))
            .collect();
        assert_eq!(gone, dropped, "{version} takes away");
        assert_eq!(new, created_names, "{version} leaves");
        for (index, table, columns, partial) in created {
            assert_eq!(
                texts(
                    &connection,
                    "SELECT COALESCE(name, '<expr>') FROM pragma_index_xinfo(?1) \
                     WHERE key = 1 ORDER BY seqno",
                    [index],
                ),
                *columns,
                "{version} {index}"
            );
            assert_eq!(
                connection
                    .query_row(
                        "SELECT \"unique\", partial FROM pragma_index_list(?1) WHERE name = ?2",
                        [table, index],
                        |row| Ok((row.get::<_, bool>(0)?, row.get::<_, bool>(1)?)),
                    )
                    .unwrap(),
                (false, *partial),
                "{version} {index} unique, partial"
            );
        }
    }
}

/// 0204 creates app_page_layouts and app_shared_page_layouts, seeds only users
/// who disabled Home entries in app_section_prefs (with explicit `hidden` and
/// `show_year_in_review`), leaves untouched users rowless, clears migrated
/// Home rows while keeping Discover and Sidebar rows intact, and enforces
/// CASCADE / SET NULL foreign keys.
#[test]
fn upgrade_0203_to_0204_migrates_home_section_prefs_cleanly() {
    use droppedneedle::layouts::models::{
        BoardItem, BuiltinHomeWidget, PageLayoutDocument, WidgetWidth,
    };

    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 204)
        .expect("migration 0204 must be registered");
    let connection = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES
                ('u_custom', 'Custom', 1),
                ('u_untouched', 'Untouched', 1),
                ('u_unknown_only', 'UnknownOnly', 1),
                ('u_year_only', 'YearOnly', 1),
                ('u_all_off', 'AllOff', 1),
                ('u_admin', 'Admin', 1);
             -- u_custom: disabled popular_albums, import_card, year_in_review_card + discover/sidebar
             INSERT INTO app_section_prefs (user_id, page, section_key, enabled, updated_at) VALUES
                ('u_custom', 'home', 'popular_albums', 0, 5000),
                ('u_custom', 'home', 'import_card', 0, 6000),
                ('u_custom', 'home', 'year_in_review_card', 0, 7000),
                ('u_custom', 'discover', 'weekly_set', 0, 4000),
                ('u_custom', 'sidebar', 'youtube', 0, 4000),
                -- u_untouched: only discover disabled + an explicitly enabled home row
                ('u_untouched', 'home', 'popular_albums', 1, 5000),
                ('u_untouched', 'discover', 'weekly_set', 0, 4000),
                -- u_unknown_only: only unknown legacy Home keys disabled -> must stay rowless
                ('u_unknown_only', 'home', 'future_removed_card', 0, 5000),
                -- u_year_only: disabled only year_in_review_card
                ('u_year_only', 'home', 'year_in_review_card', 0, 8000),
                -- u_all_off: disabled all 17 board widgets + year_in_review_card
                ('u_all_off', 'home', 'your_music_card', 0, 9000),
                ('u_all_off', 'home', 'import_card', 0, 9000),
                ('u_all_off', 'home', 'now_playing_card', 0, 9000),
                ('u_all_off', 'home', 'popular_albums', 0, 9000),
                ('u_all_off', 'home', 'trending_artists', 0, 9000),
                ('u_all_off', 'home', 'discover_preview_card', 0, 9000),
                ('u_all_off', 'home', 'weekly_exploration', 0, 9000),
                ('u_all_off', 'home', 'your_top_albums', 0, 9000),
                ('u_all_off', 'home', 'recently_played', 0, 9000),
                ('u_all_off', 'home', 'recently_added', 0, 9000),
                ('u_all_off', 'home', 'new_from_your_artists', 0, 9000),
                ('u_all_off', 'home', 'genre_list', 0, 9000),
                ('u_all_off', 'home', 'favorite_artists', 0, 9000),
                ('u_all_off', 'home', 'library_artists', 0, 9000),
                ('u_all_off', 'home', 'library_albums', 0, 9000),
                ('u_all_off', 'home', 'latest_releases', 0, 9000),
                ('u_all_off', 'home', 'anniversaries', 0, 9000),
                ('u_all_off', 'home', 'year_in_review_card', 0, 9000);",
        )
        .unwrap();

    let connection = migrate(connection, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 204);

    // Home rows are removed from app_section_prefs; Discover and Sidebar survive.
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM app_section_prefs WHERE page = 'home'"
        ),
        0
    );
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM app_section_prefs WHERE page = 'discover'"
        ),
        2
    );
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM app_section_prefs WHERE page = 'sidebar'"
        ),
        1
    );

    // Untouched and unknown-only users remain rowless so house_default applies cleanly.
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM app_page_layouts WHERE user_id IN ('u_untouched', 'u_unknown_only')"
        ),
        0
    );

    // u_custom: 15 visible items in exact default order, 2 hidden built-ins, show_year_in_review=false.
    let (rev, raw, updated_at): (i64, String, i64) = connection
        .query_row(
            "SELECT revision, document_json, updated_at FROM app_page_layouts \
             WHERE user_id = 'u_custom' AND page = 'home'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(rev, 1);
    assert_eq!(updated_at, 7000);
    let doc: PageLayoutDocument = serde_json::from_str(&raw).expect("valid seeded document JSON");
    assert_eq!(doc.version, 1);
    assert!(!doc.show_year_in_review);
    assert_eq!(doc.items.len(), 15);
    assert_eq!(
        doc.hidden,
        vec![
            BuiltinHomeWidget::ImportCard,
            BuiltinHomeWidget::PopularAlbums
        ]
    );
    // Exact first item width and genre_list rows=2 preserved.
    assert_eq!(
        doc.items[0],
        BoardItem::Builtin {
            id: "bi_your_music_card".to_owned(),
            widget: BuiltinHomeWidget::YourMusicCard,
            width: WidgetWidth::ThreeQuarter,
            rows: None,
            col: None,
            row: None,
        }
    );
    assert!(doc.items.contains(&BoardItem::Builtin {
        id: "bi_genre_list".to_owned(),
        widget: BuiltinHomeWidget::GenreList,
        width: WidgetWidth::Full,
        rows: Some(2),
        col: None,
        row: None,
    }));

    // u_year_only: all 17 items present, hidden empty (year_in_review_card never in hidden).
    let year_raw: String = connection
        .query_row(
            "SELECT document_json FROM app_page_layouts WHERE user_id = 'u_year_only'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let year_doc: PageLayoutDocument = serde_json::from_str(&year_raw).unwrap();
    assert!(!year_doc.show_year_in_review);
    assert_eq!(year_doc.items.len(), 17);
    assert!(year_doc.hidden.is_empty());

    // u_all_off: empty items, all 17 board widgets in hidden, show_year_in_review=false.
    let all_off_raw: String = connection
        .query_row(
            "SELECT document_json FROM app_page_layouts WHERE user_id = 'u_all_off'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let all_off_doc: PageLayoutDocument = serde_json::from_str(&all_off_raw).unwrap();
    assert!(!all_off_doc.show_year_in_review);
    assert!(all_off_doc.items.is_empty());
    assert_eq!(all_off_doc.hidden, BuiltinHomeWidget::ALL.to_vec());

    // Foreign key semantics: CASCADE on app_page_layouts, SET NULL on app_shared_page_layouts.
    connection
        .execute_batch(
            "INSERT INTO app_shared_page_layouts (page, revision, document_json, updated_at, updated_by_user_id)
             VALUES ('home', 1, '{\"version\":1,\"show_year_in_review\":true,\"items\":[],\"hidden\":[]}', 1000, 'u_admin');
             DELETE FROM auth_users WHERE id IN ('u_custom', 'u_admin');",
        )
        .unwrap();
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM app_page_layouts WHERE user_id = 'u_custom'"
        ),
        0,
        "deleting a user cascades their page layouts"
    );
    let updated_by: Option<String> = connection
        .query_row(
            "SELECT updated_by_user_id FROM app_shared_page_layouts WHERE page = 'home'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        updated_by, None,
        "deleting the admin sets updated_by_user_id to NULL"
    );
}

/// 0205 keys catalog_track_format_stats by codec (ALAC m4a with bit_depth vs
/// lossy m4a with bit_depth IS NULL) across both backfill and live triggers.
#[test]
fn upgrade_0204_to_0205_keys_format_stats_by_codec() {
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 205)
        .expect("migration 0205 must be registered");
    let connection = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    connection
        .execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
             VALUES ('a1', 'Artist', 'artist', 'person', 1, 1);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_name, album_artist_name_folded, album_artist_id,
                 grouping_source, created_at, updated_at)
             VALUES ('al1', 'r1', 'g1', 'Album', 'album', 'Artist', 'artist', 'a1',
                 'automatic', 1, 1);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
                 path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                 album_title, album_title_folded, disc_number, track_number, file_format,
                 bit_depth, availability, ingest_source, imported_at, membership_source) VALUES
                 ('t_alac', 'al1', 'r1', '/m/alac.m4a', 'alac.m4a', 'h1', 3000, 1, 's1',
                  'ALAC', 'alac', 'Album', 'album', 1, 1, 'm4a', 16, 'indexed', 'scan', 1, 'automatic'),
                 ('t_aac',  'al1', 'r1', '/m/aac.m4a',  'aac.m4a',  'h2', 1000, 1, 's2',
                  'AAC',  'aac',  'Album', 'album', 1, 2, 'm4a', NULL, 'indexed', 'scan', 1, 'automatic'),
                 ('t_flac', 'al1', 'r1', '/m/f.flac',   'f.flac',   'h3', 4000, 1, 's3',
                  'FLAC', 'flac', 'Album', 'album', 1, 3, 'flac', 24, 'indexed', 'scan', 1, 'automatic');",
        )
        .unwrap();

    // Before 0205, both m4a tracks were lumped into 'm4a'.
    assert_eq!(
        scalar(
            &connection,
            "SELECT indexed_tracks FROM catalog_track_format_stats WHERE file_format = 'm4a'"
        ),
        2
    );

    let connection = migrate(connection, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 205);

    let stats = |conn: &Connection| -> BTreeMap<String, (i64, i64)> {
        conn.prepare(
            "SELECT file_format, indexed_tracks, indexed_bytes \
             FROM catalog_track_format_stats WHERE indexed_tracks > 0",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    };

    assert_eq!(
        stats(&connection),
        BTreeMap::from([
            ("alac".to_owned(), (1, 3000)),
            ("flac".to_owned(), (1, 4000)),
            ("m4a".to_owned(), (1, 1000)),
        ]),
        "backfill splits ALAC m4a (bit_depth IS NOT NULL) from lossy m4a"
    );

    // Live trigger check: flipping bit_depth moves the track between m4a and alac.
    connection
        .execute(
            "UPDATE local_tracks SET bit_depth = 24 WHERE id = 't_aac'",
            [],
        )
        .unwrap();
    assert_eq!(
        stats(&connection),
        BTreeMap::from([
            ("alac".to_owned(), (2, 4000)),
            ("flac".to_owned(), (1, 4000)),
        ]),
        "setting bit_depth moves m4a track to alac"
    );

    // Changing bit_depth between two non-NULL values keeps alac counts exact.
    connection
        .execute(
            "UPDATE local_tracks SET bit_depth = 16 WHERE id = 't_aac'",
            [],
        )
        .unwrap();
    assert_eq!(
        stats(&connection),
        BTreeMap::from([
            ("alac".to_owned(), (2, 4000)),
            ("flac".to_owned(), (1, 4000)),
        ])
    );

    // Clearing bit_depth moves it back to m4a; deleting ALAC decrements alac cleanly.
    connection
        .execute(
            "UPDATE local_tracks SET bit_depth = NULL WHERE id = 't_aac'",
            [],
        )
        .unwrap();
    connection
        .execute("DELETE FROM local_tracks WHERE id = 't_alac'", [])
        .unwrap();
    assert_eq!(
        stats(&connection),
        BTreeMap::from([
            ("flac".to_owned(), (1, 4000)),
            ("m4a".to_owned(), (1, 1000)),
        ])
    );
}

/// 0206 adds `applied_folder_artwork_hash` to `library_track_management_state`
/// and backfills it from existing `source = 'folder'` rows on
/// `local_album_artwork` only for already-managed (`succeeded`/`managed`)
/// tracks, so upgrading never invalidates already-organized albums.
#[test]
fn upgrade_0205_to_0206_backfills_applied_folder_artwork_hash() {
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 206)
        .expect("migration 0206 must be registered");
    let connection = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    connection
        .execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
             VALUES ('a1', 'Artist', 'artist', 'person', 1, 1);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_name, album_artist_name_folded, album_artist_id,
                 grouping_source, created_at, updated_at) VALUES
                 ('al_folder',   'r1', 'g1', 'Folder Cover',   'folder cover',   'Artist', 'artist', 'a1', 'automatic', 1, 1),
                 ('al_embedded', 'r1', 'g2', 'Embedded Cover', 'embedded cover', 'Artist', 'artist', 'a1', 'automatic', 1, 1);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
                 path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                 album_title, album_title_folded, disc_number, track_number, file_format,
                 availability, ingest_source, imported_at, membership_source) VALUES
                 ('t_succ',     'al_folder',   'r1', '/m/a/01.flac', 'a/01.flac', 'h1', 100, 1, 's1', 'One',   'one',   'Folder Cover',   'folder cover',   1, 1, 'flac', 'indexed', 'scan', 1, 'automatic'),
                 ('t_managed',  'al_folder',   'r1', '/m/a/02.flac', 'a/02.flac', 'h2', 100, 1, 's2', 'Two',   'two',   'Folder Cover',   'folder cover',   1, 2, 'flac', 'indexed', 'scan', 1, 'automatic'),
                 ('t_undone',   'al_folder',   'r1', '/m/a/03.flac', 'a/03.flac', 'h3', 100, 1, 's3', 'Three', 'three', 'Folder Cover',   'folder cover',   1, 3, 'flac', 'indexed', 'scan', 1, 'automatic'),
                 ('t_restored', 'al_folder',   'r1', '/m/a/04.flac', 'a/04.flac', 'h4', 100, 1, 's4', 'Four',  'four',  'Folder Cover',   'folder cover',   1, 4, 'flac', 'indexed', 'scan', 1, 'automatic'),
                 ('t_embedded', 'al_embedded', 'r1', '/m/b/01.flac', 'b/01.flac', 'h5', 100, 1, 's5', 'Five',  'five',  'Embedded Cover', 'embedded cover', 1, 1, 'flac', 'indexed', 'scan', 1, 'automatic');
             INSERT INTO local_album_artwork (local_album_id, source, source_locator, content_hash, version, updated_at) VALUES
                 ('al_folder',   'folder',   '/m/a/cover.jpg', 'folder-sha-256',   1, 10),
                 ('al_embedded', 'embedded', 't_embedded',     'embedded-sha-256', 1, 10);
             INSERT INTO library_track_management_state (local_track_id, last_outcome) VALUES
                 ('t_succ',     'succeeded'),
                 ('t_managed',  'managed'),
                 ('t_undone',   'undone'),
                 ('t_restored', 'restored'),
                 ('t_embedded', 'succeeded');",
        )
        .unwrap();

    let connection = migrate(connection, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 206);

    let hash_for = |track_id: &str| -> Option<String> {
        connection
            .query_row(
                "SELECT applied_folder_artwork_hash FROM library_track_management_state WHERE local_track_id = ?1",
                [track_id],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert_eq!(
        hash_for("t_succ").as_deref(),
        Some("folder-sha-256"),
        "succeeded track gets existing folder cover hash backfilled"
    );
    assert_eq!(
        hash_for("t_managed").as_deref(),
        Some("folder-sha-256"),
        "managed track gets existing folder cover hash backfilled"
    );
    assert_eq!(hash_for("t_undone"), None, "undone track is not backfilled");
    assert_eq!(
        hash_for("t_restored"),
        None,
        "restored track is not backfilled"
    );
    assert_eq!(
        hash_for("t_embedded"),
        None,
        "embedded-only album keeps NULL folder artwork hash"
    );
}

/// 0207 adds the three empty `STRICT` custom card tables (`app_custom_cards`,
/// `app_custom_card_state`, `app_card_feeds`) with FK cascades/set-null and
/// `CHECK` guards.
#[test]
fn custom_cards_upgrade_adds_three_empty_tables() {
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 207)
        .expect("migration 0207 must be registered");
    let connection = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             INSERT INTO auth_users (id, display_name, created_at) VALUES
                 ('u-owner', 'Owner', 1),
                 ('u-admin', 'Admin', 1);",
        )
        .unwrap();

    let connection = migrate(connection, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 207);
    connection
        .execute_batch("PRAGMA foreign_keys = ON;")
        .unwrap();

    for table in [
        "app_custom_cards",
        "app_custom_card_state",
        "app_card_feeds",
    ] {
        assert_eq!(
            scalar(&connection, &format!("SELECT COUNT(*) FROM {table}")),
            0,
            "{table} starts empty"
        );
        let ddl: String = connection
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [table],
                |row| row.get(0),
            )
            .unwrap();
        assert!(ddl.ends_with("STRICT"), "{table} must be STRICT: {ddl}");
    }

    let valid_hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    // CHECK constraints reject invalid stock, torn on code cards, scope/owner
    // mismatches, non-hex hashes, and invalid feed slugs/TTLs.
    for (label, sql) in [
        (
            "acid stock rejected",
            format!(
                "INSERT INTO app_custom_cards (id, owner_user_id, scope, kind, stock, title, \
                 capabilities_json, definition_json, content_hash, created_at, updated_at) \
                 VALUES ('c-bad-stock', 'u-owner', 'personal', 'visual', 'acid', 'Bad', \
                 '{{}}', '{{}}', '{valid_hash}', 1, 1)"
            ),
        ),
        (
            "torn stock rejected on code card",
            format!(
                "INSERT INTO app_custom_cards (id, owner_user_id, scope, kind, stock, title, \
                 capabilities_json, definition_json, content_hash, created_at, updated_at) \
                 VALUES ('c-bad-torn', 'u-owner', 'personal', 'code', 'torn', 'Bad', \
                 '{{}}', '{{}}', '{valid_hash}', 1, 1)"
            ),
        ),
        (
            "house card with owner_user_id rejected",
            format!(
                "INSERT INTO app_custom_cards (id, owner_user_id, scope, kind, stock, title, \
                 capabilities_json, definition_json, content_hash, created_at, updated_at) \
                 VALUES ('c-bad-house', 'u-owner', 'house', 'visual', 'plain', 'Bad', \
                 '{{}}', '{{}}', '{valid_hash}', 1, 1)"
            ),
        ),
        (
            "personal card with null owner_user_id rejected",
            format!(
                "INSERT INTO app_custom_cards (id, owner_user_id, scope, kind, stock, title, \
                 capabilities_json, definition_json, content_hash, created_at, updated_at) \
                 VALUES ('c-bad-personal', NULL, 'personal', 'visual', 'plain', 'Bad', \
                 '{{}}', '{{}}', '{valid_hash}', 1, 1)"
            ),
        ),
        (
            "uppercase content_hash rejected",
            "INSERT INTO app_custom_cards (id, owner_user_id, scope, kind, stock, title, \
             capabilities_json, definition_json, content_hash, created_at, updated_at) \
             VALUES ('c-bad-hash', 'u-owner', 'personal', 'visual', 'plain', 'Bad', \
             '{}', '{}', '0123456789ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef', 1, 1)"
                .to_owned(),
        ),
        (
            "invalid feed slug rejected",
            "INSERT INTO app_card_feeds (slug, url, format, created_at, updated_at) \
             VALUES ('-bad_slug', 'https://example.com/feed.json', 'json', 1, 1)"
                .to_owned(),
        ),
        (
            "feed cache_ttl_seconds below 60 rejected",
            "INSERT INTO app_card_feeds (slug, url, format, cache_ttl_seconds, created_at, updated_at) \
             VALUES ('fast-feed', 'https://example.com/feed.json', 'json', 30, 1, 1)"
                .to_owned(),
        ),
    ] {
        assert!(
            connection.execute(&sql, []).is_err(),
            "{label} must fail CHECK"
        );
    }

    // Valid inserts + FK CASCADE / SET NULL behavior.
    connection
        .execute_batch(&format!(
            "INSERT INTO app_custom_cards (id, owner_user_id, updated_by_user_id, scope, kind, \
                 stock, title, capabilities_json, definition_json, content_hash, created_at, updated_at) \
             VALUES \
                 ('c-personal', 'u-owner', 'u-owner', 'personal', 'visual', 'torn', 'Mine', \
                  '{{}}', '{{}}', '{valid_hash}', 1, 1), \
                 ('c-house', NULL, 'u-admin', 'house', 'code', 'paper', 'House', \
                  '{{}}', '{{}}', '{valid_hash}', 1, 1);
             INSERT INTO app_custom_card_state (user_id, card_id, key, value_json, updated_at) \
             VALUES \
                 ('u-owner', 'c-personal', 'k1', '1', 1), \
                 ('u-owner', 'c-house', 'k2', '2', 1), \
                 ('u-admin', 'c-house', 'k3', '3', 1);
             INSERT INTO app_card_feeds (slug, url, format, updated_by_user_id, created_at, updated_at) \
             VALUES ('vinyl-news', 'https://example.com/news.xml', 'rss', 'u-admin', 1, 1);"
        ))
        .unwrap();

    // Deleting u-owner cascades their personal card and all their state rows.
    connection
        .execute("DELETE FROM auth_users WHERE id = 'u-owner'", [])
        .unwrap();
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM app_custom_cards WHERE id = 'c-personal'"
        ),
        0
    );
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM app_custom_card_state WHERE user_id = 'u-owner'"
        ),
        0
    );
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM app_custom_card_state WHERE user_id = 'u-admin'"
        ),
        1
    );

    // Deleting u-admin SET NULLs updated_by_user_id on house card and feed, and cascades u-admin state.
    connection
        .execute("DELETE FROM auth_users WHERE id = 'u-admin'", [])
        .unwrap();
    let house_updater: Option<String> = connection
        .query_row(
            "SELECT updated_by_user_id FROM app_custom_cards WHERE id = 'c-house'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(house_updater, None);
    let feed_updater: Option<String> = connection
        .query_row(
            "SELECT updated_by_user_id FROM app_card_feeds WHERE slug = 'vinyl-news'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(feed_updater, None);
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM app_custom_card_state"),
        0
    );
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

/// 0208 adds 12 missing indexes, drops 8 dead/redundant indexes, narrows
/// `idx_local_tracks_recording_lower` to a partial index on non-NULL values,
/// and puts every companion query onto its index.
#[test]
fn efficiency_indexes_wave_upgrade_plans_and_index_deltas() {
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 208)
        .expect("migration 0208 must be registered");
    let connection = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 207);

    let connection = migrate(connection, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 208);

    let indexes = texts(
        &connection,
        "SELECT name FROM sqlite_master WHERE type = 'index'",
        [],
    );
    for added in [
        "idx_local_albums_latest_release",
        "idx_download_tasks_activity",
        "idx_download_tasks_ask",
        "idx_media_playback_events_ended_at",
        "idx_play_history_rg_lower",
        "idx_library_publish_blob_refs_owner",
        "idx_catalog_playlist_tracks_source_local",
        "idx_acquire_new_release_feed_discovered",
        "idx_library_identification_attempts_completed",
        "idx_download_quarantine_rg_lower",
        "idx_compat_bookmarks_file",
        "idx_compat_play_queue_items_file",
        "idx_local_tracks_recording_lower",
    ] {
        assert!(
            indexes.iter().any(|name| name == added),
            "expected index {added} to exist after 0208"
        );
    }
    for dropped in [
        "idx_local_tracks_path_hash",
        "idx_local_tracks_stat",
        "idx_local_tracks_tag",
        "idx_local_tracks_policy",
        "idx_local_artists_normalized",
        "idx_download_tasks_username",
        "idx_download_tasks_type",
        "idx_custom_edition_album",
    ] {
        assert!(
            !indexes.iter().any(|name| name == dropped),
            "expected dead/redundant index {dropped} to be dropped by 0208"
        );
    }

    let rec_ddl: String = connection
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = 'idx_local_tracks_recording_lower'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        rec_ddl.contains("WHERE embedded_recording_mbid IS NOT NULL"),
        "idx_local_tracks_recording_lower must be partial: {rec_ddl}"
    );

    let plan_checks: &[(&str, &str, &str)] = &[
        (
            "LATEST_RELEASE_ALBUMS",
            "SELECT a.id FROM local_albums a LEFT JOIN local_artists an ON an.id = a.album_artist_id \
             WHERE a.retired_into_album_id IS NULL AND a.has_indexed_track = 1 AND a.year IS NOT NULL \
             ORDER BY a.year DESC, a.created_at DESC, a.id LIMIT ?1",
            "idx_local_albums_latest_release",
        ),
        (
            "ACTIVITY_COUNTS",
            "SELECT COALESCE(SUM(status IN ('queued', 'downloading', 'processing')), 0), \
             COALESCE(SUM(status = 'failed' AND cleared_at IS NULL), 0) \
             FROM download_tasks INDEXED BY idx_download_tasks_activity \
             WHERE (?1 IS NULL OR user_id = ?1) \
               AND (status IN ('queued', 'downloading', 'processing') \
                    OR (status = 'failed' AND cleared_at IS NULL))",
            "COVERING INDEX idx_download_tasks_activity",
        ),
        (
            "RETRYABLE",
            "SELECT * FROM download_tasks t \
             WHERE t.status IN ('failed', 'partial') AND t.origin != 'upgrade' AND t.cleared_at IS NULL \
               AND t.retry_count < ?1 \
               AND NOT EXISTS (SELECT 1 FROM download_tasks n \
                 WHERE n.user_id = t.user_id AND n.download_type = t.download_type \
                   AND (t.download_type = 'track' OR n.release_group_mbid = t.release_group_mbid) \
                   AND COALESCE(n.recording_mbid, '') = COALESCE(t.recording_mbid, '') \
                   AND n.origin != 'upgrade' \
                   AND (n.created_at > t.created_at OR (n.created_at = t.created_at AND n.rowid > t.rowid)))",
            "idx_download_tasks_ask",
        ),
        (
            "SETTLEABLE",
            "SELECT * FROM download_tasks t \
             WHERE t.status = 'failed' AND t.download_type = 'album' AND t.origin != 'upgrade' \
               AND (t.retry_count >= ?1 OR EXISTS (SELECT 1 FROM download_tasks n \
                 WHERE n.user_id = t.user_id AND n.download_type = t.download_type \
                   AND n.release_group_mbid = t.release_group_mbid \
                   AND COALESCE(n.recording_mbid, '') = COALESCE(t.recording_mbid, '') \
                   AND n.origin != 'upgrade' \
                   AND (n.created_at > t.created_at OR (n.created_at = t.created_at AND n.rowid > t.rowid))))",
            "idx_download_tasks_ask",
        ),
        (
            "RETRY_ANCHOR",
            "SELECT t.status FROM download_tasks t WHERE t.id = ?1 AND t.origin != 'upgrade' \
               AND t.cleared_at IS NULL \
               AND NOT EXISTS (SELECT 1 FROM download_tasks n \
                 WHERE n.user_id = t.user_id AND n.download_type = t.download_type \
                   AND (t.download_type = 'track' OR n.release_group_mbid = t.release_group_mbid) \
                   AND COALESCE(n.recording_mbid, '') = COALESCE(t.recording_mbid, '') \
                   AND n.origin != 'upgrade' \
                   AND (n.created_at > t.created_at OR (n.created_at = t.created_at AND n.rowid > t.rowid)))",
            "idx_download_tasks_ask",
        ),
        (
            "NEWEST_UNSETTLED",
            "SELECT * FROM download_tasks t \
             WHERE t.status IN ('failed', 'partial') AND (?1 IS NULL OR t.user_id = ?1) \
               AND t.cleared_at IS NULL \
               AND NOT EXISTS (SELECT 1 FROM download_tasks n \
                 WHERE n.user_id = t.user_id AND n.download_type = t.download_type \
                   AND n.release_group_mbid = t.release_group_mbid \
                   AND COALESCE(n.recording_mbid, '') = COALESCE(t.recording_mbid, '') \
                   AND (n.created_at > t.created_at OR (n.created_at = t.created_at AND n.rowid > t.rowid)))",
            "idx_download_tasks_ask",
        ),
        (
            "PRUNE_OLD_EVENTS_CHUNK",
            "DELETE FROM media_playback_events \
             WHERE id IN (SELECT id FROM media_playback_events WHERE ended_at < ?1 LIMIT 500)",
            "idx_media_playback_events_ended_at",
        ),
        (
            "HELD_BY_OTHERS_RG",
            "SELECT EXISTS (SELECT 1 FROM library_play_history p \
               WHERE p.release_group_mbid IS NOT NULL AND lower(p.release_group_mbid) = ?1 AND p.user_id != ?2)",
            "idx_play_history_rg_lower",
        ),
        (
            "BLOB_REFS_OWNER",
            "SELECT 1 FROM library_publish_blob_refs WHERE owner_kind = 'operation' AND owner_id = ?1",
            "idx_library_publish_blob_refs_owner",
        ),
        (
            "UNLINK_LOCAL_PLAYLIST_TRACKS",
            "UPDATE catalog_playlist_tracks SET library_file_id = NULL \
             WHERE id IN (SELECT id FROM catalog_playlist_tracks WHERE source_type = 'local' \
               AND library_file_id IS NOT NULL AND library_file_id IN (SELECT value FROM json_each(?1)) \
               UNION SELECT id FROM catalog_playlist_tracks WHERE source_type = 'local' \
               AND track_source_id IS NOT NULL AND track_source_id IN (SELECT value FROM json_each(?1)))",
            "idx_catalog_playlist_tracks_source_local",
        ),
        (
            "PRUNE_NEW_RELEASE_FEED_CHUNK",
            "DELETE FROM acquire_new_release_feed WHERE release_group_mbid_lower IN \
             (SELECT release_group_mbid_lower FROM acquire_new_release_feed WHERE discovered_at < ?1 LIMIT 500)",
            "idx_acquire_new_release_feed_discovered",
        ),
        (
            "PRUNE_IDENTIFICATION_ATTEMPTS_CHUNK",
            "DELETE FROM library_identification_attempts WHERE id IN \
             (SELECT a.id FROM library_identification_attempts a WHERE a.completed_at < ?1 LIMIT 500)",
            "idx_library_identification_attempts_completed",
        ),
        (
            "PURGE_ALBUM_QUARANTINE",
            "DELETE FROM download_quarantine WHERE lower(release_group_mbid) = lower(?1) AND quarantined_at <= ?2",
            "idx_download_quarantine_rg_lower",
        ),
        (
            "BOOKMARKS_OF_TRACK",
            "SELECT user_id FROM compat_bookmarks WHERE file_id = ?1",
            "idx_compat_bookmarks_file",
        ),
        (
            "REPOINT_QUEUE_ITEMS",
            "UPDATE compat_play_queue_items SET file_id = ?2 WHERE file_id = ?1",
            "idx_compat_play_queue_items_file",
        ),
        (
            "EMBEDDED_RECORDING_PARTIAL",
            "SELECT id FROM local_tracks WHERE embedded_recording_mbid IS NOT NULL AND lower(embedded_recording_mbid) = ?1",
            "idx_local_tracks_recording_lower",
        ),
    ];

    for (label, sql, expected) in plan_checks {
        let plan = query_plan_lines(&connection, sql);
        assert!(
            plan.iter().any(|line| line.contains(expected)),
            "{label} must use {expected}: {plan:?}"
        );
    }
}

/// 0209 guards all four genre-artwork update triggers so unchanged rescan
/// upserts bump zero revisions, removes cascading double-refreshes in artist
/// count triggers while keeping exact agreement with `library_artist_counts_rule`,
/// and folds `trg_user_album_plays_refresh` into a single range-seekable grouped
/// join on `idx_play_history_user_track`.
#[test]
fn trigger_guards_and_perf_upgrade_keeps_parity_and_skips_noops() {
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 209)
        .expect("migration 0209 must be registered");
    let connection = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    let connection = migrate(connection, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 209);

    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'Ada', 1);
             INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) VALUES
                 ('a1', 'Alpha', 'alpha', 'person', 1, 1),
                 ('a2', 'Beta', 'beta', 'person', 2, 2),
                 ('a3', 'Gamma', 'gamma', 'person', 3, 3),
                 ('a4', 'Delta', 'delta', 'person', 4, 4);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_name, album_artist_name_folded, album_artist_id,
                 grouping_source, created_at, updated_at) VALUES
                 ('al1', 'r1', 'g1', 'First', 'first', 'Alpha', 'alpha', 'a1', 'automatic', 10, 10),
                 ('al2', 'r1', 'g2', 'Second', 'second', 'Alpha', 'alpha', 'a1', 'automatic', 11, 11);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
                 path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                 album_title, album_title_folded, disc_number, track_number, genre, genre_folded,
                 file_format, availability, ingest_source, imported_at, membership_source) VALUES
                 ('t1', 'al1', 'r1', '/m/1.flac', '1.flac', 'h1', 100, 1, 's1', 'One', 'one',
                  'First', 'first', 1, 1, 'Jazz', 'jazz', 'flac', 'indexed', 'scan', 10, 'automatic'),
                 ('t2', 'al1', 'r1', '/m/2.flac', '2.flac', 'h2', 100, 1, 's2', 'Two', 'two',
                  'First', 'first', 1, 2, 'Jazz', 'jazz', 'flac', 'indexed', 'scan', 10, 'automatic');
             INSERT INTO local_track_genres (local_track_id, position, name, folded_name, source) VALUES
                 ('t1', 0, 'Jazz', 'jazz', 'local');
             INSERT INTO local_album_artwork (local_album_id, cover_url, source, source_locator, content_hash, version, updated_at) VALUES
                 ('al1', NULL, 'folder', '/m/cover.jpg', 'hash-1', 1, 10);
             INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) VALUES
                 ('t1', 0, 'a1', 'main'),
                 ('t1', 1, 'a2', 'guest'),
                 ('t2', 0, 'a3', 'guest');",
        )
        .unwrap();

    // --- 1. Genre artwork trigger guards ---
    let genre_rev = |conn: &Connection, genre: &str| -> i64 {
        conn.query_row(
            "SELECT COALESCE((SELECT value FROM catalog_genre_artwork_revisions WHERE genre_folded = ?1), 0)",
            [genre],
            |row| row.get(0),
        )
        .unwrap()
    };
    let rev0 = genre_rev(&connection, "jazz");
    assert!(rev0 > 0);

    // No-op updates on all 4 watched tables must NOT bump revisions.
    connection
        .execute_batch(
            "UPDATE local_albums SET title = title, album_artist_id = album_artist_id,
                 album_artist_name = album_artist_name, retired_into_album_id = retired_into_album_id,
                 updated_at = 20 WHERE id = 'al1';
             UPDATE local_track_genres SET name = name, folded_name = folded_name
                 WHERE local_track_id = 't1' AND position = 0;
             UPDATE local_tracks SET genre = genre, genre_folded = genre_folded,
                 availability = availability, local_album_id = local_album_id,
                 file_mtime_ns = 99 WHERE id = 't1';
             UPDATE local_album_artwork SET cover_url = cover_url, source = source,
                 source_locator = source_locator, content_hash = content_hash,
                 version = version, updated_at = 99, row_revision = row_revision + 1
                 WHERE local_album_id = 'al1';",
        )
        .unwrap();
    assert_eq!(
        genre_rev(&connection, "jazz"),
        rev0,
        "unchanged rescan upserts must fire zero genre-artwork revision bumps"
    );

    // Real changes on each of the 4 tables MUST bump revisions.
    connection
        .execute(
            "UPDATE local_albums SET title = 'First (Deluxe)' WHERE id = 'al1'",
            [],
        )
        .unwrap();
    let rev1 = genre_rev(&connection, "jazz");
    assert_eq!(rev1, rev0 + 1, "album title change bumps revision");

    connection
        .execute(
            "UPDATE local_track_genres SET name = 'JAZZ' WHERE local_track_id = 't1' AND position = 0",
            [],
        )
        .unwrap();
    let rev2 = genre_rev(&connection, "jazz");
    assert_eq!(rev2, rev1 + 1, "normalized genre change bumps revision");

    connection
        .execute(
            "UPDATE local_tracks SET genre = 'Soul', genre_folded = 'soul' WHERE id = 't1'",
            [],
        )
        .unwrap();
    assert!(
        genre_rev(&connection, "jazz") > rev2,
        "track genre change bumps old genre"
    );
    assert!(
        genre_rev(&connection, "soul") > 0,
        "track genre change bumps new genre"
    );

    // t1's normalized genre row is now 'soul', so artwork change on al1 bumps 'soul'.
    let soul_rev = genre_rev(&connection, "soul");
    connection
        .execute(
            "UPDATE local_album_artwork SET content_hash = 'hash-2', version = 2 WHERE local_album_id = 'al1'",
            [],
        )
        .unwrap();
    assert_eq!(
        genre_rev(&connection, "soul"),
        soul_rev + 1,
        "artwork content_hash/version change bumps revision"
    );

    // --- 2. Artist counts trigger parity across all write kinds ---
    let assert_artist_counts_parity = |conn: &Connection, step: &str| {
        let actual = texts(
            conn,
            "SELECT local_artist_id || ':' || folded_name || ':' || album_count || ':' || appearance_count \
             FROM library_artist_counts ORDER BY local_artist_id",
            [],
        );
        let expected = texts(
            conn,
            "SELECT local_artist_id || ':' || folded_name || ':' || album_count || ':' || appearance_count \
             FROM library_artist_counts_rule ORDER BY local_artist_id",
            [],
        );
        assert_eq!(actual, expected, "artist counts drift after: {step}");
    };
    assert_artist_counts_parity(&connection, "initial seed");

    // Add co-album-artist with existing track credit (a2) and without track credit (a4).
    connection
        .execute_batch(
            "INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) VALUES
                 ('al1', 0, 'a1', 'main'),
                 ('al1', 1, 'a2', 'main'),
                 ('al1', 2, 'a4', 'main');",
        )
        .unwrap();
    assert_artist_counts_parity(&connection, "insert co-album-artists");

    // Duplicate credit for a2 at another position, then remove one.
    connection
        .execute(
            "INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) \
             VALUES ('al1', 3, 'a2', 'guest')",
            [],
        )
        .unwrap();
    assert_artist_counts_parity(&connection, "insert duplicate co-artist");
    connection
        .execute(
            "DELETE FROM local_album_artists WHERE local_album_id = 'al1' AND position = 3",
            [],
        )
        .unwrap();
    assert_artist_counts_parity(&connection, "delete duplicate co-artist");

    // Update co-album-artist credit from a2 (has track credit) to a3 (has track credit).
    connection
        .execute(
            "UPDATE local_album_artists SET local_artist_id = 'a3' \
             WHERE local_album_id = 'al1' AND position = 1",
            [],
        )
        .unwrap();
    assert_artist_counts_parity(&connection, "update co-artist a2 -> a3");

    // Change primary album_artist_id from a1 to a2 (a1 still in local_album_artists, a2 is guest).
    connection
        .execute(
            "UPDATE local_albums SET album_artist_id = 'a2' WHERE id = 'al1'",
            [],
        )
        .unwrap();
    assert_artist_counts_parity(&connection, "change primary album_artist_id a1 -> a2");

    // Change primary album_artist_id from a2 to a4 (a4 already in local_album_artists, a2 loses ownership).
    connection
        .execute(
            "UPDATE local_albums SET album_artist_id = 'a4' WHERE id = 'al1'",
            [],
        )
        .unwrap();
    assert_artist_counts_parity(&connection, "change primary album_artist_id a2 -> a4");

    // Retire al1 into al2, then unretire.
    connection
        .execute(
            "UPDATE local_albums SET retired_into_album_id = 'al2' WHERE id = 'al1'",
            [],
        )
        .unwrap();
    assert_artist_counts_parity(&connection, "retire al1");
    connection
        .execute(
            "UPDATE local_albums SET retired_into_album_id = NULL WHERE id = 'al1'",
            [],
        )
        .unwrap();
    assert_artist_counts_parity(&connection, "unretire al1");

    // Flip has_indexed_track 1 -> 0 -> 1 via track availability.
    connection
        .execute(
            "UPDATE local_tracks SET availability = 'missing' WHERE local_album_id = 'al1'",
            [],
        )
        .unwrap();
    assert_artist_counts_parity(&connection, "all tracks missing");
    connection
        .execute(
            "UPDATE local_tracks SET availability = 'indexed' WHERE local_album_id = 'al1'",
            [],
        )
        .unwrap();
    assert_artist_counts_parity(&connection, "tracks restored to indexed");

    // Delete co-album-artist rows.
    connection
        .execute(
            "DELETE FROM local_album_artists WHERE local_album_id = 'al1'",
            [],
        )
        .unwrap();
    assert_artist_counts_parity(&connection, "delete all local_album_artists");

    // --- 3. trg_user_album_plays_refresh boundary cases & query plan ---
    let album_play = |conn: &Connection| -> Option<(i64, i64, i64)> {
        conn.query_row(
            "SELECT plays, last_played_at, played FROM library_user_album_plays \
             WHERE user_id = 'u1' AND local_album_id = 'al1'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .ok()
    };

    // Plays at ms 999 (sec 0), 1000 (sec 1), 1999 (sec 1), 2000 (sec 2).
    connection
        .execute_batch(
            "INSERT INTO library_play_history (id, user_id, local_track_id, local_album_id,
                 track_name, artist_name, played_at) VALUES
                 ('p1', 'u1', 't1', 'al1', 'One', 'Alpha', 999),
                 ('p2', 'u1', 't1', 'al1', 'One', 'Alpha', 1000),
                 ('p3', 'u1', 't1', 'al1', 'One', 'Alpha', 1999),
                 ('p4', 'u1', 't1', 'al1', 'One', 'Alpha', 2000);",
        )
        .unwrap();
    // marked_unplayed_at IS NULL -> all 4 plays count, album not fully played (t2 has 0).
    assert_eq!(album_play(&connection), Some((4, 2000, 0)));

    // marked_unplayed_at = 0 -> sec 0 excluded (999 excluded), secs 1..2 counted (1000, 1999, 2000 -> 3).
    connection
        .execute(
            "INSERT INTO catalog_user_play_marks (user_id, local_track_id, marked_unplayed_at) \
             VALUES ('u1', 't1', 0)",
            [],
        )
        .unwrap();
    assert_eq!(album_play(&connection), Some((3, 2000, 0)));

    // marked_unplayed_at = 999 -> still sec 0, so 1000/1999/2000 still count (3).
    connection
        .execute(
            "UPDATE catalog_user_play_marks SET marked_unplayed_at = 999 \
             WHERE user_id = 'u1' AND local_track_id = 't1'",
            [],
        )
        .unwrap();
    assert_eq!(album_play(&connection), Some((3, 2000, 0)));

    // marked_unplayed_at = 1000 -> sec 1 excluded (1000 and 1999 excluded), only 2000 counts (1).
    connection
        .execute(
            "UPDATE catalog_user_play_marks SET marked_unplayed_at = 1000 \
             WHERE user_id = 'u1' AND local_track_id = 't1'",
            [],
        )
        .unwrap();
    assert_eq!(album_play(&connection), Some((1, 2000, 0)));

    // marked_unplayed_at = 1001 -> still sec 1, only 2000 counts (1).
    connection
        .execute(
            "UPDATE catalog_user_play_marks SET marked_unplayed_at = 1001 \
             WHERE user_id = 'u1' AND local_track_id = 't1'",
            [],
        )
        .unwrap();
    assert_eq!(album_play(&connection), Some((1, 2000, 0)));

    // Mark t2 played at 5500 -> t1 has 1 play (2000), t2 has mark (5000) -> plays=2, last=5000, played=1.
    connection
        .execute(
            "INSERT INTO catalog_user_play_marks (user_id, local_track_id, marked_played_at) \
             VALUES ('u1', 't2', 5500)",
            [],
        )
        .unwrap();
    assert_eq!(album_play(&connection), Some((2, 5000, 1)));

    // Verify range seek on idx_play_history_user_track in the trigger's grouped join.
    let plan = query_plan_lines(
        &connection,
        "SELECT t.availability = 'indexed', m.marked_played_at / 1000, COUNT(h.played_at), MAX(h.played_at) / 1000 \
         FROM local_tracks t \
         LEFT JOIN catalog_user_play_marks m ON m.user_id = ?1 AND m.local_track_id = t.id \
         LEFT JOIN library_play_history h INDEXED BY idx_play_history_user_track \
           ON h.user_id = ?1 AND h.local_track_id = t.id \
          AND h.played_at >= COALESCE((m.marked_unplayed_at / 1000 + 1) * 1000, -9223372036854775807) \
         WHERE t.local_album_id = ?2 GROUP BY t.search_key",
    );
    assert!(
        plan.iter().any(|line| {
            line.contains("COVERING INDEX idx_play_history_user_track")
                && line.contains("played_at>?")
        }),
        "trg_user_album_plays_refresh must range-seek played_at on idx_play_history_user_track: {plan:?}"
    );
}

/// 0210 adds the STRICT `local_track_isrcs` table, backfills existing
/// `local_track_edition_tags.isrcs`, keeps it synchronized via triggers on
/// insert/update/delete/cascade, and serves `owned_isrcs_in` via a pure
/// covering index seek on `idx_local_track_isrcs_isrc`.
#[test]
fn local_track_isrcs_upgrade_backfills_triggers_and_seeks_covering_index() {
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 210)
        .expect("migration 0210 must be registered");
    let connection = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 209);

    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
             VALUES ('a1', 'Artist', 'artist', 'person', 1, 1);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_name, album_artist_name_folded, album_artist_id,
                 grouping_source, created_at, updated_at)
             VALUES ('al1', 'r1', 'g1', 'Album', 'album', 'Artist', 'artist', 'a1', 'automatic', 1, 1);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
                 path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                 album_title, album_title_folded, disc_number, track_number, file_format,
                 availability, ingest_source, imported_at, membership_source) VALUES
                 ('t1', 'al1', 'r1', '/m/1.flac', '1.flac', 'h1', 100, 1, 's1', 'One', 'one', 'Album', 'album', 1, 1, 'flac', 'indexed', 'scan', 1, 'automatic'),
                 ('t2', 'al1', 'r1', '/m/2.flac', '2.flac', 'h2', 100, 1, 's2', 'Two', 'two', 'Album', 'album', 1, 2, 'flac', 'indexed', 'scan', 1, 'automatic'),
                 ('t3', 'al1', 'r1', '/m/3.flac', '3.flac', 'h3', 100, 1, 's3', 'Three', 'three', 'Album', 'album', 1, 3, 'flac', 'indexed', 'scan', 1, 'automatic'),
                 ('t4', 'al1', 'r1', '/m/4.flac', '4.flac', 'h4', 100, 1, 's4', 'Four', 'four', 'Album', 'album', 1, 4, 'flac', 'missing', 'scan', 1, 'automatic'),
                 ('t5', 'al1', 'r1', '/m/5.flac', '5.flac', 'h5', 100, 1, 's5', 'Five', 'five', 'Album', 'album', 1, 5, 'flac', 'indexed', 'scan', 1, 'automatic');
             INSERT INTO local_track_edition_tags (local_track_id, isrcs) VALUES
                 ('t1', ' usabc2400001 , GBXYZ2400002, usabc2400001 , , '),
                 ('t2', '\"bad\"\\tag\n,USQUO2400003'),
                 ('t3', ''),
                 ('t4', NULL);",
        )
        .unwrap();

    let connection = migrate(connection, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 210);
    connection
        .execute_batch("PRAGMA foreign_keys = ON;")
        .unwrap();

    let isrc_rows = |conn: &Connection| {
        texts(
            conn,
            "SELECT local_track_id || ':' || isrc FROM local_track_isrcs \
             ORDER BY local_track_id, isrc",
            [],
        )
    };

    // Backfill populated normalized, uppercased, trimmed, deduplicated tokens.
    assert_eq!(
        isrc_rows(&connection),
        [
            "t1:GBXYZ2400002",
            "t1:USABC2400001",
            "t2:\"BAD\"\\TAG\n",
            "t2:USQUO2400003",
        ]
    );

    // AFTER INSERT trigger.
    connection
        .execute(
            "INSERT INTO local_track_edition_tags (local_track_id, isrcs) \
             VALUES ('t5', 'de1234567890, DE1234567890 , fr9999999999')",
            [],
        )
        .unwrap();
    assert_eq!(
        isrc_rows(&connection),
        [
            "t1:GBXYZ2400002",
            "t1:USABC2400001",
            "t2:\"BAD\"\\TAG\n",
            "t2:USQUO2400003",
            "t5:DE1234567890",
            "t5:FR9999999999",
        ]
    );

    // AFTER UPDATE trigger: replace ISRCs, clear to NULL, clear to empty.
    connection
        .execute(
            "UPDATE local_track_edition_tags SET isrcs = 'jp0000000001' WHERE local_track_id = 't5'",
            [],
        )
        .unwrap();
    assert_eq!(
        texts(
            &connection,
            "SELECT isrc FROM local_track_isrcs WHERE local_track_id = 't5'",
            [],
        ),
        ["JP0000000001"]
    );
    connection
        .execute(
            "UPDATE local_track_edition_tags SET isrcs = NULL WHERE local_track_id = 't5'",
            [],
        )
        .unwrap();
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM local_track_isrcs WHERE local_track_id = 't5'"
        ),
        0
    );

    // AFTER DELETE trigger on local_track_edition_tags.
    connection
        .execute(
            "DELETE FROM local_track_edition_tags WHERE local_track_id = 't2'",
            [],
        )
        .unwrap();
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM local_track_isrcs WHERE local_track_id = 't2'"
        ),
        0
    );

    // ON DELETE CASCADE from local_tracks.
    connection
        .execute("DELETE FROM local_tracks WHERE id = 't1'", [])
        .unwrap();
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM local_track_isrcs"),
        0
    );

    // Verify owned_isrcs_in query plan uses covering index seek with zero table scans.
    let plan = query_plan_lines(
        &connection,
        "SELECT DISTINCT i.isrc FROM local_track_isrcs i \
         JOIN local_tracks t ON t.id = i.local_track_id \
         WHERE i.isrc IN (?1, ?2, ?3) AND +t.availability = 'indexed'",
    );
    assert!(
        plan.iter().any(|line| {
            line.contains("SEARCH i USING COVERING INDEX idx_local_track_isrcs_isrc")
        }),
        "owned_isrcs_in must seek idx_local_track_isrcs_isrc: {plan:?}"
    );
    assert!(
        !plan.iter().any(|line| line.contains("SCAN")),
        "owned_isrcs_in must never scan any table: {plan:?}"
    );
}

/// The backfill and triggers agree with history through insert, retarget,
/// track move, detach, single delete, and account removal.
#[test]
fn server_play_counts_upgrade_and_keep_in_step_with_history() {
    let at = MIGRATIONS.iter().position(|m| m.version == 212).unwrap();
    let conn = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&conn, "PRAGMA user_version"), 211);
    conn.execute_batch(
        "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u','User',1), ('v','Visitor',1);
         INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
             VALUES ('ar','Artist','artist','person',1,1), ('ar2','Other','other','person',1,1);
         INSERT INTO local_albums (id,root_id,grouping_key,title,title_folded,album_artist_id,
                                  grouping_source,created_at,updated_at)
             VALUES ('a','r','a','Album','album','ar','automatic',1,1),
                    ('b','r','b','Other','other','ar2','automatic',1,1);
         INSERT INTO local_tracks (id,local_album_id,root_id,file_path,relative_path,path_hash,
                                  file_size_bytes,file_mtime_ns,stat_revision,title,title_folded,
                                  album_title,album_title_folded,file_format,ingest_source,imported_at,
                                  membership_source)
             VALUES ('t','a','r','/music/t.flac','t.flac','t',1,0,'s','Track','track',
                     'Album','album','flac','scan',1,'automatic');
         INSERT INTO library_play_history
             (id,user_id,local_track_id,local_album_id,local_artist_id,track_name,artist_name,played_at)
             VALUES ('p1','u','t','a','ar','Track','Artist',1000),
                    ('p2','v',NULL,'a','ar','Album','Artist',2000),
                    ('p3','v',NULL,NULL,NULL,'Unknown','Unknown',3000);",
    )
    .unwrap();
    let conn = migrate(conn, &CHAIN).unwrap();
    assert_eq!(scalar(&conn, "PRAGMA user_version"), latest_version());
    let totals = || {
        texts(
            &conn,
            "SELECT item_kind || ':' || item_id || ':' || plays FROM media_server_play_counts ORDER BY item_kind, item_id",
            [],
        )
    };
    // Backfill rolls track plays (p1) + direct album plays (p2) into album:a without double counting.
    assert_eq!(totals(), ["album:a:2", "artist:ar:2", "track:t:1"]);

    // Unfiled insert is a no-op; filed insert increments all three kinds.
    conn.execute_batch(
        "INSERT INTO library_play_history
             (id,user_id,local_track_id,local_album_id,local_artist_id,track_name,artist_name,played_at)
             VALUES ('p-unfiled','v',NULL,NULL,NULL,'Unfiled','Unfiled',3500),
                    ('p4','v','t','a','ar','Track','Artist',4000);",
    )
    .unwrap();
    assert_eq!(totals(), ["album:a:3", "artist:ar:3", "track:t:2"]);

    // Single-column artist retarget updates only artist counts (album and track stay unchanged).
    conn.execute_batch("UPDATE library_play_history SET local_artist_id = 'ar2' WHERE id = 'p1';")
        .unwrap();
    assert_eq!(
        totals(),
        ["album:a:3", "artist:ar:2", "artist:ar2:1", "track:t:2"]
    );

    // Retargeting p2 onto track t (which is on album a) keeps album:a at 3 while adding track:t.
    // Non-key played_at update is ignored.
    conn.execute_batch(
        "UPDATE library_play_history SET local_track_id = 't', local_album_id = 'b',
             local_artist_id = 'ar2' WHERE id = 'p2';
         UPDATE library_play_history SET played_at = 9 WHERE id = 'p1';",
    )
    .unwrap();
    assert_eq!(
        totals(),
        ["album:a:3", "artist:ar:1", "artist:ar2:2", "track:t:3"]
    );

    // Moving played track t from album a to album b shifts all 3 of t's plays to album b.
    // Syncing local_album_id on history rows for track t afterwards does not double-move.
    conn.execute_batch(
        "UPDATE local_tracks SET local_album_id = 'b' WHERE id = 't';
         UPDATE library_play_history SET local_album_id = 'b' WHERE local_track_id = 't';",
    )
    .unwrap();
    assert_eq!(
        totals(),
        ["album:b:3", "artist:ar:1", "artist:ar2:2", "track:t:3"]
    );

    // Detaching p2 back to direct album a and deleting p4 updates rolled-up album and track counts.
    conn.execute_batch(
        "UPDATE library_play_history SET local_track_id = NULL, local_album_id = 'a'
             WHERE id = 'p2';
         DELETE FROM library_play_history WHERE id = 'p4';",
    )
    .unwrap();
    assert_eq!(
        totals(),
        ["album:a:1", "album:b:1", "artist:ar2:2", "track:t:1"]
    );

    // Deleting user v subtracts v's plays (p2) in one grouped pass without double-decrement.
    conn.execute_batch("DELETE FROM auth_users WHERE id = 'v'")
        .unwrap();
    assert_eq!(totals(), ["album:b:1", "artist:ar2:1", "track:t:1"]);

    // Detaching the last remaining play (p1) empties media_server_play_counts.
    conn.execute_batch(
        "UPDATE library_play_history SET local_track_id = NULL, local_album_id = NULL,
             local_artist_id = NULL WHERE id = 'p1';",
    )
    .unwrap();
    assert!(totals().is_empty());
}

/// Tables whose rows a person's library narrows: a list or count reading
/// one answers for one person's view unless it is listed below.
const VIEW_TABLES: &[&str] = &[
    "local_albums",
    "local_tracks",
    "local_artists",
    "library_artist_counts",
    "library_artist_album_credits",
    "catalog_track_format_stats",
    "local_track_genres",
];

/// The rule of what is in nobody's library, which binds no person.
const NOBODYS: &str = "FROM auth_users nu WHERE nu.library_mode = 'whole'";

/// Reads of those tables that answer for no one person, by module or by
/// name, each with why. An entry ending in `::` or `_` covers every name it
/// starts.
const NO_VIEW: &[(&[&str], &str)] = &[
    (
        &["droppedneedle_library::"],
        "the library crate's scans, identification, corrections, files and admin work act on the \
         one set of files, never one person's view",
    ),
    (
        &["droppedneedle_tool::"],
        "the offline upgrade and recovery tool serves no person",
    ),
    (
        &["droppedneedle_kernel::"],
        "the job queue and the planner statistics count the server",
    ),
    (
        &["droppedneedle_media::"],
        "a stream, a download and a recorded play reach a file by id; what a person may play is \
         the playback rule, not a list",
    ),
    (
        &["droppedneedle::admin::"],
        "the support bundle counts the server for an admin",
    ),
    (
        &["droppedneedle::settings::"],
        "the library folder settings count the server for an admin",
    ),
    (
        &["droppedneedle::layouts::"],
        "a widget's source is checked by id",
    ),
    (
        &[
            "droppedneedle_acquire::downloads::",
            "droppedneedle_acquire::flows::",
            "droppedneedle_acquire::landing::",
            "droppedneedle_acquire::requests::sql::HELD_BY_OTHERS",
            "droppedneedle_acquire::requests::sql::PLANNED_COPY",
        ],
        "acquisition decides what the server holds",
    ),
    (
        &["droppedneedle_acquire::requests::sql::LIBRARY_BYTES"],
        "the storage quota counts the server",
    ),
    (
        &["droppedneedle_acquire::requests::sql::USER_BYTES"],
        "the storage quota counts a person's downloads",
    ),
    (
        &["droppedneedle_acquire::requests::sql::TASK_PLACED_ALBUMS"],
        "a landing reads the albums its task placed",
    ),
    (
        &[
            "droppedneedle_acquire::requests::sql::HELD_ALBUMS",
            "droppedneedle_acquire::requests::sql::ALBUMS_TO_ADD",
            "droppedneedle_acquire::requests::sql::LIVE_ALBUMS",
            "droppedneedle_acquire::requests::sql::ALBUM_TITLE",
            "droppedneedle_acquire::requests::sql::LIBRARY_ADDS",
            "droppedneedle_acquire::requests::sql::LIBRARY_ADDS_PEOPLE",
        ],
        "the held door and a person's Add read albums by id, and the Approvals card reads \
         asks by person, whatever anyone's library shows",
    ),
    (
        &[
            "droppedneedle_acquire::requests::sql::MIX_LIBRARY_FILES",
            "droppedneedle_acquire::requests::sql::FILES_ADDED_FOR",
            "droppedneedle_catalog::local::sql::OWNED_GROUPS",
        ],
        "the Weekly Mix asks only for what the server lacks; a restricted person's picks are \
         then kept to the albums added for them",
    ),
    (
        &[
            "droppedneedle_catalog::local::admin_library::sql::SEED_ALBUMS",
            "droppedneedle_catalog::local::admin_library::sql::ALBUM_PEOPLE",
            "droppedneedle_catalog::local::admin_library::sql::HELD_ALBUM_IDS",
        ],
        "an admin's library changes read albums by id and every account's place",
    ),
    (
        &["droppedneedle_catalog::artwork::"],
        "a cover or a picture is served by id",
    ),
    (
        &["droppedneedle_catalog::youtube::"],
        "a song's link is read by id",
    ),
    (
        &["droppedneedle_catalog::local::copies::"],
        "a track's copies open from the track, by id",
    ),
    (
        &["droppedneedle_compat::jellyfin::ids::"],
        "the Jellyfin id table names every item once, for all",
    ),
    (
        &["droppedneedle_compat::sql::ARTISTS_WITH_LOCAL_ART"],
        "an artist's picture is served by id",
    ),
    (
        &[
            "droppedneedle_catalog::collections::sql::COPY_IDS",
            "droppedneedle_catalog::collections::sql::EXPORT_ENTRIES",
        ],
        "a playlist entry is read by id",
    ),
    (
        &["droppedneedle_catalog::collections::sql::MARK_PLAY"],
        "a play is marked by id",
    ),
    (
        &[
            "droppedneedle_catalog::collections::sql::HELD_COPIES",
            "droppedneedle_catalog::collections::sql::LIBRARY_COPY_",
            "droppedneedle_catalog::collections::sql::LINK_LIBRARY_COPY",
            "droppedneedle_catalog::collections::sql::PLAYLISTS_TO_LINK",
        ],
        "a playlist links an entry to any file the server holds",
    ),
    (
        &[
            "droppedneedle_catalog::collections::sql::LIST_COVERS",
            "droppedneedle_catalog::collections::sql::PLAYLIST_COVERS",
        ],
        "a playlist's cover is drawn from its own entries",
    ),
    (
        &["droppedneedle_catalog::collections::sql::TRACKS_"],
        "a playlist plays every song in it, whoever's album it is",
    ),
    (
        &["droppedneedle_catalog::local::rules::sql::CURRENT_ARTISTS"],
        "a rule's artist is resolved by id",
    ),
    (
        &[
            "droppedneedle_catalog::local::rules::sql::TRACK_SEED_PROBE",
            "droppedneedle_catalog::local::rules::albums::sql::ALBUM_SEED_PROBE",
        ],
        "a probe sizes a rule's seeds; the list keeps the view",
    ),
    (
        &["droppedneedle_catalog::local::rules::artists::sql::SMART_ARTIST_SEEDED_"],
        "seeded only where the view narrows nothing (`plan_seen`)",
    ),
    (
        &[
            "droppedneedle_catalog::local::sql::ALBUM_PAGE",
            "droppedneedle_catalog::local::sql::ALBUM_KEY_AT",
            "droppedneedle_catalog::local::sql::ALBUM_LETTERS",
            "droppedneedle_catalog::local::sql::ALBUM_COUNT",
            "droppedneedle_catalog::local::sql::FAVORITE_ALBUM_PAGE",
            "droppedneedle_catalog::local::sql::FAVORITE_ALBUM_COUNT",
            "droppedneedle_catalog::local::sql::ARTIST_PAGE",
            "droppedneedle_catalog::local::sql::ARTIST_KEY_AT",
            "droppedneedle_catalog::local::sql::ARTIST_LETTERS",
            "droppedneedle_catalog::local::sql::ARTIST_TOTALS",
            "droppedneedle_catalog::local::sql::ARTIST_SCOPE_COUNT",
            "droppedneedle_catalog::local::sql::FAVORITE_ARTIST_PAGE",
            "droppedneedle_catalog::local::sql::FAVORITE_ARTIST_SCOPE_COUNT",
            "droppedneedle_catalog::local::sql::FAVORITE_ARTIST_TOTALS",
            "droppedneedle_catalog::local::sql::TRACK_PAGE_LIKE",
            "droppedneedle_catalog::local::sql::TRACK_PAGE_WORDS",
            "droppedneedle_catalog::local::sql::TRACK_KEY_AT_LIKE",
            "droppedneedle_catalog::local::sql::TRACK_KEY_AT_WORDS",
            "droppedneedle_catalog::local::sql::TRACK_LETTERS_LIKE",
            "droppedneedle_catalog::local::sql::TRACK_LETTERS_WORDS",
            "droppedneedle_catalog::local::sql::TRACK_COUNT_LIKE",
            "droppedneedle_catalog::local::sql::TRACK_COUNT_WORDS",
            "droppedneedle_catalog::local::sql::FAVORITE_TRACK_PAGE_LIKE",
            "droppedneedle_catalog::local::sql::FAVORITE_TRACK_PAGE_WORDS",
            "droppedneedle_catalog::local::sql::FAVORITE_TRACK_COUNT_LIKE",
            "droppedneedle_catalog::local::sql::FAVORITE_TRACK_COUNT_WORDS",
            "droppedneedle_catalog::local::sql::TRACK_TOTAL",
            "droppedneedle_catalog::local::sql::STATS",
            "droppedneedle_catalog::local::sql::STATS_FORMATS",
            "droppedneedle_catalog::local::sql::RECENT_ALBUM_IDS",
            "droppedneedle_catalog::local::sql::DECADES",
            "droppedneedle_catalog::local::sql::DECADE_COVER_LOCAL",
            "droppedneedle_catalog::local::sql::DECADE_COVER_GROUP",
            "droppedneedle_catalog::local::sql::GENRES",
            "droppedneedle_catalog::local::sql::ALBUM_FORMAT_COUNTS",
            "droppedneedle_catalog::local::sql::LED_ALBUM_COUNT",
            "droppedneedle_catalog::local::sql::APPEARANCE_COUNT",
            "droppedneedle_catalog::local::sql::PLAYER_NATURAL_KEYS",
            "droppedneedle_catalog::local::sql::TRACK_KEY_SPAN",
            "droppedneedle_catalog::local::sql::PLAYER_LISTED_TRACK_COUNT",
        ],
        "everyone's library: only `catalog::local` can name it, and only the files the \
         gates' `EVERYONES_READERS` lists, each where the view narrows nothing",
    ),
    (
        &[
            "droppedneedle_catalog::local::sql::ALBUM_BY_ID",
            "droppedneedle_catalog::local::sql::ALBUM_BY_GROUP",
            "droppedneedle_catalog::local::sql::ALBUM_COPIES",
            "droppedneedle_catalog::local::sql::ALBUM_PAGE_STATE",
            "droppedneedle_catalog::local::sql::ALBUM_ROWS",
            "droppedneedle_catalog::local::sql::ALBUM_TRACKS",
            "droppedneedle_catalog::local::sql::ALBUM_TRACKS_IN",
            "droppedneedle_catalog::local::sql::ALBUM_TRACK_COUNT",
            "droppedneedle_catalog::local::sql::ARTIST_BY_ID",
            "droppedneedle_catalog::local::sql::ARTIST_ROWS",
            "droppedneedle_catalog::local::sql::TRACKS_IN",
            "droppedneedle_catalog::local::sql::TRACK_BY_ID",
            "droppedneedle_catalog::local::sql::TRACK_HAS_LYRICS",
            "droppedneedle_catalog::local::sql::CURRENT_ALBUM",
            "droppedneedle_catalog::local::sql::CURRENT_ALBUMS",
            "droppedneedle_catalog::local::sql::CURRENT_ARTIST",
            "droppedneedle_catalog::local::sql::CURRENT_TRACK_ID",
            "droppedneedle_catalog::local::sql::GROUP_FOR_ALBUM",
            "droppedneedle_catalog::local::sql::LIVE_COPY_BY_GROUP",
            "droppedneedle_catalog::local::sql::ARTIST_FOR_MBID",
            "droppedneedle_catalog::local::sql::ARTISTS_FOR_MBIDS",
            "droppedneedle_catalog::local::sql::ARTIST_ART_IN",
            "droppedneedle_catalog::local::sql::GROUP_ART_IN",
            "droppedneedle_catalog::local::sql::ALBUM_SAMPLE_TRACKS",
            "droppedneedle_catalog::local::sql::ALBUM_EDITION_TRACKS",
            "droppedneedle_catalog::local::sql::ALBUM_ARTIST_CREDITS",
            "droppedneedle_catalog::local::sql::UNLINKED_COPIES",
            "droppedneedle_catalog::local::sql::OWNERS_BY_GROUP",
            "droppedneedle_catalog::local::sql::OWNERS_BY_RELEASE",
            "droppedneedle_catalog::local::sql::ALBUMS_WITH_EDITIONS",
        ],
        "read by id, or by a MusicBrainz id, and marked where it stands",
    ),
    (
        &[
            "droppedneedle_catalog::local::sql::PLAYER_TRACKS_IN",
            "droppedneedle_catalog::local::sql::PLAYER_ALBUMS_IN",
            "droppedneedle_catalog::local::sql::PLAYER_ALBUM_TRACK_PAGE",
            "droppedneedle_catalog::local::sql::PLAYER_EXISTING",
            "droppedneedle_catalog::local::sql::PLAYER_ALBUM_IDS",
            "droppedneedle_catalog::local::sql::ARTIST_TAG_IDS",
            "droppedneedle_catalog::local::sql::PLAYER_ALBUM_DISC_TOTALS",
            "droppedneedle_catalog::local::sql::PLAYER_PLAY_STATS",
            "droppedneedle_catalog::local::sql::PLAYER_ARTIST_DURATIONS",
        ],
        "a player app opens an item by id, or reads its tags, durations or plays; a list of \
         the caller's (stars, sound matches) keeps their view over the rows it read \
         (`tracks_by_ids`, `albums_by_ids`)",
    ),
    (
        &["droppedneedle_catalog::local::sql::PLAYABLE_COUNTS"],
        "the scan status counts the server's playable files",
    ),
    (
        &["droppedneedle_catalog::jam::"],
        "a Jam plays every song in its queue; what a person may add to it is the playback rule \
         (`view::playable`)",
    ),
    (
        &["droppedneedle_catalog::local::sql::STATS_EXTRAS"],
        "the review, check-albums and last-scan counts are work on the one set of files, shown to \
         everyone",
    ),
    (
        &["droppedneedle_catalog::local::sql::ARTIST_GAP_ALBUMS"],
        "read by id, or by a MusicBrainz id, and marked where it stands",
    ),
    (
        &["droppedneedle_catalog::local::sql::IMPORT_TRACKS"],
        "a playlist import links each song to any file the server holds, as the playlist links do",
    ),
    (
        &["droppedneedle_catalog::discover::sql::HAS_LOCAL_FILES"],
        "whether any file backs playback, for the server's status row",
    ),
    (
        &[
            "droppedneedle_catalog::discover::sql::LIBRARY_ARTIST_NAMES",
            "droppedneedle_catalog::discover::sql::LIBRARY_ARTIST_GENRES",
            "droppedneedle_catalog::discover::sql::NAMED_ARTISTS",
        ],
        "an artist's name or tags, read by MusicBrainz id or name",
    ),
    (
        &[
            "droppedneedle_catalog::discover::sql::SEED_HEARTS",
            "droppedneedle_catalog::discover::sql::SEED_RATINGS",
            "droppedneedle_catalog::discover::sql::SEED_PLAYLIST_ENTRIES",
            "droppedneedle_catalog::discover::engine::sql::HISTORY_ARTISTS",
            "droppedneedle_catalog::discover::home::sql::PLAYED_ALBUMS",
            "droppedneedle_catalog::discover::home::sql::RECENT_PLAYS",
            "droppedneedle_catalog::year::",
        ],
        "a person's own plays, hearts, ratings and playlists, read by id; a shelf of them marks \
         where each album stands",
    ),
    (
        &[
            "droppedneedle_catalog::discover::sql::PLAYLIST_ENTRIES",
            "droppedneedle_catalog::discover::sql::PLAYLIST_LIBRARY_TRACKS",
            "droppedneedle_catalog::discover::sql::RADIO_MIX_TRACKS",
            "droppedneedle_catalog::discover::sql::MIX_TRACKS_KEPT",
        ],
        "a playlist or a kept Daily Mix plays every song in it",
    ),
    (
        &[
            "droppedneedle_catalog::discover::sql::PICKS_ARRIVED",
            "droppedneedle_catalog::discover::sql::PICK_PLAYS",
        ],
        "the pick record notes when a pick reached the server and the person's own plays of it",
    ),
    (
        &[
            "droppedneedle_catalog::discover::sql::RELEASE_MARKS",
            "droppedneedle_catalog::discover::ownership::sql::OWNED_ALBUMS",
            "droppedneedle_catalog::discover::ownership::sql::GROUP_COPIES",
            "droppedneedle_catalog::collections::sql::RELEASE_PAGE",
        ],
        "an album is marked held by the server, and placed for the person by its copies' \
         places (`ownership::held_albums`)",
    ),
    (
        &[
            "droppedneedle_catalog::local::sql::LOCAL_ALBUM",
            "droppedneedle_catalog::local::sql::LOCAL_ALBUM_TRACKS",
            "droppedneedle_catalog::local::sql::LOCAL_ARTIST",
            "droppedneedle_catalog::local::sql::LOCAL_ARTIST_ALBUMS",
            "droppedneedle_catalog::local::sql::ARTIST_APPEARS",
        ],
        "the catalog pages mark what the server holds (`in_library`) and place it for the \
         reader (`album_places_by_mbid`)",
    ),
    (
        &[
            "droppedneedle_catalog::local::sql::IDENTIFIED_ALBUMS",
            "droppedneedle_catalog::local::sql::IDENTIFIED_ALBUMS_SINCE",
            "droppedneedle_catalog::local::sql::IDENTIFIED_ARTISTS",
            "droppedneedle_catalog::local::sql::IDENTIFIED_ARTISTS_SINCE",
        ],
        "the precache warms the server's pages for no person",
    ),
    (
        &[
            "droppedneedle_catalog::local::sql::OWNED_ISRCS",
            "droppedneedle_catalog::local::sql::OWNED_RECORDINGS",
        ],
        "Spotify sync's check of what the server holds decides downloads",
    ),
    (
        &["droppedneedle_catalog::concerts::sql::LIBRARY_ARTISTS"],
        "the events sweep checks every library artist once for the server; each person's feed \
         keeps their own library (`WHOLE_FEED`)",
    ),
    (
        &["droppedneedle_catalog::local::rules::sql::SMART_PLAYLIST_SEEDED_COUNT"],
        "the summary's complement fast path runs only where the view narrows nothing",
    ),
    (
        &["droppedneedle_catalog::discover::page::sql::ALL_OWNERS"],
        "server-wide owner list cached per catalog revision in CatalogMemo and filtered per \
         person's LibraryView in discover/page/library.rs",
    ),
    (
        &["droppedneedle_catalog::search::"],
        "search lists every hit the server holds, ranked as before, and marks where each stands \
         (`search/places.rs`)",
    ),
];

/// Every registered statement that reads a table in [`VIEW_TABLES`] keeps
/// the reader's view: its text applies the rule (`:view_user`), it is the
/// `Everything` combination of a family that takes the view, or it is
/// listed in [`NO_VIEW`]. Then each statement that
/// keeps one person's albums runs over a library with one album they see
/// and one they do not, and must name nothing of the other.
#[test]
fn every_library_read_keeps_the_readers_view() {
    let table = Regex::new(&format!(r"\b(?:{})\b", VIEW_TABLES.join("|"))).unwrap();
    let mut used: BTreeMap<&str, bool> = NO_VIEW
        .iter()
        .flat_map(|(entries, _)| entries.iter().map(|entry| (*entry, false)))
        .collect();
    let mut kept = Vec::new();
    let mut wrong = std::collections::BTreeSet::new();
    for (_, list) in REGISTRIES {
        for file in list() {
            if !matches!(file.schema, Schema::App) {
                continue;
            }
            for declared in file.declared {
                let made = match declared {
                    Declared::Statement(one) => {
                        vec![(one.name().to_owned(), String::new(), one.text().to_owned())]
                    }
                    Declared::Family(family) => family
                        .combinations()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|(choices, text)| (family.name().to_owned(), choices, text))
                        .collect(),
                    Declared::Fragment(_) | Declared::Row(_) => continue,
                };
                for (name, choices, text) in made {
                    if !table.is_match(&text) {
                        continue;
                    }
                    if text.contains(":view_user") || text.contains(NOBODYS) {
                        kept.push((name, choices, text));
                        continue;
                    }
                    if label_items(&choices).contains(&"Everything") {
                        continue;
                    }
                    let listed = used
                        .iter_mut()
                        .filter(|(entry, _)| {
                            name == **entry
                                || ((entry.ends_with("::") || entry.ends_with('_'))
                                    && name.starts_with(**entry))
                        })
                        .map(|(_, seen)| *seen = true)
                        .count();
                    if listed == 0 {
                        wrong.insert(name);
                    }
                }
            }
        }
    }
    for (entry, seen) in &used {
        assert!(
            *seen,
            "{entry}: listed, but no statement it names reads the library"
        );
    }
    assert!(
        wrong.is_empty(),
        "statements that read the library without the reader's view:\n{}",
        wrong.into_iter().collect::<Vec<_>>().join("\n")
    );
    sentinel_sees_only_its_album(&kept);
}

/// Reads whose rows come from a person's plays, ratings, follows, taste,
/// picks, Discover and event feeds, recording ids or search keys, which the sentinel
/// does not seed: each still keeps only its album whenever it answers.
const QUIET: &[&str] = &[
    "::A_YEAR_AGO",
    "::DECADE",
    "::DEEP_CUTS",
    "::FIVE_STARS",
    "::FOLLOWED_ARTISTS",
    "::FORGOTTEN_FAVOURITES",
    "::LONG_ONES",
    "::ON_REPEAT",
    "::SMART_RATING_SUMMARY",
    "::RELEASE_PAGE",
    "::WHOLE_FEED",
    "::APP_LIST_SET_TRACKS",
    "::GAP_ARTISTS",
    "::GAP_HELD",
    "::PAST_WEEKS_FOUND",
    "::PAST_WEEKS_PAGE",
    "::PAST_WEEKS_RECORD",
    "::POOL_ALBUMS_OWNED",
    "::SET_PICKS",
    "::SHELF_NEVER_PLAYED",
    "::SHELF_PLAYED",
    "::LATER_PAGE",
    "::SEED_LATER",
    "::MIX_ARTIST_TRACKS",
    "::NEW_RELEASE_ARTISTS",
    "::PLAYER_ALBUMS_PLAYED",
    "::PLAYER_HISTORY_ALBUMS",
    "::PLAYER_TRACKS_PLAYED",
    "::PLAYER_KEYED_TRACKS_PLAYED",
    "::PLAYER_TRACKS_OF_RECORDINGS",
    "::VIEW_TRACKS_FROM",
];

/// Where each bind `?` or `?N` of `text` sits, outside quoted literals,
/// with its number.
fn bind_offsets(text: &str) -> Vec<(usize, Option<usize>)> {
    let mut quoted = false;
    text.char_indices()
        .filter_map(|(at, c)| match c {
            '\'' => {
                quoted = !quoted;
                None
            }
            '?' if !quoted => {
                let digits: String = text[at + 1..]
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect();
                Some((at, digits.parse().ok()))
            }
            _ => None,
        })
        .collect()
}

/// The items of a family combination's label, `(A, B)`, `(A,)` or `A`.
fn label_items(label: &str) -> Vec<&str> {
    label
        .trim_start_matches('(')
        .trim_end_matches(')')
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .collect()
}

/// Which albums a statement keeps, from the view choice in its label: the
/// rule, and whether a whole library and an own one each pick it. A plain
/// statement (no label) keeps the person's albums.
fn label_keeps(label: &str) -> Option<(&'static str, bool, bool)> {
    let kept = label_items(label)
        .into_iter()
        .filter_map(|item| match item {
            "Mine" | "Walk" => Some(("Mine", true, true)),
            "Members" | "MembersOfYears" | "PlayerMembers" | "LessRestAlbums" | "WalkOwn"
            | "WalkOwnIn" => Some(("Mine", true, false)),
            "LessRemoved" | "WalkWhole" | "WalkWholeNotIn" => Some(("Mine", false, true)),
            "NotMine" | "Rest" | "RestAlbums" => Some(("NotMine", true, true)),
            "LessMembers" | "NotMineOwn" | "RestOwn" => Some(("NotMine", true, false)),
            "Removed" | "RemovedOfYears" | "NotMineWhole" => Some(("NotMine", false, true)),
            "Nobody" => Some(("Nobody", false, false)),
            _ => None,
        })
        .collect::<Vec<_>>();
    match kept.as_slice() {
        [] if label.is_empty() => Some(("Mine", true, true)),
        [one] => Some(*one),
        _ => None,
    }
}

/// Run each statement of `kept` for every view it serves, over a library
/// of ruby and three jade albums, with each person's rows set so the view
/// keeps ruby alone. Each run binds ruby to every search and key, the
/// other parameters empty or a page wide. No row may name a jade album,
/// artist or genre, or count past ruby's two artists, and each family
/// answers a row somewhere.
fn sentinel_sees_only_its_album(kept: &[(String, String, String)]) {
    let dir = ScratchDir::new("view-sentinel");
    let path = dir.join("app.db");
    crate::common::migrated_db(&path);
    let db = Connection::open(&path).expect("template copy opens");
    let album = |id: &str| {
        format!(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
             updated_at) VALUES ('{id}-artist', '{id}-artist', '{id}-artist', 'person', 1, 1), \
             ('{id}-guest', '{id}-guest', '{id}-guest', 'person', 1, 1); \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_name, album_artist_name_folded, album_artist_id, year, \
             grouping_source, created_at, updated_at) VALUES ('{id}', 'r1', '{id}', '{id}', \
             '{id}', '{id}-artist', '{id}-artist', '{id}-artist', 1994, 'automatic', 1, 1); \
             INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) \
             VALUES ('{id}', 0, '{id}-artist', 'main'); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             artist_name, artist_name_folded, album_title, album_title_folded, \
             album_artist_name, album_artist_name_folded, disc_number, track_number, year, \
             duration_seconds, file_format, availability, ingest_source, imported_at, \
             membership_source) VALUES ('{id}-t', '{id}', 'r1', '/m/{id}', '{id}', 'h-{id}', 1, \
             1, 's', '{id} song', '{id} song', '{id}-artist', '{id}-artist', '{id}', '{id}', \
             '{id}-artist', '{id}-artist', 1, 1, 1994, 1.0, 'flac', 'indexed', 'scan', 1, \
             'automatic'); \
             INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
             VALUES ('{id}-t', 0, '{id}-artist', 'main'), ('{id}-t', 1, '{id}-guest', 'guest'); \
             INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, decision_source, selected_at) \
             VALUES ('{id}', 'musicbrainz', '{id}-group', 'automatic', 1); \
             INSERT INTO local_artist_external_identities (local_artist_id, provider, \
             provider_artist_id, decision_source, selected_at) \
             VALUES ('{id}-artist', 'musicbrainz', '{id}-artist-mbid', 'automatic', 1); \
             INSERT INTO local_track_genres (local_track_id, position, name, folded_name, source) \
             VALUES ('{id}-t', 0, '{id} genre', '{id} genre', 'local'), \
             ('{id}-t', 1, 'common genre', 'common genre', 'local');"
        )
    };
    db.execute_batch(&format!(
        "{}{}{}{} INSERT INTO auth_users (id, display_name, role, created_at, library_mode) \
         VALUES ('own', 'O', 'user', 1, 'own'), ('whole', 'W', 'user', 1, 'whole'); \
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) VALUES \
         ('own', 'album', 'ruby', 1), ('own', 'album', 'jade', 2), \
         ('own', 'track', 'ruby-t', 1), ('own', 'track', 'jade-t', 2), \
         ('own', 'artist', 'ruby-artist', 1), ('own', 'artist', 'jade-artist', 2), \
         ('whole', 'album', 'ruby', 1), ('whole', 'album', 'jade', 2), \
         ('whole', 'track', 'ruby-t', 1), ('whole', 'track', 'jade-t', 2), \
         ('whole', 'artist', 'ruby-artist', 1), ('whole', 'artist', 'jade-artist', 2);",
        album("ruby"),
        album("jade"),
        album("jade2"),
        album("jade3"),
    ))
    .expect("the library seeds");
    let rows = |user: &str, state: &str, albums: &[&str]| {
        albums
            .iter()
            .map(|album| {
                format!(
                    "INSERT INTO library_user_albums (user_id, local_album_id, state, \
                     changed_at) VALUES ('{user}', '{album}', '{state}', 1);"
                )
            })
            .collect::<String>()
    };
    let jades = ["jade", "jade2", "jade3"];
    // Who reads, whether their library is whole, the rule, and the rows
    // that make it keep ruby alone.
    let views = [
        ("own", false, "Mine", rows("own", "added", &["ruby"])),
        ("own", false, "NotMine", rows("own", "added", &jades)),
        ("whole", true, "Mine", rows("whole", "removed", &jades)),
        (
            "whole",
            true,
            "NotMine",
            rows("whole", "removed", &["ruby"]),
        ),
        (
            "own",
            false,
            "Nobody",
            rows("own", "added", &jades) + &rows("whole", "removed", &["ruby"]),
        ),
    ];
    let limit = Regex::new(r"\b(LIMIT|OFFSET)$").unwrap();
    let counted = Regex::new(r"count|total").unwrap();
    let mut answered: BTreeMap<&str, bool> = BTreeMap::new();
    let mut wrong = Vec::new();
    let (shown, hidden) = ("ruby", "jade");
    for (user, whole, view_rule, seed) in &views {
        db.execute_batch(&format!("SAVEPOINT view; {seed}"))
            .expect("the rows seed");
        for (name, choices, text) in kept {
            if !text.starts_with("SELECT") && !text.starts_with("WITH") {
                continue;
            }
            let Some((rule, for_own, for_whole)) = label_keeps(choices) else {
                wrong.push(format!("{name} {choices}: no one view choice in its label"));
                continue;
            };
            if *view_rule != rule
                || (rule != "Nobody" && if *whole { !for_whole } else { !for_own })
            {
                continue;
            }
            let mut statement = db.prepare(text).expect("a registered statement prepares");
            // Each `?` is the next number past every one before it; a name
            // keeps the number it first took. The families read for one
            // artist or one decade read the shown one.
            let text_of = |value: &str| Some(rusqlite::types::Value::Text(value.to_owned()));
            let keyed = |nth: usize| match name.rsplit("::").next() {
                // The reads outside the library lists, by their ids.
                Some("GENRE_ALBUMS" | "GENRE_ARTISTS" | "ARTISTS_FOR_GENRES") if nth == 0 => {
                    text_of("common genre")
                }
                Some("ANNIVERSARY_ALBUMS") if nth == 0 => {
                    Some(rusqlite::types::Value::Integer(1994))
                }
                Some("RADIO_TRACKS_OF_ALBUMS") if nth == 0 => text_of(&format!("{shown}-group")),
                Some("RADIO_TRACKS_BY_IDS") if nth == 0 => text_of(&format!("{shown}-t")),
                Some("OWNED_ARTISTS" | "RADIO_TRACKS_BY_ARTISTS") if nth < 2 => {
                    text_of(&format!("{shown}-artist-mbid"))
                }
                Some("ARTIST_SONGS") => text_of(&format!("{shown}-artist-mbid")),
                Some("PLAYER_TITLE_TRACK_PAGE" | "PLAYER_KEYED_TRACKS_UNPLAYED") if nth == 0 => {
                    text_of(&format!("{shown} song"))
                }
                Some("PLAYER_DRAWN_TRACKS") => text_of("[1,2,3,4]"),
                Some("POOL_OWNED_AMONG") => {
                    text_of(&format!(r#"["{shown}-group","{hidden}-group"]"#))
                }
                Some("ARTISTS_BY_FOLDED_NAME") => text_of(&format!(
                    r#"["{shown}-artist","{shown}-guest","{hidden}-artist","{hidden}-guest"]"#
                )),
                Some("MIX_TRACKS_BY_ID" | "TRACK_DISPLAYS" | "SOUND_TRACKS_BY_IDS") if nth == 0 => {
                    text_of(&format!(r#"["{shown}-t","{hidden}-t"]"#))
                }
                Some("APP_LIST_ALBUM_TRACKS" | "SOUND_ALBUMS_BY_IDS") => {
                    text_of(&format!(r#"["{shown}","{hidden}"]"#))
                }
                Some("LED_ALBUM_PAGE" | "ARTIST_ALBUM_COUNTS" | "ARTIST_CREDIT_COUNTS") => {
                    Some(rusqlite::types::Value::Text(format!("{shown}-artist")))
                }
                Some("APPEARANCE_PAGE") => {
                    Some(rusqlite::types::Value::Text(format!("{shown}-guest")))
                }
                Some("VIEW_DECADE_COVER" | "VIEW_RANDOM_YEAR_TRACKS") => {
                    Some(rusqlite::types::Value::Integer(1990 + 10 * nth as i64))
                }
                Some("VIEW_GENRE_SEEDED_TRACK_PAGE" | "VIEW_GENRE_TRACK_WALK") if nth == 0 => {
                    Some(rusqlite::types::Value::Text("common genre".to_owned()))
                }
                Some("VIEW_ALBUM_FORMAT_PAGE" | "VIEW_TRACK_FORMAT_PAGE") if nth == 0 => {
                    let val = if text.contains("!= ?") {
                        "opus"
                    } else if text.contains("= 0") {
                        ",opus,"
                    } else if text.contains("instr(") {
                        ",flac,"
                    } else {
                        "flac"
                    };
                    Some(rusqlite::types::Value::Text(val.to_owned()))
                }
                Some("VIEW_ALBUM_MISSING_PAGE" | "VIEW_ALBUM_MISSING_COUNT") if nth == 0 => Some(
                    rusqlite::types::Value::Text(format!(r#"["{shown}","{hidden}"]"#)),
                ),
                Some("VIEW_ALBUM_Q_PAGE") if nth < 2 => {
                    Some(rusqlite::types::Value::Text("%".to_owned()))
                }
                Some("VIEW_ARTIST_MIN_TRACKS_PAGE") => Some(rusqlite::types::Value::Integer(0)),
                Some(
                    "VIEW_FAVORITE_COUNTS"
                    | "VIEW_FAVORITE_COUNTS_SMALL"
                    | "VIEW_FAVORITE_ALBUM_PAGE"
                    | "VIEW_FAVORITE_ALBUM_COUNT"
                    | "VIEW_FAVORITE_TRACK_PAGE"
                    | "VIEW_FAVORITE_TRACK_COUNT"
                    | "VIEW_FAVORITE_ARTIST_PAGE"
                    | "VIEW_FAVORITE_ARTIST_TOTALS",
                ) if nth == 0
                    || name.ends_with("::VIEW_FAVORITE_COUNTS")
                    || name.ends_with("::VIEW_FAVORITE_COUNTS_SMALL") =>
                {
                    Some(rusqlite::types::Value::Text((*user).to_owned()))
                }
                _ => None,
            };
            let mut at = 0;
            let mut bound = std::collections::HashSet::new();
            for (nth, (offset, number)) in bind_offsets(text).into_iter().enumerate() {
                if let Some(number) = number {
                    // A numbered bind takes its own place once.
                    at = number;
                    if !bound.insert(number) {
                        continue;
                    }
                } else {
                    at += 1;
                }
                while statement
                    .parameter_name(at)
                    .is_some_and(|named| named.starts_with(':'))
                {
                    at += 1;
                }
                let before = text[..offset].trim_end();
                let value = if limit.is_match(before) {
                    rusqlite::types::Value::Integer(if before.ends_with("LIMIT") {
                        1000
                    } else {
                        0
                    })
                } else if let Some(key) = keyed(nth) {
                    key
                } else if before.ends_with("MATCH") {
                    rusqlite::types::Value::Text(shown.to_owned())
                } else if before.ends_with("LIKE") {
                    rusqlite::types::Value::Text("%".to_owned())
                } else {
                    rusqlite::types::Value::Null
                };
                statement.raw_bind_parameter(at, value).expect("binds");
            }
            for (named, value) in [
                (
                    ":view_user",
                    rusqlite::types::Value::Text((*user).to_owned()),
                ),
                (
                    ":view_whole",
                    rusqlite::types::Value::Integer(i64::from(*whole)),
                ),
                (":view_open", rusqlite::types::Value::Integer(1)),
            ] {
                if let Some(at) = statement.parameter_index(named).expect("names read") {
                    statement.raw_bind_parameter(at, value).expect("binds");
                }
            }
            let columns: Vec<String> = statement.column_names().map(str::to_lowercase).collect();
            let mut rows = statement.raw_query();
            let found = answered.entry(name).or_default();
            while let Some(row) = rows
                .next()
                .unwrap_or_else(|error| panic!("{name} {choices}: {error}"))
            {
                *found = true;
                for (column, title) in columns.iter().enumerate() {
                    match row.get_ref(column) {
                        Ok(rusqlite::types::ValueRef::Text(value))
                            if String::from_utf8_lossy(value).contains(hidden) =>
                        {
                            wrong.push(format!(
                                "{name} {choices} for {user} ({view_rule}): answers {}",
                                String::from_utf8_lossy(value)
                            ));
                        }
                        Ok(rusqlite::types::ValueRef::Integer(value))
                            if value > 2 && counted.is_match(title) =>
                        {
                            wrong.push(format!(
                                "{name} {choices} for {user} ({view_rule}): {title} is {value}"
                            ));
                        }
                        _ => {}
                    }
                }
            }
        }
        db.execute_batch("ROLLBACK TO view; RELEASE view")
            .expect("the rows go");
    }
    wrong.dedup();
    assert!(
        wrong.is_empty(),
        "rows from outside the view:\n{}",
        wrong.join("\n")
    );
    let silent: Vec<&str> = answered
        .into_iter()
        .filter(|(name, found)| {
            !found
                && (!name.contains("SEEDED") || name.ends_with("::VIEW_GENRE_SEEDED_TRACK_PAGE"))
                && !QUIET.iter().any(|quiet| name.ends_with(quiet))
        })
        .map(|(name, _)| name)
        .collect();
    assert!(
        silent.is_empty(),
        "families that answered nothing for their one album:\n{}",
        silent.join("\n")
    );

    // All read-rule macro variants (`view_sees_row!`, `view_own_sees_album!`,
    // `view_own_in_album!`, `view_whole_sees_album!`, `view_whole_not_in_album!`)
    // must agree with `view_sees_album!` across every holding state x mode x open
    // a view binds (a whole library's asks are always open), and a whole
    // library hides exactly its `removed` rows, as its head counts them.
    db.execute_batch(
        "SAVEPOINT rule_grid;
         INSERT INTO auth_users (id, display_name, created_at) VALUES
             ('grid-added', 'G', 1), ('grid-asked', 'G', 1),
             ('grid-removed', 'G', 1), ('grid-none', 'G', 1);
         INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) VALUES
             ('grid-added', 'ruby', 'added', 1),
             ('grid-asked', 'ruby', 'asked', 1),
             ('grid-removed', 'ruby', 'removed', 1);",
    )
    .expect("grid seed");
    let grid_sql = concat!(
        "SELECT (",
        droppedneedle_library::view_sees_album!("a", "id"),
        ") AS by_album, (",
        droppedneedle_library::view_sees_row!("vm"),
        ") AS by_row, (",
        droppedneedle_library::view_own_sees_album!("a", "id"),
        ") AS own_exists, (",
        droppedneedle_library::view_own_in_album!("a", "id"),
        ") AS own_in, (",
        droppedneedle_library::view_whole_sees_album!("a", "id"),
        ") AS whole_exists, (",
        droppedneedle_library::view_whole_not_in_album!("a", "id"),
        ") AS whole_not_in \
         FROM local_albums a \
         LEFT JOIN library_user_albums vm \
           ON vm.user_id = :view_user AND vm.local_album_id = a.id \
         WHERE a.id = 'ruby'"
    );
    let mut grid_stmt = db.prepare(grid_sql).expect("grid prepares");
    for user in ["grid-added", "grid-asked", "grid-removed", "grid-none"] {
        for whole in [0_i64, 1] {
            for open in [whole, 1] {
                let (by_album, by_row, own_ex, own_in, whole_ex, whole_ni): (
                    bool,
                    bool,
                    bool,
                    bool,
                    bool,
                    bool,
                ) = grid_stmt
                    .query_row(
                        rusqlite::named_params! {
                            ":view_user": user,
                            ":view_whole": whole,
                            ":view_open": open,
                        },
                        |row| {
                            Ok((
                                row.get(0)?,
                                row.get(1)?,
                                row.get(2)?,
                                row.get(3)?,
                                row.get(4)?,
                                row.get(5)?,
                            ))
                        },
                    )
                    .expect("grid row");
                assert_eq!(
                    by_album, by_row,
                    "view_sees_album! vs view_sees_row! disagree for {user} whole={whole} open={open}"
                );
                if whole == 0 {
                    assert_eq!(
                        by_album, own_ex,
                        "view_own_sees_album! disagrees for {user} open={open}"
                    );
                    assert_eq!(
                        by_album, own_in,
                        "view_own_in_album! disagrees for {user} open={open}"
                    );
                } else {
                    assert_eq!(
                        by_album,
                        user != "grid-removed",
                        "a whole library hides only what it removed ({user})"
                    );
                    assert_eq!(
                        by_album, whole_ex,
                        "view_whole_sees_album! disagrees for {user} open={open}"
                    );
                    assert_eq!(
                        by_album, whole_ni,
                        "view_whole_not_in_album! disagrees for {user} open={open}"
                    );
                }
            }
        }
    }
    drop(grid_stmt);
    db.execute_batch("ROLLBACK TO rule_grid; RELEASE rule_grid")
        .expect("grid rollback");
}

/// 0239 adds nullable `sample_rate`, `bit_depth`, and `bit_rate` columns to
/// `acquire_held_files`: pre-migration rows survive with NULL specs and new
/// inserts store integer audio properties.
#[test]
fn held_audio_specs_upgrade_preserves_existing_rows() {
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 239)
        .expect("migration 0239 must be registered");
    let connection = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1);
             INSERT INTO acquire_held_entries (id, user_id, origin, group_key, state, created_at, expires_at)
             VALUES (1, 'u1', 'download', 'album:rg-1', 'held', 100, 200);
             INSERT INTO acquire_held_files (id, entry_id, root, path, original_name, file_format, source, reason, state, created_at)
             VALUES (10, 1, 'held', '10.flac', '01.flac', 'flac', 'soulseek', 'weak_match', 'held', 100);",
        )
        .unwrap();

    let connection = migrate(connection, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 239);

    let pre: (Option<String>, Option<i64>, Option<i64>, Option<i64>) = connection
        .query_row(
            "SELECT file_format, sample_rate, bit_depth, bit_rate FROM acquire_held_files WHERE id = 10",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        pre,
        (Some("flac".to_owned()), None, None, None),
        "pre-0239 held row survives with NULL audio specs"
    );

    connection
        .execute(
            "INSERT INTO acquire_held_files (id, entry_id, root, path, original_name, file_format, source, reason, state, created_at, sample_rate, bit_depth, bit_rate)
             VALUES (11, 1, 'held', '11.flac', '02.flac', 'flac', 'soulseek', 'weak_match', 'held', 101, 48000, 24, 1520)",
            [],
        )
        .unwrap();
    let post: (Option<i64>, Option<i64>, Option<i64>) = connection
        .query_row(
            "SELECT sample_rate, bit_depth, bit_rate FROM acquire_held_files WHERE id = 11",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(post, (Some(48_000), Some(24), Some(1520)));
}

/// 0240 adds `app_notification_targets` and `app_notification_outbox` with
/// schema-level SSRF, scope, topic, and error-pairing CHECKs plus CASCADE
/// deletes from `auth_users` and `app_notification_targets`.
#[test]
fn notifications_upgrade_and_checks() {
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 240)
        .expect("migration 0240 must be registered");
    let connection = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 239);
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1);",
        )
        .unwrap();

    let connection = migrate(connection, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 240);
    let fresh = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..=at], None),
    )
    .unwrap();
    assert_eq!(schema_rows(&connection), schema_rows(&fresh));

    // Valid user ntfy target + outbox row.
    connection
        .execute(
            "INSERT INTO app_notification_targets
             (id, scope, user_id, name, kind, ntfy_topic, events_mask, enabled, created_at, updated_at)
             VALUES ('t-u-ntfy', 'user', 'u1', '', 'ntfy', 'alex_music-9f2a', 15, 1, 100, 100)",
            [],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO app_notification_outbox (target_id, event_kind, dedupe_key, payload_json, created_at)
             VALUES ('t-u-ntfy', 'request_ready', 'k1', '{}', 100)",
            [],
        )
        .unwrap();

    // Valid admin webhook target with allow_lan=1 and sealed secret.
    connection
        .execute(
            "INSERT INTO app_notification_targets
             (id, scope, user_id, name, kind, url_sealed, url_display, secret_sealed, allow_lan, events_mask, enabled, created_at, updated_at)
             VALUES ('t-a-wh', 'admin', NULL, 'Home', 'webhook', 'enc:url', 'http://ha.local/...', 'enc:sec', 1, 96, 1, 100, 100)",
            [],
        )
        .unwrap();

    // Schema-level SSRF & integrity CHECK rejections.
    for (label, sql) in [
        (
            "user webhook forbidden",
            "INSERT INTO app_notification_targets
             (id, scope, user_id, kind, url_sealed, events_mask, created_at, updated_at)
             VALUES ('bad-1', 'user', 'u1', 'webhook', 'enc:u', 1, 1, 1)",
        ),
        (
            "user allow_lan forbidden",
            "INSERT INTO app_notification_targets
             (id, scope, user_id, kind, ntfy_topic, allow_lan, events_mask, created_at, updated_at)
             VALUES ('bad-2', 'user', 'u1', 'ntfy', 'good', 1, 1, 1, 1)",
        ),
        (
            "bad ntfy_topic characters",
            "INSERT INTO app_notification_targets
             (id, scope, user_id, kind, ntfy_topic, events_mask, created_at, updated_at)
             VALUES ('bad-3', 'user', 'u1', 'ntfy', '../admin', 1, 1, 1)",
        ),
        (
            "cross-scope events_mask for user",
            "INSERT INTO app_notification_targets
             (id, scope, user_id, kind, url_sealed, events_mask, created_at, updated_at)
             VALUES ('bad-4', 'user', 'u1', 'discord', 'enc:d', 32, 1, 1)",
        ),
        (
            "cross-scope events_mask for admin",
            "INSERT INTO app_notification_targets
             (id, scope, user_id, kind, url_sealed, events_mask, created_at, updated_at)
             VALUES ('bad-5', 'admin', NULL, 'discord', 'enc:d', 1, 1, 1)",
        ),
        (
            "unpaired last_error_code without last_error_at",
            "INSERT INTO app_notification_targets
             (id, scope, user_id, kind, url_sealed, events_mask, last_error_code, created_at, updated_at)
             VALUES ('bad-6', 'admin', NULL, 'discord', 'enc:d', 32, 'unreachable', 1, 1)",
        ),
        (
            "discord with allow_lan=1",
            "INSERT INTO app_notification_targets
             (id, scope, user_id, kind, url_sealed, allow_lan, events_mask, created_at, updated_at)
             VALUES ('bad-7', 'admin', NULL, 'discord', 'enc:d', 1, 32, 1, 1)",
        ),
        (
            "discord with secret_sealed",
            "INSERT INTO app_notification_targets
             (id, scope, user_id, kind, url_sealed, secret_sealed, events_mask, created_at, updated_at)
             VALUES ('bad-8', 'admin', NULL, 'discord', 'enc:d', 'enc:s', 32, 1, 1)",
        ),
    ] {
        assert!(
            connection.execute(sql, []).is_err(),
            "{label} must be rejected by CHECK constraint"
        );
    }

    // Deleting auth_users cascades targets and outbox rows.
    connection
        .execute("DELETE FROM auth_users WHERE id = 'u1'", [])
        .unwrap();
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM app_notification_targets WHERE user_id = 'u1'"
        ),
        0
    );
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM app_notification_outbox WHERE target_id = 't-u-ntfy'"
        ),
        0
    );
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM app_notification_targets WHERE id = 't-a-wh'"
        ),
        1
    );
}

/// 0241 rebuilds `acquire_held_files` to accept `'tags_unsupported'` in its
/// `reason` CHECK while preserving every existing column (including audio
/// specs from 0239), both indexes, and both activity-revision triggers.
#[test]
fn held_tags_unsupported_upgrade_preserves_rows_and_accepts_reason() {
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 241)
        .expect("migration 0241 must be registered");
    let connection = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 240);

    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1);
             INSERT INTO acquire_held_entries (id, user_id, origin, group_key, state, created_at, expires_at)
             VALUES (1, 'u1', 'upload', 'upload:1', 'held', 100, 200),
                    (2, NULL, 'import_folder', 'import:2', 'held', 100, NULL);
             INSERT INTO acquire_held_files (
                 id, entry_id, root, path, original_name, file_format, source, reason,
                 reason_detail, state, created_at, file_size, file_modified_at,
                 sample_rate, bit_depth, bit_rate
             ) VALUES (
                 10, 1, 'drop', 'a/01.flac', '01.flac', 'flac', 'upload', 'weak_match',
                 'old detail', 'held', 100, 12345, 999, 48000, 24, 1520
             );",
        )
        .unwrap();

    // Before 0241, 'tags_unsupported' is refused by the CHECK constraint.
    assert!(
        connection
            .execute(
                "INSERT INTO acquire_held_files (id, entry_id, root, path, original_name, source, reason, state, created_at)
                 VALUES (11, 1, 'drop', 'a/02.mp3', '02.mp3', 'upload', 'tags_unsupported', 'held', 101)",
                [],
            )
            .is_err(),
        "pre-0241 schema must reject tags_unsupported"
    );

    let connection = migrate(connection, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 241);
    let fresh = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..=at], None),
    )
    .unwrap();
    assert_eq!(schema_rows(&connection), schema_rows(&fresh));

    // Pre-0241 row survives with all columns, including file stats and 0239 audio specs.
    type Pre0241Row = (
        String,
        String,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
    );
    let pre: Pre0241Row = connection
        .query_row(
            "SELECT root, reason, file_size, file_modified_at, sample_rate, bit_depth, bit_rate
                 FROM acquire_held_files WHERE id = 10",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(
        pre,
        (
            "drop".to_owned(),
            "weak_match".to_owned(),
            Some(12_345),
            Some(999),
            Some(48_000),
            Some(24),
            Some(1520),
        ),
        "pre-0241 held row keeps all columns including audio specs"
    );

    // Post-0241 accepts 'tags_unsupported' for both user-owned and NULL-user import-folder entries,
    // and both activity revision triggers fire cleanly.
    let global_before = scalar(
        &connection,
        "SELECT revision FROM download_activity_global_revision WHERE singleton = 1",
    );
    let user_before = scalar(
        &connection,
        "SELECT revision FROM download_activity_user_revisions WHERE user_id = 'u1'",
    );
    connection
        .execute_batch(
            "INSERT INTO acquire_held_files (id, entry_id, root, path, original_name, source, reason, reason_detail, state, created_at)
             VALUES (11, 1, 'drop', 'a/02.mp3', '02.mp3', 'upload', 'tags_unsupported', 'compressed frame', 'held', 101),
                    (12, 2, 'import', 'b/03.mp3', '03.mp3', 'import_folder', 'tags_unsupported', 'compressed frame', 'held', 102);
             UPDATE acquire_held_files SET state = 'discarded' WHERE id = 11;",
        )
        .unwrap();
    assert_eq!(
        scalar(
            &connection,
            "SELECT revision FROM download_activity_global_revision WHERE singleton = 1"
        ),
        global_before + 3,
        "held file insert and state triggers bump global revision"
    );
    assert_eq!(
        scalar(
            &connection,
            "SELECT revision FROM download_activity_user_revisions WHERE user_id = 'u1'"
        ),
        user_before + 2,
        "held file triggers bump user revision only when entry user_id IS NOT NULL"
    );
}

/// 0242 adds the partial index `idx_catalog_playlist_tracks_missing_album`
/// on `catalog_playlist_tracks(playlist_id, position)` for unlinked entries
/// that already carry an album id, preserving existing playlist entries.
#[test]
fn playlist_missing_album_index_upgrade_creates_partial_index() {
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 242)
        .expect("migration 0242 must be registered");
    let connection = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 241);
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM sqlite_master \
             WHERE type = 'index' AND name = 'idx_catalog_playlist_tracks_missing_album'"
        ),
        0,
        "pre-0242 schema must not have idx_catalog_playlist_tracks_missing_album"
    );

    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1);
             INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id)
             VALUES ('pl1', 'Synced', 1, 1, 'u1');
             INSERT INTO catalog_playlist_tracks
             (id, playlist_id, position, track_name, artist_name, album_name, album_id,
              source_type, created_at)
             VALUES
             ('e1', 'pl1', 0, 'Missing On Held', 'Artist', 'Album', '5907a1b0-0000-4000-8000-0000000d0001', '', 1),
             ('e2', 'pl1', 1, 'No Album Yet', 'Artist', 'Album', NULL, '', 1),
             ('e3', 'pl1', 2, 'Playable Source', 'Artist', 'Album', '5907a1b0-0000-4000-8000-0000000d0001', 'local', 1);",
        )
        .unwrap();

    let connection = migrate(connection, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 242);
    let fresh = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..=at], None),
    )
    .unwrap();
    assert_eq!(schema_rows(&connection), schema_rows(&fresh));

    let index_sql = texts(
        &connection,
        "SELECT sql FROM sqlite_master \
         WHERE type = 'index' AND name = 'idx_catalog_playlist_tracks_missing_album'",
        [],
    );
    assert_eq!(index_sql.len(), 1, "index must exist after 0242");
    assert!(
        index_sql[0].contains("library_file_id IS NULL")
            && index_sql[0].contains("source_type = ''")
            && index_sql[0].contains("album_id IS NOT NULL"),
        "unexpected partial index SQL: {}",
        index_sql[0]
    );
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM catalog_playlist_tracks WHERE playlist_id = 'pl1'"
        ),
        3,
        "pre-0242 playlist entries must survive"
    );
}

/// 0243 rebuilds `acquire_discovery_batches` widening `source` CHECK to allow
/// `'import'` alongside `'discover'` and `'playlist'`, preserving existing
/// rows, rowids, child items, and `idx_acquire_discovery_batches_user`.
#[test]
fn import_request_batches_upgrade_widens_source_check_and_keeps_rows() {
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 243)
        .expect("migration 0243 must be registered");
    let connection = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 242);
    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             INSERT INTO auth_users (id, display_name, role, created_at) VALUES ('u1', 'Ada', 'user', 1);
             INSERT INTO acquire_discovery_batches
                 (rowid, id, user_id, name, source_section, created_at, made_from, source, request_kind)
             VALUES
                 (11, 'b-disc', 'u1', 'Top Picks', 'top_picks', 1000, 'discover_shelf', 'discover', 'album'),
                 (19, 'b-pl', 'u1', 'Road Trip', '', 2000, NULL, 'playlist', 'track');
             INSERT INTO acquire_discovery_batch_items
                 (batch_id, item_key, release_group_mbid, album_name, artist_name, outcome, added_at)
             VALUES
                 ('b-disc', 'a0000000-0000-4000-8000-000000000001',
                  'a0000000-0000-4000-8000-000000000001', 'Harbour Lights', 'Willow Fen', 'requested', 1000);",
        )
        .unwrap();

    // Pre-0243 schema rejects 'import'.
    let pre_err = connection
        .execute(
            "INSERT INTO acquire_discovery_batches (id, user_id, name, created_at, source, request_kind) \
             VALUES ('b-imp', 'u1', 'Spotify Saved Albums', 3000, 'import', 'album')",
            [],
        )
        .unwrap_err()
        .to_string();
    assert!(
        pre_err.contains("CHECK"),
        "pre-0243 should reject 'import': {pre_err}"
    );

    let connection = migrate(connection, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    connection
        .execute_batch("PRAGMA foreign_keys = ON")
        .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 243);

    let fresh = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..=at], None),
    )
    .unwrap();
    assert_eq!(
        schema_rows(&connection),
        schema_rows(&fresh),
        "upgrade schema equals fresh schema"
    );

    assert_eq!(
        texts(
            &connection,
            "SELECT rowid || ':' || id || ':' || source || ':' || request_kind || ':' || COALESCE(made_from, 'null') \
             FROM acquire_discovery_batches ORDER BY rowid",
            []
        ),
        [
            "11:b-disc:discover:album:discover_shelf",
            "19:b-pl:playlist:track:null"
        ],
        "pre-0243 batches keep rowids and every column"
    );
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM acquire_discovery_batch_items WHERE batch_id = 'b-disc'"
        ),
        1,
        "child items survive parent table rebuild"
    );
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM sqlite_master \
             WHERE type = 'index' AND name = 'idx_acquire_discovery_batches_user'"
        ),
        1,
        "idx_acquire_discovery_batches_user is recreated"
    );

    // Post-0243 accepts 'import' and still rejects bogus source values.
    connection
        .execute(
            "INSERT INTO acquire_discovery_batches (id, user_id, name, created_at, source, request_kind) \
             VALUES ('b-imp', 'u1', 'Spotify Saved Albums', 3000, 'import', 'album')",
            [],
        )
        .unwrap();
    let bad_err = connection
        .execute(
            "INSERT INTO acquire_discovery_batches (id, user_id, name, created_at, source, request_kind) \
             VALUES ('b-bad', 'u1', 'Bad', 4000, 'manual', 'album')",
            [],
        )
        .unwrap_err()
        .to_string();
    assert!(
        bad_err.contains("CHECK"),
        "bogus source must fail CHECK: {bad_err}"
    );

    // Foreign key cascade from auth_users still cleans up batches and items.
    connection
        .execute("DELETE FROM auth_users WHERE id = 'u1'", [])
        .unwrap();
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM acquire_discovery_batches"
        ),
        0
    );
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM acquire_discovery_batch_items"
        ),
        0
    );
}

/// 0244 adds `library_sound_analyses.tags_indexed_version`, the serving/failed/
/// backfill indexes, `library_track_sound_tags` (`STRICT, WITHOUT ROWID`) with
/// its covering lookup index, `idx_media_playback_events_user_skip`,
/// `catalog_time_mixes`, `catalog_time_mix_tracks`, and
/// `user_listening_prefs.timezone`, preserving pre-existing rows and delivering
/// indexed plans with zero temp B-tree sorts.
#[test]
fn upgrade_0243_to_0244_and_explain_plans() {
    let at = MIGRATIONS
        .iter()
        .position(|migration| migration.version == 244)
        .expect("migration 0244 must be registered");
    let connection = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..at], None),
    )
    .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 243);

    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             INSERT INTO auth_users (id, display_name, role, created_at)
                 VALUES ('u1', 'Ada', 'user', 1);
             INSERT INTO user_listening_prefs (user_id, updated_at)
                 VALUES ('u1', 100);
             INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
                 VALUES ('ar1', 'Artist', 'artist', 'person', 1, 1);
             INSERT INTO local_albums
                 (id, root_id, grouping_key, title, title_folded, album_artist_id,
                  grouping_source, created_at, updated_at)
                 VALUES ('al1', 'r1', 'g1', 'Album', 'album', 'ar1', 'automatic', 1, 1);
             INSERT INTO local_tracks
                 (id, local_album_id, root_id, file_path, relative_path, path_hash,
                  file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                  album_title, album_title_folded, file_format, ingest_source, imported_at,
                  membership_source)
                 VALUES
                 ('t1', 'al1', 'r1', 'a.flac', 'a.flac', 'h1', 10, 1, 'sr1', 'Song One',
                  'song one', 'Album', 'album', 'flac', 'scan', 1, 'automatic'),
                 ('t2', 'al1', 'r1', 'b.flac', 'b.flac', 'h2', 10, 1, 'sr2', 'Song Two',
                  'song two', 'Album', 'album', 'flac', 'scan', 1, 'automatic');
             INSERT INTO library_sound_analyses
                 (local_track_id, analysis_version, stat_revision, model, outcome,
                  vector, tags, analysed_seconds, analysed_at)
                 VALUES
                 ('t1', 1, 'sr1', 'MSD_musicnn', 'analysed', zeroblob(800), zeroblob(50), 120.0, 500),
                 ('t2', 1, 'sr2', 'MSD_musicnn', 'undecodable', NULL, NULL, 0.0, 600);
             INSERT INTO media_playback_events
                 (id, user_id, local_track_id, track_name, artist_name, source, client,
                  started_at, ended_at, listened_ms, duration_ms, ended_by, came_from, counted)
                 VALUES
                 ('e1', 'u1', 't1', 'Song One', 'Artist', 'local', 'web',
                  1000, 2000, 5000, 180000, 'skipped', 'radio', 0);",
        )
        .unwrap();

    let connection = migrate(connection, &Chain::new(&MIGRATIONS[..=at], None)).unwrap();
    connection
        .execute_batch("PRAGMA foreign_keys = ON")
        .unwrap();
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 244);

    let fresh = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..=at], None),
    )
    .unwrap();
    assert_eq!(
        schema_rows(&connection),
        schema_rows(&fresh),
        "upgrade schema equals fresh schema"
    );

    // Pre-existing rows survive with expected defaults.
    assert_eq!(
        texts(
            &connection,
            "SELECT local_track_id || ':' || tags_indexed_version \
             FROM library_sound_analyses ORDER BY local_track_id",
            []
        ),
        ["t1:0", "t2:0"]
    );
    assert_eq!(
        texts(
            &connection,
            "SELECT COALESCE(timezone, 'null') FROM user_listening_prefs WHERE user_id = 'u1'",
            []
        ),
        ["null"]
    );

    // New tables are STRICT (and WITHOUT ROWID on library_track_sound_tags).
    for (table, want_without_rowid) in [
        ("library_track_sound_tags", true),
        ("catalog_time_mixes", false),
        ("catalog_time_mix_tracks", false),
    ] {
        let ddl: String = connection
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [table],
                |row| row.get(0),
            )
            .unwrap();
        assert!(ddl.contains("STRICT"), "{table} must be STRICT: {ddl}");
        if want_without_rowid {
            assert!(
                ddl.contains("WITHOUT ROWID"),
                "{table} must be WITHOUT ROWID: {ddl}"
            );
        }
    }

    // Valid inserts succeed; CHECK violations fail.
    connection
        .execute_batch(
            "INSERT INTO library_track_sound_tags
                 (local_track_id, analysis_version, tag_slug, score, stat_revision)
                 VALUES ('t1', 1, 'mellow', 180, 'sr1');
             INSERT INTO catalog_time_mixes
                 (id, user_id, slot, day, timezone, built_at, name, top_tags, track_count)
                 VALUES ('tm1', 'u1', 'morning', '2026-12-24', 'Europe/London', 1000,
                         'Morning Acoustic', '[\"acoustic\"]', 1);
             INSERT INTO catalog_time_mix_tracks
                 (mix_id, position, kind, local_track_id, title, artist_name, release_group_mbid)
                 VALUES ('tm1', 0, 'history', 't1', 'Song One', 'Artist',
                         'a0000000-0000-4000-8000-000000000001');
             UPDATE user_listening_prefs SET timezone = 'Europe/London' WHERE user_id = 'u1';",
        )
        .unwrap();

    for (label, bad_sql) in [
        (
            "bogus tag_slug",
            "INSERT INTO library_track_sound_tags \
             (local_track_id, analysis_version, tag_slug, score, stat_revision) \
             VALUES ('t1', 1, 'rock', 100, 'sr1')",
        ),
        (
            "score > 255",
            "INSERT INTO library_track_sound_tags \
             (local_track_id, analysis_version, tag_slug, score, stat_revision) \
             VALUES ('t1', 1, 'chill', 256, 'sr1')",
        ),
        (
            "bogus slot",
            "INSERT INTO catalog_time_mixes \
             (id, user_id, slot, day, timezone, built_at, name, top_tags, track_count) \
             VALUES ('tm2', 'u1', 'brunch', '2026-12-24', 'UTC', 1000, 'Bad', '[]', 0)",
        ),
        (
            "bogus time mix kind",
            "INSERT INTO catalog_time_mix_tracks \
             (mix_id, position, kind, local_track_id, title, artist_name) \
             VALUES ('tm1', 1, 'new', 't2', 'Song Two', 'Artist')",
        ),
        (
            "empty timezone",
            "UPDATE user_listening_prefs SET timezone = '' WHERE user_id = 'u1'",
        ),
    ] {
        let err = connection
            .execute(bad_sql, [])
            .expect_err(label)
            .to_string();
        assert!(err.contains("CHECK"), "{label} should fail CHECK: {err}");
    }

    // EXPLAIN QUERY PLAN assertions for all 5 new indexes.
    let plan_of = |query: &str| -> Vec<String> {
        let mut stmt = connection
            .prepare(&format!("EXPLAIN QUERY PLAN {query}"))
            .unwrap();
        let mut rows = stmt.raw_query();
        let mut out = Vec::new();
        while let Some(row) = rows.next().unwrap() {
            out.push(row.get::<_, String>(3).unwrap());
        }
        out
    };

    let serving = plan_of(
        "SELECT local_track_id FROM library_sound_analyses \
         WHERE analysis_version = 1 AND outcome = 'analysed' ORDER BY local_track_id",
    );
    assert!(
        serving
            .iter()
            .any(|line| line.contains("idx_library_sound_analyses_serving")),
        "expected idx_library_sound_analyses_serving: {serving:?}"
    );
    assert!(
        serving.iter().all(|line| !line.contains("TEMP B-TREE")),
        "serving scan must not use temp B-tree: {serving:?}"
    );

    let since_sql = droppedneedle_library::test_support::statement_files()
        .into_iter()
        .flat_map(|file| file.declared)
        .find_map(|declared| match declared {
            Declared::Statement(one)
                if one.name() == "droppedneedle_library::sound::sql::SEARCH_TRACKS_SINCE" =>
            {
                Some(one.text().to_owned())
            }
            _ => None,
        })
        .expect("SEARCH_TRACKS_SINCE registered");
    let since_plan = plan_of(&since_sql);
    assert!(
        since_plan
            .iter()
            .any(|line| line.contains("INTEGER PRIMARY KEY (rowid>?)")),
        "SEARCH_TRACKS_SINCE must seek INTEGER PRIMARY KEY (rowid>?): {since_plan:?}"
    );
    assert!(
        since_plan
            .iter()
            .all(|line| !line.contains("idx_library_sound_analyses_serving")
                && !line.contains("TEMP B-TREE")),
        "SEARCH_TRACKS_SINCE must not scan idx_library_sound_analyses_serving or sort: {since_plan:?}"
    );

    let albums_sql = droppedneedle_library::test_support::statement_files()
        .into_iter()
        .flat_map(|file| file.declared)
        .find_map(|declared| match declared {
            Declared::Statement(one)
                if one.name() == "droppedneedle_library::sound::sql::ANALYSED_ALBUM_COUNT" =>
            {
                Some(one.text().to_owned())
            }
            _ => None,
        })
        .expect("ANALYSED_ALBUM_COUNT registered");
    let albums_plan = plan_of(&albums_sql);
    assert!(
        albums_plan
            .iter()
            .any(|line| line.contains("idx_library_sound_analyses_serving")),
        "ANALYSED_ALBUM_COUNT must drive from idx_library_sound_analyses_serving: {albums_plan:?}"
    );
    assert!(
        albums_plan
            .iter()
            .all(|line| !line.contains("SCAN local_tracks") && !line.contains("SCAN t")),
        "ANALYSED_ALBUM_COUNT must not scan local_tracks: {albums_plan:?}"
    );

    let failed = plan_of(
        "SELECT local_track_id FROM library_sound_analyses \
         WHERE analysis_version = 1 AND outcome <> 'analysed' \
         ORDER BY analysed_at DESC, local_track_id LIMIT 1",
    );
    assert!(
        failed
            .iter()
            .any(|line| line.contains("idx_library_sound_analyses_failed")),
        "expected idx_library_sound_analyses_failed: {failed:?}"
    );
    assert!(
        failed.iter().all(|line| !line.contains("TEMP B-TREE")),
        "failed scan must not use temp B-tree: {failed:?}"
    );

    let tags_due = plan_of(
        "SELECT local_track_id, stat_revision, tags FROM library_sound_analyses \
         WHERE analysis_version = 1 AND outcome = 'analysed' AND tags_indexed_version < 1 \
         ORDER BY tags_indexed_version, local_track_id LIMIT 500",
    );
    assert!(
        tags_due
            .iter()
            .any(|line| line.contains("idx_library_sound_analyses_tags_due")),
        "expected idx_library_sound_analyses_tags_due: {tags_due:?}"
    );
    assert!(
        tags_due.iter().all(|line| !line.contains("TEMP B-TREE")),
        "tags_due scan must not use temp B-tree: {tags_due:?}"
    );

    let tag_lookup = plan_of(
        "SELECT local_track_id, stat_revision FROM library_track_sound_tags \
         WHERE analysis_version = 1 AND tag_slug = 'mellow'",
    );
    assert!(
        tag_lookup
            .iter()
            .any(|line| line.contains("COVERING INDEX idx_library_track_sound_tags_lookup")),
        "expected COVERING INDEX idx_library_track_sound_tags_lookup: {tag_lookup:?}"
    );

    let skip_scan = plan_of(
        "SELECT ended_at, local_track_id, ended_by, client, listened_ms, duration_ms \
         FROM media_playback_events \
         WHERE user_id = 'u1' AND ended_at >= 1000 AND local_track_id IS NOT NULL",
    );
    assert!(
        skip_scan
            .iter()
            .any(|line| line.contains("COVERING INDEX idx_media_playback_events_user_skip")),
        "expected COVERING INDEX idx_media_playback_events_user_skip: {skip_scan:?}"
    );

    // Foreign key cascades clean up tags and time mixes cleanly.
    connection
        .execute("DELETE FROM local_tracks WHERE id = 't1'", [])
        .unwrap();
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM library_track_sound_tags"),
        0
    );
    connection
        .execute("DELETE FROM auth_users WHERE id = 'u1'", [])
        .unwrap();
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM catalog_time_mixes"),
        0
    );
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM catalog_time_mix_tracks"),
        0
    );
}
