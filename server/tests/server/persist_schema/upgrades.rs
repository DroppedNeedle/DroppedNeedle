//! Migration integrity, on-disk runner stamps, table-rebuild recipe, and the
//! single sequential in-memory forward-walk harness covering every migration
//! from `0135_baseline.sql` through the latest migration.

use std::collections::BTreeMap;

use droppedneedle_kernel::db::statement::Declared;
use droppedneedle_kernel::db::{Chain, SchemaError, migrate, migrate_file};
use droppedneedle_kernel::schema::{BRIDGE_FROM, CHAIN, MIGRATIONS, latest_version};
use rusqlite::Connection;

use super::{
    SchemaRow, column_names, migrated, query_plan_lines, scalar, schema_rows, table_names,
    table_rows, texts,
};
use crate::common::ScratchDir;

/// Clone an in-memory SQLite database via the online backup API, preserving
/// its `foreign_keys` pragma setting.
fn clone_connection(source: &Connection) -> Connection {
    let mut copy = Connection::open_in_memory().unwrap();
    {
        let backup = rusqlite::backup::Backup::new(source, &mut copy).unwrap();
        backup.step(-1).unwrap();
    }
    if scalar(source, "PRAGMA foreign_keys") == 1 {
        copy.execute_batch("PRAGMA foreign_keys = ON").unwrap();
    }
    copy
}

/// Context handed to each migration upgrade verification during the single
/// sequential in-memory forward walk (`0135 -> latest`).
struct UpgradeStep<'a> {
    at: usize,
    version: i64,
    name: &'static str,
    pre: &'a Connection,
    before_schema: &'a [SchemaRow],
    after_schema: &'a [SchemaRow],
}

impl<'a> UpgradeStep<'a> {
    /// A fresh writable in-memory clone of the clean database at `version - 1`.
    fn pre_clone(&self) -> Connection {
        clone_connection(self.pre)
    }

    /// Apply only `self.version` to `connection` under production foreign-key
    /// enforcement, assert `PRAGMA user_version == self.version`, and return it.
    fn apply(&self, connection: Connection) -> Connection {
        let fk_before = scalar(&connection, "PRAGMA foreign_keys");
        if fk_before == 0 {
            connection
                .execute_batch("PRAGMA foreign_keys = ON")
                .unwrap();
        }
        let connection = migrate(connection, &Chain::new(&MIGRATIONS[..=self.at], None))
            .unwrap_or_else(|error| {
                panic!("migration {} ({}) failed: {error}", self.version, self.name)
            });
        assert_eq!(
            scalar(&connection, "PRAGMA user_version"),
            self.version,
            "migration {} ({}) stamp",
            self.version,
            self.name
        );
        if fk_before == 0 && !MIGRATIONS[self.at].no_transaction() {
            connection
                .execute_batch("PRAGMA foreign_keys = OFF")
                .unwrap();
        }
        connection
    }

    /// Apply `self.version` and verify the resulting `sqlite_master` matches
    /// the clean forward-walk schema at `self.version`.
    fn apply_and_match_schema(&self, connection: Connection) -> Connection {
        let connection = self.apply(connection);
        assert_eq!(
            schema_rows(&connection),
            self.after_schema,
            "migration {} ({}): upgraded schema must equal fresh schema",
            self.version,
            self.name
        );
        connection
    }

    /// Assert that upgrading `connection` left `sqlite_master` completely unchanged.
    fn assert_schema_unchanged(&self, connection: &Connection) {
        assert_eq!(
            schema_rows(connection),
            self.before_schema,
            "migration {} ({}): no schema change",
            self.version,
            self.name
        );
    }

    /// Assert that upgrading `connection` changed no `sqlite_master` rows whose
    /// owning table is outside `touched_tables`.
    fn assert_schema_unchanged_except(&self, connection: &Connection, touched_tables: &[&str]) {
        let mut before: Vec<_> = self
            .before_schema
            .iter()
            .filter(|(_, _, table, _)| !touched_tables.contains(&table.as_str()))
            .cloned()
            .collect();
        let mut after: Vec<_> = schema_rows(connection)
            .into_iter()
            .filter(|(_, _, table, _)| !touched_tables.contains(&table.as_str()))
            .collect();
        before.sort();
        after.sort();
        assert_eq!(
            after, before,
            "migration {} ({}): nothing outside {touched_tables:?} changes",
            self.version, self.name
        );
    }

    /// Assert that upgrading `connection` changed no `sqlite_master` rows whose
    /// object `name` is outside `touched_names`.
    fn assert_schema_unchanged_except_names(
        &self,
        connection: &Connection,
        touched_names: &[&str],
    ) {
        let before: Vec<_> = self
            .before_schema
            .iter()
            .filter(|(_, name, _, _)| !touched_names.contains(&name.as_str()))
            .cloned()
            .collect();
        let after: Vec<_> = schema_rows(connection)
            .into_iter()
            .filter(|(_, name, _, _)| !touched_names.contains(&name.as_str()))
            .collect();
        assert_eq!(
            after, before,
            "migration {} ({}): nothing outside {touched_names:?} changes",
            self.version, self.name
        );
    }

    /// Assert that upgrading `connection` changed no `sqlite_master` rows except
    /// the `CREATE TABLE` DDL of `rebuilt_tables` (indexes and triggers must survive).
    fn assert_schema_unchanged_except_table_ddl(
        &self,
        connection: &Connection,
        rebuilt_tables: &[&str],
    ) {
        let before: Vec<_> = self
            .before_schema
            .iter()
            .filter(|(kind, name, _, _)| {
                !(kind == "table" && rebuilt_tables.contains(&name.as_str()))
            })
            .cloned()
            .collect();
        let after: Vec<_> = schema_rows(connection)
            .into_iter()
            .filter(|(kind, name, _, _)| {
                !(kind == "table" && rebuilt_tables.contains(&name.as_str()))
            })
            .collect();
        assert_eq!(
            after, before,
            "migration {} ({}): indexes, triggers, and other tables stay unchanged",
            self.version, self.name
        );
    }

    /// Schema rows present after `self.version` that were absent before it.
    fn added_schema_rows(&self) -> Vec<&'a SchemaRow> {
        self.after_schema
            .iter()
            .filter(|row| !self.before_schema.contains(row))
            .collect()
    }
}

/// Single sequential in-memory forward walk from `0135_baseline.sql` through
/// the latest migration. Steps the clean schema once and clones pre-version
/// snapshots via SQLite Backup API for each additive, table-drop, index-only,
/// and behavioral/rebuild upgrade verification.
///
/// Note on `PRAGMA foreign_keys`: `clean` opens with SQLite's default `OFF`
/// (matching the raw pre-0141 in-memory tests), and `0141_import_folder.sql`
/// (`-- no-transaction`) switches `clean` to `ON` on its closing pragma. Every
/// `step.apply(...)` enables `foreign_keys = ON` while applying a migration,
/// and any test verifying FK constraints or `-- no-transaction` guards enables
/// `PRAGMA foreign_keys = ON` explicitly on its own clone.
#[test]
fn forward_walk_upgrades() {
    let mut clean = migrate(
        Connection::open_in_memory().unwrap(),
        &Chain::new(&MIGRATIONS[..1], None),
    )
    .unwrap();
    let mut before_schema = schema_rows(&clean);
    let mut additive_hit = 0usize;
    let mut drop_hit = 0usize;
    let mut index_only_hit = 0usize;
    let mut behavioral_hit = 0usize;

    for at in 1..MIGRATIONS.len() {
        let migration = MIGRATIONS[at];
        let version = migration.version;
        let pre = clone_connection(&clean);
        clean = migrate(clean, &Chain::new(&MIGRATIONS[..=at], None))
            .unwrap_or_else(|error| panic!("clean walk migration {version} failed: {error}"));
        let after_schema = schema_rows(&clean);
        let step = UpgradeStep {
            at,
            version,
            name: migration.name,
            pre: &pre,
            before_schema: &before_schema,
            after_schema: &after_schema,
        };

        if let Some(spec) = ADDITIVE_UPGRADES.iter().find(|s| s.version == version) {
            verify_additive(spec, step);
            additive_hit += 1;
        } else if let Some(spec) = TABLE_DROP_UPGRADES.iter().find(|s| s.version == version) {
            verify_table_drop(spec, step);
            drop_hit += 1;
        } else if let Some(spec) = INDEX_ONLY_UPGRADES.iter().find(|s| s.version == version) {
            verify_index_only(spec, step);
            index_only_hit += 1;
        } else {
            match version {
                136 => held_reasons_narrow_and_every_held_row_is_kept(step),
                137 => scan_indexes_upgrade_and_keep_every_row(step),
                138 => lookup_indexes_upgrade_and_keep_every_row(step),
                139 => album_listing_revision_upgrade_moves_on_listing_changes(step),
                140 => artist_join_undo_upgrade_keeps_the_action_log(step),
                141 => import_folder_upgrade_keeps_every_row(step),
                142 => management_applied_release_upgrade_keeps_every_row(step),
                143 => appearance_upgrade_keeps_every_row(step),
                144 => v3_cover_paths_upgrade_moves_v2_covers(step),
                147 => management_written_stat_upgrade_keeps_every_row(step),
                148 => download_quarantine_reason_upgrade_keeps_every_row(step),
                150 => playlist_local_source_upgrade_renames_old_local_names(step),
                151 => display_name_chosen_upgrade_marks_only_typed_names(step),
                154 => confirmed_scopes_upgrade_preserves_existing_holds_and_failures(step),
                156 => download_attempts_deezer_upgrade_keeps_every_row(step),
                158 => play_history_upgrade_plays_go_with_the_account(step),
                159 => discover_feedback_upgrade_carries_every_hidden_album(step),
                160 => discover_picks_upgrade_keeps_every_row_with_no_place(step),
                167 => request_batch_sources_upgrade_reads_old_batches_as_discovers(step),
                171 => app_connect_upgrade_preserves_existing_sessions(step),
                174 => album_primary_format_upgrade_backfills_every_album(step),
                175 => loudness_edges_upgrade_reads_old_rows_as_version_one(step),
                178 => cached_page_kinds_upgrade_keeps_the_live_rows(step),
                179 => section_switches_upgrade_carries_each_change(step),
                180 => tuning_statements_upgrade_carries_every_row(step),
                181 => band_links_upgrade_carries_every_fetch_row_and_path(step),
                182 => discover_depth_upgrade_reads_everyone_as_next_door(step),
                184 => daily_mixes_upgrade_adds_two_tables_and_drops_the_memo(step),
                185 => discover_app_playlists_upgrade_reads_everyone_as_on(step),
                186 => efficiency_indexes_upgrade_adds_targeted_and_drops_redundant(step),
                187 => {
                    forget_empty_album_custom_editions_allows_delete_keeps_update_immutable(step)
                }
                188 => sidebar_expanded_upgrade_defaults_existing_rows_and_checks_bounds(step),
                189 => metadata_snapshots_expiry_index_upgrade_covers_prune_query(step),
                190 => {
                    lastfm_scrobbling_only_upgrade_strips_read_tables_and_preserves_scrobbling(step)
                }
                193 => {
                    library_publish_swaps_and_sidecars_upgrade_preserves_journal_and_triggers(step)
                }
                195 => needle_drop_list_upgrade_keeps_the_rows(step),
                196 => year_review_include_listens_upgrade_keeps_the_rows(step),
                198 => smart_playlist_upgrade_preserves_ratings_and_cascades_rules(step),
                199 => track_popularity_upgrade_defaults_existing_appearance(step),
                200 => play_history_user_artist_upgrade_indexes_artist_plays(step),
                201 => multi_album_artist_ownership_upgrade_backfills_and_tracks_credits(step),
                202 => download_tasks_cleared_at_upgrade_keeps_tasks_shown(step),
                204 => upgrade_0203_to_0204_migrates_home_section_prefs_cleanly(step),
                205 => upgrade_0204_to_0205_keys_format_stats_by_codec(step),
                206 => upgrade_0205_to_0206_backfills_applied_folder_artwork_hash(step),
                208 => efficiency_indexes_wave_upgrade_plans_and_index_deltas(step),
                209 => trigger_guards_and_perf_upgrade_keeps_parity_and_skips_noops(step),
                210 => local_track_isrcs_upgrade_backfills_triggers_and_seeks_covering_index(step),
                211 => original_release_sort_upgrade_keeps_existing_album_dates(step),
                212 => server_play_counts_upgrade_and_keep_in_step_with_history(step),
                213 => direct_track_order_upgrade_keeps_requests_in_order(step),
                214 => share_kind_upgrade_keeps_shares_as_picked_songs(step),
                216 => jam_guests_upgrade_keeps_live_jams_and_holds_guest_rules(step),
                217 => jam_members_steer_upgrade_defaults_off_and_checks_bool(step),
                218 => split_joined_genres_upgrade_splits_local_rows_and_drops_legacy_objects(step),
                219 => smart_playlist_sync_upgrade_keeps_rules_and_indexes_tombstones(step),
                220 => smart_playlist_rules_upgrade_preserves_fks_and_converts_min_rating(step),
                221 => live_event_providers_upgrade_keys_cursor_and_resolutions_by_source(step),
                222 => track_recordings_upgrade_follows_the_rule(step),
                223 => shared_recording_ratings_upgrade_keeps_the_invariant(step),
                224 => {
                    app_connect_in_app_approval_upgrade_keeps_sessions_and_indexes_children(step)
                }
                229 => per_user_libraries_upgrade_keeps_everyone_whole_and_follows_songs(step),
                230 => holdings_write_perf_upgrade_drops_trigger_and_widens_album_index(step),
                231 => library_user_stats_upgrade_and_triggers_match_holdings(step),
                232 => album_indexed_track_count_upgrade_and_triggers_match_tracks(step),
                234 => smart_playlist_sorts_upgrade_keeps_rows_and_creates(step),
                235 => compat_smart_playlists_switch_upgrade_defaults_on_and_checks_bool(step),
                236 => css_themes_upgrade_keeps_appearance_rows(step),
                237 => css_theme_sharing_upgrade_keeps_phase_one_themes_private(step),
                238 => playlist_track_batches_upgrade_rebuilds_items_and_keeps_rows(step),
                239 => held_audio_specs_upgrade_preserves_existing_rows(step),
                240 => notifications_upgrade_and_checks(step),
                241 => held_tags_unsupported_upgrade_preserves_rows_and_accepts_reason(step),
                242 => playlist_missing_album_index_upgrade_creates_partial_index(step),
                243 => import_request_batches_upgrade_widens_source_check_and_keeps_rows(step),
                244 => upgrade_0243_to_0244_and_explain_plans(step),
                245 => upgrade_0244_to_0245_overhaul_indexes(step),
                246 => upgrade_0245_to_0246_scheduled_requests(step),
                247 => upgrade_0246_to_0247_audio_forensics(step),
                248 => upgrade_0247_to_0248_mastering_lab_v2(step),
                249 => per_track_libraries_upgrade_keeps_everyones_songs(step),
                250 => unheld_songs_upgrade_creates_table_indexes_and_trigger(step),
                251 => spotify_album_overrides_upgrade_keeps_source_songs_and_indexes(step),
                other => panic!(
                    "migration {other} ({}) has no upgrade verification in forward_walk_upgrades",
                    migration.name
                ),
            }
            behavioral_hit += 1;
        }

        before_schema = after_schema;
    }

    assert_eq!(
        additive_hit,
        ADDITIVE_UPGRADES.len(),
        "every ADDITIVE_UPGRADES entry ran"
    );
    assert_eq!(
        drop_hit,
        TABLE_DROP_UPGRADES.len(),
        "every TABLE_DROP_UPGRADES entry ran"
    );
    assert_eq!(
        index_only_hit,
        INDEX_ONLY_UPGRADES.len(),
        "every INDEX_ONLY_UPGRADES entry ran"
    );
    assert_eq!(
        additive_hit + drop_hit + index_only_hit + behavioral_hit,
        MIGRATIONS.len() - 1,
        "every post-baseline migration was verified"
    );
}

struct TableDropUpgrade {
    version: i64,
    table: &'static str,
    seed: &'static str,
    after: fn(&Connection),
}

const TABLE_DROP_UPGRADES: &[TableDropUpgrade] = &[
    TableDropUpgrade {
        version: 173,
        table: "durable_loops",
        seed: "INSERT INTO durable_loops (name, state, last_heartbeat_at, last_error, updated_at)
                   VALUES ('wal-checkpoint', 'running', 5, NULL, 5),
                          ('precache', 'failed', 6, 'PANICKED', 6);",
        after: |_| {},
    },
    TableDropUpgrade {
        version: 228,
        table: "library_work_control",
        seed: "UPDATE library_work_control SET state = 'paused', requested_at = 5,
                   requested_by_user_id = 'u1', row_revision = 2
                   WHERE queue_kind = 'identification';
               INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                   album_artist_id, grouping_source, created_at, updated_at)
                   VALUES ('album', 'r', 'album', 'Album', 'album',
                       '00000000-0000-4000-8000-000000000002', 'automatic', 1, 1);
               INSERT INTO library_identify_jobs (id, local_album_id, kind, priority, state,
                   input_revision, idempotency_key, created_at, updated_at)
                   VALUES ('job', 'album', 'automatic', 10, 'queued', 'rev', 'key', 1, 1);",
        after: |connection| {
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
    },
];

fn verify_table_drop(spec: &TableDropUpgrade, step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1);",
        )
        .unwrap();
    connection.execute_batch(spec.seed).unwrap();
    let mut before_schema = step.before_schema.to_vec();
    let users = table_rows(&connection, "auth_users", "rowid, *");

    let connection = step.apply(connection);
    assert_eq!(table_rows(&connection, "auth_users", "rowid, *"), users);
    before_schema.retain(|(_, _, owner, _)| owner != spec.table);
    assert_eq!(
        schema_rows(&connection),
        before_schema,
        "{}: the table is gone and nothing else changes",
        spec.version
    );
    (spec.after)(&connection);
}

type IndexSpec = (&'static str, &'static str, &'static [&'static str], bool);

struct IndexOnlyUpgrade {
    version: i64,
    dropped: &'static [(&'static str, &'static str)],
    created: &'static [IndexSpec],
}

const INDEX_ONLY_UPGRADES: &[IndexOnlyUpgrade] = &[
    IndexOnlyUpgrade {
        version: 203,
        dropped: &[],
        created: &[(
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
    },
    IndexOnlyUpgrade {
        version: 225,
        dropped: &[],
        created: &[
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
    },
    IndexOnlyUpgrade {
        version: 226,
        dropped: &[("idx_identify_jobs_claim", "library_identify_jobs")],
        created: &[(
            "idx_identify_jobs_claim",
            "library_identify_jobs",
            &["state", "priority", "created_at", "not_before_at"],
            false,
        )],
    },
    IndexOnlyUpgrade {
        version: 227,
        dropped: &[("idx_local_tracks_root_top", "local_tracks")],
        created: &[(
            "idx_local_tracks_root_depth",
            "local_tracks",
            &["root_id", "<expr>", "relative_path"],
            false,
        )],
    },
];

fn verify_index_only(spec: &IndexOnlyUpgrade, step: UpgradeStep<'_>) {
    let version = spec.version;
    let connection = step.apply_and_match_schema(step.pre_clone());
    let index = |(kind, name, table, _): &SchemaRow| {
        assert_eq!(kind, "index", "{version} changes {name}");
        (name.clone(), table.clone())
    };
    let gone: Vec<_> = step
        .before_schema
        .iter()
        .filter(|row| !step.after_schema.contains(row))
        .map(index)
        .collect();
    let new: Vec<_> = step
        .after_schema
        .iter()
        .filter(|row| !step.before_schema.contains(row))
        .map(index)
        .collect();
    let owned = |name: &str, table: &str| (name.to_owned(), table.to_owned());
    let dropped: Vec<_> = spec
        .dropped
        .iter()
        .map(|(name, table)| owned(name, table))
        .collect();
    let created_names: Vec<_> = spec
        .created
        .iter()
        .map(|(name, table, _, _)| owned(name, table))
        .collect();
    assert_eq!(gone, dropped, "{version} takes away");
    assert_eq!(new, created_names, "{version} leaves");
    for (index, table, columns, partial) in spec.created {
        assert_eq!(
            texts(
                &connection,
                "SELECT COALESCE(name, '<expr>') FROM pragma_index_xinfo(?1)                  WHERE key = 1 ORDER BY seqno",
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

/// Declarative specification for a strictly additive schema migration
/// (empty table(s), single column, or single index).
struct AdditiveUpgrade {
    version: i64,
    name: &'static str,
    pre_seed: &'static str,
    preserved_tables: &'static [&'static str],
    appended_defaults: &'static [(&'static str, &'static str)],
    added_tables: &'static [&'static str],
    without_rowid_tables: &'static [&'static str],
    altered_tables: &'static [&'static str],
    exact_added_objects: &'static [(&'static str, &'static str, &'static str)],
    index_columns: &'static [(&'static str, &'static [&'static str])],
    plan_checks: &'static [(&'static str, &'static str)],
    post_seed: &'static str,
    post_checks: &'static [(&'static str, &'static str, &'static [&'static str])],
    /// `(label, expected_error_substring, sql)` - `sql` must fail; when
    /// `expected_error_substring` is non-empty, the error message must contain it.
    refused: &'static [(&'static str, &'static str, &'static str)],
    /// `(label, delete_sql, check_sql, expected_rows)` - `delete_sql` may be empty
    /// to run a second assertion after the preceding delete.
    cascades: &'static [(
        &'static str,
        &'static str,
        &'static str,
        &'static [&'static str],
    )],
}

impl AdditiveUpgrade {
    const fn base(version: i64, name: &'static str) -> Self {
        Self {
            version,
            name,
            pre_seed: "",
            preserved_tables: &[],
            appended_defaults: &[],
            added_tables: &[],
            without_rowid_tables: &[],
            altered_tables: &[],
            exact_added_objects: &[],
            index_columns: &[],
            plan_checks: &[],
            post_seed: "",
            post_checks: &[],
            refused: &[],
            cascades: &[],
        }
    }
}

const ADDITIVE_UPGRADES: &[AdditiveUpgrade] = &[
    // 0145: library_recycle_bin_marks
    AdditiveUpgrade {
        added_tables: &["library_recycle_bin_marks"],
        post_seed: "INSERT INTO library_recycle_bin_marks (path, marked_at) VALUES ('/bin', 1);",
        refused: &[(
            "strict integer marked_at",
            "",
            "INSERT INTO library_recycle_bin_marks (path, marked_at) VALUES ('/x', 'soon')",
        )],
        ..AdditiveUpgrade::base(145, "0145_v3_recycle_bin_marks")
    },
    // 0146: library_recycle_bin_v2_paths
    AdditiveUpgrade {
        added_tables: &["library_recycle_bin_v2_paths"],
        post_seed: "INSERT INTO library_recycle_bin_v2_paths (path, carried_at) VALUES ('/bin', 1);",
        refused: &[(
            "strict integer carried_at",
            "",
            "INSERT INTO library_recycle_bin_v2_paths (path, carried_at) VALUES ('/x', 'soon')",
        )],
        ..AdditiveUpgrade::base(146, "0146_v2_recycle_bin_paths")
    },
    // 0149: catalog_playlist_members
    AdditiveUpgrade {
        added_tables: &["catalog_playlist_members"],
        ..AdditiveUpgrade::base(149, "0149_playlist_members")
    },
    // 0152: idx_catalog_playlist_tracks_unlinked
    AdditiveUpgrade {
        exact_added_objects: &[(
            "index",
            "idx_catalog_playlist_tracks_unlinked",
            "catalog_playlist_tracks",
        )],
        plan_checks: &[(
            "SELECT id FROM catalog_playlist_tracks \
             WHERE source_type = '' AND library_file_id IS NULL AND album_id IS NOT NULL",
            "idx_catalog_playlist_tracks_unlinked",
        )],
        ..AdditiveUpgrade::base(152, "0152_playlist_unlinked_entries")
    },
    // 0153: local_track_edition_tags.isrcs
    AdditiveUpgrade {
        pre_seed: "PRAGMA foreign_keys = OFF; \
                   INSERT INTO local_track_edition_tags (local_track_id, media, total_tracks) \
                       VALUES ('t', 'CD', 12);",
        altered_tables: &["local_track_edition_tags"],
        post_checks: &[(
            "existing row reads NULL isrcs",
            "SELECT media || ' ' || total_tracks || ' ' || COALESCE(isrcs, 'unread') \
             FROM local_track_edition_tags",
            &["CD 12 unread"],
        )],
        ..AdditiveUpgrade::base(153, "0153_local_track_isrcs")
    },
    // 0155: library_loudness_measurements
    AdditiveUpgrade {
        added_tables: &["library_loudness_measurements"],
        exact_added_objects: &[
            (
                "index",
                "sqlite_autoindex_library_loudness_measurements_1",
                "library_loudness_measurements",
            ),
            (
                "table",
                "library_loudness_measurements",
                "library_loudness_measurements",
            ),
        ],
        post_seed: "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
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
        refused: &[
            (
                "measured without peak",
                "",
                "DELETE FROM library_loudness_measurements; \
                 INSERT INTO library_loudness_measurements \
                 (local_track_id, stat_revision, outcome, peak, blocks, measured_at) \
                 VALUES ('t', '1:1', 'measured', NULL, x'01', 1)",
            ),
            (
                "unmeasurable with peak",
                "",
                "DELETE FROM library_loudness_measurements; \
                 INSERT INTO library_loudness_measurements \
                 (local_track_id, stat_revision, outcome, peak, blocks, measured_at) \
                 VALUES ('t', '1:1', 'unmeasurable', 0.5, NULL, 1)",
            ),
        ],
        cascades: &[(
            "deleting track deletes measurement",
            "INSERT INTO library_loudness_measurements
                 (local_track_id, stat_revision, outcome, peak, blocks, measured_at)
             VALUES ('t', '1:1', 'unmeasurable', NULL, NULL, 1);
             DELETE FROM local_tracks WHERE id = 't';",
            "SELECT CAST(COUNT(*) AS TEXT) FROM library_loudness_measurements",
            &["0"],
        )],
        ..AdditiveUpgrade::base(155, "0155_library_loudness_measurements")
    },
    // 0157: media_playback_events
    AdditiveUpgrade {
        added_tables: &["media_playback_events"],
        exact_added_objects: &[
            (
                "index",
                "idx_media_playback_events_user_ended",
                "media_playback_events",
            ),
            (
                "index",
                "sqlite_autoindex_media_playback_events_1",
                "media_playback_events",
            ),
            ("table", "media_playback_events", "media_playback_events"),
        ],
        index_columns: &[(
            "idx_media_playback_events_user_ended",
            &["user_id", "ended_at"],
        )],
        post_seed: "INSERT INTO auth_users (id, display_name, created_at)
                        VALUES ('u1', 'U', 1), ('u2', 'V', 1);
                    INSERT INTO media_playback_events (id, user_id, local_track_id, track_name,
                        artist_name, source, client, started_at, ended_at, listened_ms, duration_ms,
                        ended_by, came_from, came_from_id, counted)
                    VALUES
                        ('e1', 'u1', 'no-such-track', 'T', 'A', 'local', 'web', 1000, 21000, 20000,
                         240000, 'skipped', 'album', 'album-1', 0),
                        ('e2', 'u2', NULL, 'T', 'A', 'plugin', 'jellyfin', 1000, 2000, 0, NULL,
                         'unknown', 'later_pile', NULL, 1),
                        ('x', 'u1', NULL, 'T', 'A', 'local', 'web', 1, 2, 0, NULL,
                         'finished', 'album', NULL, 0);
                    DELETE FROM media_playback_events WHERE id = 'x';",
        refused: &[
            (
                "source",
                "",
                "INSERT INTO media_playback_events (id, user_id, local_track_id, track_name, \
                 artist_name, source, client, started_at, ended_at, listened_ms, duration_ms, \
                 ended_by, came_from, came_from_id, counted) VALUES \
                 ('x', 'u1', NULL, 'T', 'A', 'spotify', 'web', 1, 2, 0, NULL, 'finished', 'album', NULL, 0)",
            ),
            (
                "client",
                "",
                "INSERT INTO media_playback_events (id, user_id, local_track_id, track_name, \
                 artist_name, source, client, started_at, ended_at, listened_ms, duration_ms, \
                 ended_by, came_from, came_from_id, counted) VALUES \
                 ('x', 'u1', NULL, 'T', 'A', 'local', 'app', 1, 2, 0, NULL, 'finished', 'album', NULL, 0)",
            ),
            (
                "ended_by",
                "",
                "INSERT INTO media_playback_events (id, user_id, local_track_id, track_name, \
                 artist_name, source, client, started_at, ended_at, listened_ms, duration_ms, \
                 ended_by, came_from, came_from_id, counted) VALUES \
                 ('x', 'u1', NULL, 'T', 'A', 'local', 'web', 1, 2, 0, NULL, 'paused', 'album', NULL, 0)",
            ),
            (
                "came_from",
                "",
                "INSERT INTO media_playback_events (id, user_id, local_track_id, track_name, \
                 artist_name, source, client, started_at, ended_at, listened_ms, duration_ms, \
                 ended_by, came_from, came_from_id, counted) VALUES \
                 ('x', 'u1', NULL, 'T', 'A', 'local', 'web', 1, 2, 0, NULL, 'finished', 'home', NULL, 0)",
            ),
            (
                "started_at strict integer",
                "",
                "INSERT INTO media_playback_events (id, user_id, local_track_id, track_name, \
                 artist_name, source, client, started_at, ended_at, listened_ms, duration_ms, \
                 ended_by, came_from, came_from_id, counted) VALUES \
                 ('x', 'u1', NULL, 'T', 'A', 'local', 'web', 'soon', 2, 0, NULL, 'finished', 'album', NULL, 0)",
            ),
            (
                "listened_ms negative",
                "",
                "INSERT INTO media_playback_events (id, user_id, local_track_id, track_name, \
                 artist_name, source, client, started_at, ended_at, listened_ms, duration_ms, \
                 ended_by, came_from, came_from_id, counted) VALUES \
                 ('x', 'u1', NULL, 'T', 'A', 'local', 'web', 1, 2, -1, NULL, 'finished', 'album', NULL, 0)",
            ),
            (
                "duration_ms zero",
                "",
                "INSERT INTO media_playback_events (id, user_id, local_track_id, track_name, \
                 artist_name, source, client, started_at, ended_at, listened_ms, duration_ms, \
                 ended_by, came_from, came_from_id, counted) VALUES \
                 ('x', 'u1', NULL, 'T', 'A', 'local', 'web', 1, 2, 0, 0, 'finished', 'album', NULL, 0)",
            ),
            (
                "counted out of range",
                "",
                "INSERT INTO media_playback_events (id, user_id, local_track_id, track_name, \
                 artist_name, source, client, started_at, ended_at, listened_ms, duration_ms, \
                 ended_by, came_from, came_from_id, counted) VALUES \
                 ('x', 'u1', NULL, 'T', 'A', 'local', 'web', 1, 2, 0, NULL, 'finished', 'album', NULL, 2)",
            ),
        ],
        cascades: &[(
            "an account's events go with it",
            "DELETE FROM auth_users WHERE id = 'u1';",
            "SELECT id FROM media_playback_events",
            &["e2"],
        )],
        ..AdditiveUpgrade::base(157, "0157_media_playback_events")
    },
    // 0161: media_imported_listens + media_history_imports
    AdditiveUpgrade {
        added_tables: &["media_imported_listens", "media_history_imports"],
        exact_added_objects: &[
            (
                "index",
                "idx_media_imported_listens_once",
                "media_imported_listens",
            ),
            (
                "index",
                "idx_media_imported_listens_user_artist",
                "media_imported_listens",
            ),
            (
                "index",
                "sqlite_autoindex_media_history_imports_1",
                "media_history_imports",
            ),
            ("table", "media_history_imports", "media_history_imports"),
            ("table", "media_imported_listens", "media_imported_listens"),
        ],
        post_seed: "INSERT INTO auth_users (id, display_name, created_at)
                        VALUES ('u1', 'One', 1), ('u2', 'Two', 1);
                    INSERT INTO media_imported_listens (user_id, listened_at, artist_name,
                        track_name, imported_at)
                        VALUES ('u1', 1000, 'Artist', 'Song', 5), ('u2', 1000, 'Artist', 'Song', 5),
                               ('u1', 2000, 'Artist', 'Song', 5);
                    INSERT INTO media_history_imports (user_id, state, source, updated_at)
                        VALUES ('u1', 'current', 'upload', 5), ('u2', 'pending', 'export', 5);",
        refused: &[
            (
                "case-insensitive duplicate listen",
                "",
                "INSERT INTO media_imported_listens (user_id, listened_at, artist_name, track_name, \
                 imported_at) VALUES ('u1', 1000, 'ARTIST', 'song', 6)",
            ),
            (
                "unknown user listen",
                "",
                "INSERT INTO media_imported_listens (user_id, listened_at, artist_name, track_name, \
                 imported_at) VALUES ('nobody', 1000, 'Artist', 'Song', 6)",
            ),
            (
                "strict integer listened_at",
                "",
                "INSERT INTO media_imported_listens (user_id, listened_at, artist_name, track_name, \
                 imported_at) VALUES ('u1', 'soon', 'Artist', 'Other', 6)",
            ),
            (
                "invalid import state",
                "",
                "UPDATE media_history_imports SET state = 'done' WHERE user_id = 'u1'",
            ),
            (
                "invalid import source",
                "",
                "UPDATE media_history_imports SET source = 'lastfm' WHERE user_id = 'u1'",
            ),
            (
                "negative entries_read",
                "",
                "UPDATE media_history_imports SET entries_read = -1 WHERE user_id = 'u1'",
            ),
        ],
        cascades: &[(
            "an account's listens and import go with it",
            "DELETE FROM auth_users WHERE id = 'u1';",
            "SELECT user_id FROM media_imported_listens UNION ALL \
             SELECT user_id FROM media_history_imports",
            &["u2", "u2"],
        )],
        ..AdditiveUpgrade::base(161, "0161_listening_history")
    },
    // 0162: kept provider facts + background read meter
    AdditiveUpgrade {
        pre_seed: "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1);
                   INSERT INTO catalog_discover_feedback (user_id, target, target_mbid_lower, kind,
                       created_at) VALUES ('u1', 'album', 'rg-b', 'no', 4000);
                   INSERT INTO catalog_discover_picks (user_id, release_group_mbid_lower,
                       release_group_mbid, first_surface, first_offered_at, last_offered_at, evidence)
                       VALUES ('u1', 'rg-c', 'rg-c', 'deck', 1, 1, '{}');",
        preserved_tables: &[
            "auth_users",
            "catalog_discover_feedback",
            "catalog_discover_picks",
        ],
        added_tables: &[
            "catalog_fact_fetches",
            "catalog_artist_neighbours",
            "catalog_artist_listeners",
            "catalog_artist_albums",
            "catalog_background_read_days",
        ],
        post_seed: "INSERT INTO catalog_fact_fetches (artist_mbid, kind, source, outcome, fetched_at,
                        due_at, read_at) VALUES ('a', 'neighbours', 'listenbrainz_labs', 'found', 1, 2, 1);
                    INSERT INTO catalog_artist_neighbours (artist_mbid, source, rank, neighbour_mbid,
                        neighbour_name, score) VALUES ('a', 'listenbrainz_labs', 0, 'b', 'B', 12.0);
                    INSERT INTO catalog_background_read_days (day, source, reads)
                        VALUES (1, 'listenbrainz_labs', 3);",
        refused: &[
            (
                "invalid fact kind",
                "",
                "INSERT INTO catalog_fact_fetches (artist_mbid, kind, source, due_at, read_at) \
                 VALUES ('a', 'tags', 'listenbrainz', 1, 1)",
            ),
            (
                "invalid fact source",
                "",
                "INSERT INTO catalog_fact_fetches (artist_mbid, kind, source, due_at, read_at) \
                 VALUES ('a', 'listeners', 'spotify', 1, 1)",
            ),
            (
                "invalid fact outcome",
                "",
                "INSERT INTO catalog_fact_fetches (artist_mbid, kind, source, outcome, due_at, read_at) \
                 VALUES ('a', 'listeners', 'listenbrainz', 'maybe', 1, 1)",
            ),
            (
                "invalid neighbour source",
                "",
                "INSERT INTO catalog_artist_neighbours (artist_mbid, source, rank, neighbour_mbid, \
                 score) VALUES ('a', 'musicbrainz', 0, 'b', 1.0)",
            ),
            (
                "invalid read day source",
                "",
                "INSERT INTO catalog_background_read_days (day, source, reads) \
                 VALUES (1, 'lastfm', 1)",
            ),
        ],
        ..AdditiveUpgrade::base(162, "0162_kept_facts")
    },
    // 0163: taste tables
    AdditiveUpgrade {
        pre_seed: "INSERT INTO auth_users (id, display_name, created_at)
                       VALUES ('u1', 'One', 1), ('u2', 'Two', 1);
                   INSERT INTO library_play_history (id, user_id, track_name, artist_name, played_at)
                       VALUES ('p1', 'u1', 'Song', 'Someone', 1000);
                   INSERT INTO media_imported_listens (user_id, listened_at, artist_name,
                       track_name, imported_at) VALUES ('u1', 1000, 'Someone', 'Song', 5);",
        preserved_tables: &[
            "auth_users",
            "library_play_history",
            "media_imported_listens",
        ],
        added_tables: &[
            "catalog_taste_builds",
            "catalog_taste_groups",
            "catalog_taste_artists",
            "catalog_known_release_groups",
        ],
        post_seed: "INSERT INTO catalog_taste_builds (user_id, built_at, plays_counted,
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
        refused: &[
            (
                "invalid trend",
                "",
                "INSERT INTO catalog_taste_groups (user_id, group_no, anchor_artist_mbid, anchor_name, \
                 share, recent_share, trend) VALUES ('u1', 1, 'b', 'B', 0.5, 0.5, 'falling')",
            ),
            (
                "unknown user taste group",
                "",
                "INSERT INTO catalog_taste_groups (user_id, group_no, anchor_artist_mbid, anchor_name, \
                 share, recent_share, trend) VALUES ('nobody', 0, 'b', 'B', 0.5, 0.5, 'steady')",
            ),
            (
                "negative plays",
                "",
                "INSERT INTO catalog_taste_artists (user_id, artist_mbid_lower, artist_mbid, name, \
                 plays, imported_listens, months_active, weight, is_seed) \
                 VALUES ('u1', 'b', 'b', 'B', -1, 0, 0, 1.0, 0)",
            ),
            (
                "invalid is_seed",
                "",
                "INSERT INTO catalog_taste_artists (user_id, artist_mbid_lower, artist_mbid, name, \
                 plays, imported_listens, months_active, weight, is_seed) \
                 VALUES ('u1', 'b', 'b', 'B', 1, 0, 1, 1.0, 2)",
            ),
            (
                "invalid incomplete bool",
                "",
                "UPDATE catalog_taste_builds SET incomplete = 2 WHERE user_id = 'u1'",
            ),
            (
                "zero known rg plays",
                "",
                "INSERT INTO catalog_known_release_groups (user_id, release_group_mbid_lower, plays, \
                 last_played_at) VALUES ('u1', 'rg-2', 0, 1000)",
            ),
            (
                "strict integer built_at",
                "",
                "INSERT INTO catalog_taste_builds (user_id, built_at, plays_counted, \
                 imported_listens_counted, artists_played, seeds, incomplete) \
                 VALUES ('u1', 'soon', 0, 0, 0, 0, 0)",
            ),
        ],
        cascades: &[(
            "an account's taste goes with it",
            "DELETE FROM auth_users WHERE id = 'u1';",
            "SELECT user_id FROM catalog_taste_builds UNION ALL \
             SELECT user_id FROM catalog_taste_groups UNION ALL \
             SELECT user_id FROM catalog_taste_artists UNION ALL \
             SELECT user_id FROM catalog_known_release_groups",
            &["u2", "u2", "u2", "u2"],
        )],
        ..AdditiveUpgrade::base(163, "0163_taste_groups")
    },
    // 0164: discover pool tables
    AdditiveUpgrade {
        pre_seed: "INSERT INTO auth_users (id, display_name, created_at)
                       VALUES ('u1', 'One', 1), ('u2', 'Two', 1);
                   INSERT INTO catalog_taste_builds (user_id, built_at, plays_counted,
                       imported_listens_counted, artists_played, seeds, incomplete)
                       VALUES ('u1', 1, 1, 0, 1, 1, 0);
                   INSERT INTO catalog_discover_picks (user_id, release_group_mbid_lower,
                       release_group_mbid, first_surface, first_offered_at, last_offered_at,
                       evidence) VALUES ('u1', 'rg', 'rg', 'deck', 1, 1, '{}');",
        preserved_tables: &[
            "auth_users",
            "catalog_taste_builds",
            "catalog_discover_picks",
        ],
        added_tables: &[
            "catalog_discover_pool_builds",
            "catalog_discover_candidates",
            "catalog_discover_candidate_paths",
        ],
        post_seed: "INSERT INTO catalog_discover_pool_builds (user_id, built_at, incomplete,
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
                               ('u2', 'rg', 0, 'source_pick', 'T', 'a', 'A', '[]', 0.0, NULL, 0.0);
                    INSERT INTO catalog_discover_candidate_paths (user_id, release_group_mbid_lower,
                        path_no, kind, source, artist_mbid, link_strength, link_rank, link_of,
                        named_by_labs, named_by_lastfm)
                        VALUES ('u1', 'rg', 0, 'seed', 'listenbrainz_labs', 's', 0.5, 1, 100, 1, 0),
                               ('u2', 'rg', 0, 'source', 'listenbrainz', NULL, NULL, NULL, NULL, 0, 0);",
        refused: &[
            (
                "invalid candidate kind",
                "",
                "INSERT INTO catalog_discover_candidates (user_id, release_group_mbid_lower, \
                 rank, kind, title, artist_mbid, artist_name, \
                 credited_artist_mbids, support, group_support) \
                 VALUES ('u1', 'rg-2', 1, 'chart', 'T', 'a', 'A', '[]', 1.0, 1.0)",
            ),
            (
                "unknown user candidate",
                "",
                "INSERT INTO catalog_discover_candidates (user_id, release_group_mbid_lower, \
                 rank, kind, title, artist_mbid, artist_name, \
                 credited_artist_mbids, support, group_support) \
                 VALUES ('nobody', 'rg-2', 1, 'gap', 'T', 'a', 'A', '[]', 1.0, 1.0)",
            ),
            (
                "negative rank",
                "",
                "INSERT INTO catalog_discover_candidates (user_id, release_group_mbid_lower, \
                 rank, kind, title, artist_mbid, artist_name, \
                 credited_artist_mbids, support, group_support) \
                 VALUES ('u1', 'rg-2', -1, 'gap', 'T', 'a', 'A', '[]', 1.0, 1.0)",
            ),
            (
                "invalid path source",
                "",
                "INSERT INTO catalog_discover_candidate_paths (user_id, release_group_mbid_lower, \
                 path_no, kind, source, named_by_labs, named_by_lastfm) \
                 VALUES ('u1', 'rg', 1, 'seed', 'spotify', 0, 0)",
            ),
            (
                "invalid path kind",
                "",
                "INSERT INTO catalog_discover_candidate_paths (user_id, release_group_mbid_lower, \
                 path_no, kind, source, named_by_labs, named_by_lastfm) \
                 VALUES ('u1', 'rg', 1, 'hunch', 'lastfm', 0, 0)",
            ),
            (
                "orphan candidate path",
                "",
                "INSERT INTO catalog_discover_candidate_paths (user_id, release_group_mbid_lower, \
                 path_no, kind, source, named_by_labs, named_by_lastfm) \
                 VALUES ('u1', 'no-such-rg', 0, 'seed', 'lastfm', 0, 0)",
            ),
            (
                "negative hubs_left_out",
                "",
                "UPDATE catalog_discover_pool_builds SET hubs_left_out = -1 WHERE user_id = 'u1'",
            ),
            (
                "invalid incomplete bool",
                "",
                "UPDATE catalog_discover_pool_builds SET incomplete = 2 WHERE user_id = 'u1'",
            ),
        ],
        cascades: &[(
            "an account's pool goes with it",
            "DELETE FROM auth_users WHERE id = 'u1';",
            "SELECT user_id FROM catalog_discover_pool_builds UNION ALL \
             SELECT user_id FROM catalog_discover_candidates UNION ALL \
             SELECT user_id FROM catalog_discover_candidate_paths",
            &["u2", "u2", "u2"],
        )],
        ..AdditiveUpgrade::base(164, "0164_discover_pool")
    },
    // 0165: discover_tunings + link_closest_new
    AdditiveUpgrade {
        pre_seed: "INSERT INTO auth_users (id, display_name, created_at)
                       VALUES ('u1', 'One', 1), ('u2', 'Two', 1);
                   INSERT INTO catalog_discover_candidates (user_id, release_group_mbid_lower,
                       rank, kind, title, artist_mbid, artist_name,
                       credited_artist_mbids, support, group_no, group_support)
                       VALUES ('u1', 'rg', 0, 'new_artist', 'T', 'a', 'A', '[]', 1.0, 0, 1.0);
                   INSERT INTO catalog_discover_candidate_paths (user_id, release_group_mbid_lower,
                       path_no, kind, source, artist_mbid, link_strength, link_rank, link_of,
                       named_by_labs, named_by_lastfm)
                       VALUES ('u1', 'rg', 0, 'seed', 'listenbrainz_labs', 's', 0.5, 1, 100, 1, 0);",
        preserved_tables: &["auth_users", "catalog_discover_candidates"],
        appended_defaults: &[("catalog_discover_candidate_paths", "|Integer(0)")],
        added_tables: &["catalog_discover_tunings"],
        altered_tables: &["catalog_discover_candidate_paths"],
        post_seed: "INSERT INTO catalog_discover_tunings (user_id, kind, target, target_name,
                        created_at)
                        VALUES ('u1', 'less_from_seed', 's', 'S', 1),
                               ('u1', 'less_of_kind', 'k', '', 1),
                               ('u2', 'not_this_source', 'listenbrainz', '', 1);
                    UPDATE catalog_discover_candidate_paths SET link_closest_new = 1;",
        refused: &[
            (
                "invalid tuning kind",
                "",
                "INSERT INTO catalog_discover_tunings (user_id, kind, target, target_name, created_at) \
                 VALUES ('u1', 'more_of_this', 's', 'S', 1)",
            ),
            (
                "duplicate tuning",
                "",
                "INSERT INTO catalog_discover_tunings (user_id, kind, target, target_name, created_at) \
                 VALUES ('u1', 'less_from_seed', 's', 'S', 2)",
            ),
            (
                "unknown user tuning",
                "",
                "INSERT INTO catalog_discover_tunings (user_id, kind, target, target_name, created_at) \
                 VALUES ('nobody', 'less_from_seed', 's', 'S', 1)",
            ),
            (
                "invalid link_closest_new bool",
                "",
                "UPDATE catalog_discover_candidate_paths SET link_closest_new = 2",
            ),
        ],
        cascades: &[(
            "an account's tunings go with it",
            "DELETE FROM auth_users WHERE id = 'u1';",
            "SELECT user_id FROM catalog_discover_tunings",
            &["u2"],
        )],
        ..AdditiveUpgrade::base(165, "0165_discover_tunings")
    },
    // 0166: catalog_playlist_tracks.isrc
    AdditiveUpgrade {
        pre_seed: "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1);
                   INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id, is_public)
                       VALUES ('p1', 'Road Trip', 1, 1, 'u1', 0);
                   INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name,
                       artist_name, album_name, source_type, created_at)
                       VALUES ('e1', 'p1', 0, 'Song', 'Someone', 'Album', '', 1);",
        preserved_tables: &["auth_users", "catalog_playlists"],
        appended_defaults: &[("catalog_playlist_tracks", "|Null")],
        altered_tables: &["catalog_playlist_tracks"],
        post_seed: "UPDATE catalog_playlist_tracks SET isrc = 'USRC17607839' WHERE id = 'e1';",
        refused: &[(
            "short ISRC",
            "",
            "UPDATE catalog_playlist_tracks SET isrc = 'USRC1760783' WHERE id = 'e1'",
        )],
        ..AdditiveUpgrade::base(166, "0166_playlist_entry_isrcs")
    },
    // 0168: catalog_later_albums
    AdditiveUpgrade {
        pre_seed: "INSERT INTO auth_users (id, display_name, created_at)
                       VALUES ('u1', 'One', 1), ('u2', 'Two', 1);",
        preserved_tables: &["auth_users"],
        added_tables: &["catalog_later_albums"],
        post_seed: "INSERT INTO catalog_later_albums (user_id, release_group_mbid_lower,
                        release_group_mbid, title, artist_mbid, artist_name, added_at)
                        VALUES ('u1', 'rg', 'RG', 'Album', NULL, 'Someone', 1),
                               ('u2', 'rg', 'RG', 'Album', 'a', 'Someone', 1);",
        refused: &[
            (
                "duplicate later album",
                "",
                "INSERT INTO catalog_later_albums (user_id, release_group_mbid_lower, \
                 release_group_mbid, title, artist_name, added_at) \
                 VALUES ('u1', 'rg', 'RG', 'Album', 'Someone', 2)",
            ),
            (
                "unknown user later album",
                "",
                "INSERT INTO catalog_later_albums (user_id, release_group_mbid_lower, \
                 release_group_mbid, title, artist_name, added_at) \
                 VALUES ('nobody', 'rg', 'RG', 'Album', 'Someone', 1)",
            ),
        ],
        cascades: &[(
            "an account's pile goes with it",
            "DELETE FROM auth_users WHERE id = 'u1';",
            "SELECT user_id FROM catalog_later_albums",
            &["u2"],
        )],
        ..AdditiveUpgrade::base(168, "0168_later_albums")
    },
    // 0169: catalog_playlist_source_songs
    AdditiveUpgrade {
        pre_seed: "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1);
                   INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id, is_public,
                       source_ref) VALUES ('p1', 'Road Trip', 1, 1, 'u1', 0, 'spotify:sp1');
                   INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name,
                       artist_name, album_name, source_type, created_at)
                       VALUES ('e1', 'p1', 0, 'Song', 'Someone', 'Album', '', 1),
                              ('e2', 'p1', 1, 'Other', 'Someone', 'Album', '', 1);",
        preserved_tables: &["auth_users", "catalog_playlists", "catalog_playlist_tracks"],
        added_tables: &["catalog_playlist_source_songs"],
        post_seed: "INSERT INTO catalog_playlist_source_songs (playlist_id, source_song_id, entry_id,
                        seen_at, album_source_id, album_title, album_artist, album_kind, album_tracks,
                        album_pick)
                        VALUES ('p1', 'sp-t1', 'e1', 1, 'sp-a1', 'Album', 'Someone', 'compilation', 12,
                            'own_album'),
                               ('p1', 'sp-t2', 'e2', 1, NULL, '', '', NULL, NULL, NULL);
                    DELETE FROM catalog_playlist_tracks WHERE id = 'e1';",
        post_checks: &[(
            "removed entry leaves source song kept with NULL entry_id",
            "SELECT source_song_id || ':' || COALESCE(entry_id, '-') \
             FROM catalog_playlist_source_songs ORDER BY source_song_id",
            &["sp-t1:-", "sp-t2:e2"],
        )],
        refused: &[
            (
                "invalid album_kind",
                "",
                "UPDATE catalog_playlist_source_songs SET album_kind = 'ep' WHERE source_song_id = 'sp-t2'",
            ),
            (
                "invalid album_pick",
                "",
                "UPDATE catalog_playlist_source_songs SET album_pick = 'mine' WHERE source_song_id = 'sp-t2'",
            ),
            (
                "zero album_tracks",
                "",
                "UPDATE catalog_playlist_source_songs SET album_tracks = 0 WHERE source_song_id = 'sp-t2'",
            ),
            (
                "empty source_song_id",
                "",
                "UPDATE catalog_playlist_source_songs SET source_song_id = '' WHERE source_song_id = 'sp-t2'",
            ),
        ],
        cascades: &[(
            "songs go with their playlist",
            "DELETE FROM catalog_playlists WHERE id = 'p1';",
            "SELECT CAST(COUNT(*) AS TEXT) FROM catalog_playlist_source_songs",
            &["0"],
        )],
        ..AdditiveUpgrade::base(169, "0169_playlist_source_songs")
    },
    // 0170: acquire_playlist_syncs
    AdditiveUpgrade {
        pre_seed: "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1),
                       ('a1', 'Admin', 1);
                   INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id, is_public,
                       source_ref) VALUES ('p1', 'Road Trip', 1, 1, 'u1', 0, 'spotify:sp1');",
        preserved_tables: &["auth_users", "catalog_playlists"],
        added_tables: &["acquire_playlist_syncs"],
        post_seed: "INSERT INTO acquire_playlist_syncs (playlist_id, enabled, enabled_at, next_check_at,
                        failure, hold, grant_state, grant_reviewed_by_id, grant_reviewed_by_name,
                        grant_reviewed_at)
                        VALUES ('p1', 1, 1, 1, 'rate_limited', 'quota', 'approved', 'a1', 'Admin', 1);
                    DELETE FROM auth_users WHERE id = 'a1';",
        post_checks: &[(
            "grant outlives reviewer account",
            "SELECT grant_state || ':' || COALESCE(grant_reviewed_by_id, '-') \
             FROM acquire_playlist_syncs",
            &["approved:-"],
        )],
        refused: &[
            (
                "invalid failure",
                "",
                "UPDATE acquire_playlist_syncs SET failure = 'boom'",
            ),
            (
                "invalid hold",
                "",
                "UPDATE acquire_playlist_syncs SET hold = 'disk'",
            ),
            (
                "invalid grant_state",
                "",
                "UPDATE acquire_playlist_syncs SET grant_state = 'maybe'",
            ),
            (
                "invalid enabled bool",
                "",
                "UPDATE acquire_playlist_syncs SET enabled = 2",
            ),
            (
                "empty snapshot_id",
                "",
                "UPDATE acquire_playlist_syncs SET snapshot_id = ''",
            ),
        ],
        cascades: &[(
            "sync goes with its playlist",
            "DELETE FROM catalog_playlists WHERE id = 'p1';",
            "SELECT CAST(COUNT(*) AS TEXT) FROM acquire_playlist_syncs",
            &["0"],
        )],
        ..AdditiveUpgrade::base(170, "0170_playlist_syncs")
    },
    // 0172: catalog_weekly_sets + catalog_weekly_set_picks + catalog_discover_prefs
    AdditiveUpgrade {
        pre_seed: "INSERT INTO auth_users (id, display_name, created_at)
                       VALUES ('u1', 'One', 1), ('u2', 'Two', 1);",
        preserved_tables: &["auth_users"],
        added_tables: &[
            "catalog_weekly_sets",
            "catalog_weekly_set_picks",
            "catalog_discover_prefs",
        ],
        post_seed: "INSERT INTO catalog_weekly_sets (user_id, week_start_at, built_at, short_reason,
                        plays_counted, seeds, shelf_artists, shelf_albums, linked, tastes)
                        VALUES ('u1', 1, 2, 'rest_known', 3, 1, 0, 0, 0, '{}'),
                               ('u2', 1, 2, 'rest_known', 3, 1, 0, 0, 0, '{}');
                    INSERT INTO catalog_weekly_set_picks (user_id, week_start_at, pick_no,
                        release_group_mbid_lower, release_group_mbid, title, artist_mbid, artist_name,
                        reason_line, evidence)
                        VALUES ('u1', 1, 1, 'rg', 'RG', 'Album', 'a', 'Someone', 'Close to Someone.', '{}'),
                               ('u2', 1, 1, 'rg', 'RG', 'Album', 'a', 'Someone', 'Close to Someone.', '{}');
                    INSERT INTO catalog_discover_prefs (user_id, set_day, updated_at)
                        VALUES ('u1', 'monday', 1);
                    INSERT INTO catalog_discover_prefs (user_id, updated_at) VALUES ('u2', 1);",
        post_checks: &[(
            "no day chosen defaults to friday",
            "SELECT set_day FROM catalog_discover_prefs ORDER BY user_id",
            &["monday", "friday"],
        )],
        refused: &[
            (
                "duplicate weekly set",
                "",
                "INSERT INTO catalog_weekly_sets (user_id, week_start_at, built_at, short_reason, \
                 plays_counted, seeds, shelf_artists, shelf_albums, linked, tastes) \
                 VALUES ('u1', 1, 2, 'rest_known', 3, 1, 0, 0, 0, '{}')",
            ),
            (
                "duplicate pick_no",
                "",
                "INSERT INTO catalog_weekly_set_picks (user_id, week_start_at, pick_no, \
                 release_group_mbid_lower, release_group_mbid, title, artist_mbid, artist_name, \
                 reason_line, evidence) \
                 VALUES ('u1', 1, 1, 'rg', 'RG', 'Album', 'a', 'Someone', 'Close to Someone.', '{}')",
            ),
            (
                "pick_no out of range",
                "",
                "INSERT INTO catalog_weekly_set_picks (user_id, week_start_at, pick_no, \
                 release_group_mbid_lower, release_group_mbid, title, artist_mbid, artist_name, \
                 reason_line, evidence) \
                 VALUES ('u1', 1, 9, 'rg', 'RG', 'Album', 'a', 'Someone', 'Close to Someone.', '{}')",
            ),
            (
                "unknown user pick",
                "",
                "INSERT INTO catalog_weekly_set_picks (user_id, week_start_at, pick_no, \
                 release_group_mbid_lower, release_group_mbid, title, artist_mbid, artist_name, \
                 reason_line, evidence) \
                 VALUES ('nobody', 1, 2, 'rg', 'RG', 'Album', 'a', 'Someone', 'Close to Someone.', '{}')",
            ),
            (
                "pick for missing week",
                "",
                "INSERT INTO catalog_weekly_set_picks (user_id, week_start_at, pick_no, \
                 release_group_mbid_lower, release_group_mbid, title, artist_mbid, artist_name, \
                 reason_line, evidence) \
                 VALUES ('u1', 7, 1, 'rg', 'RG', 'Album', 'a', 'Someone', 'x', '{}')",
            ),
            (
                "invalid short_reason",
                "",
                "UPDATE catalog_weekly_sets SET short_reason = 'tired'",
            ),
            (
                "invalid set_day",
                "",
                "UPDATE catalog_discover_prefs SET set_day = 'someday'",
            ),
            (
                "invalid linked bool",
                "",
                "UPDATE catalog_weekly_sets SET linked = 2",
            ),
        ],
        cascades: &[
            (
                "a pick goes with its set",
                "DELETE FROM catalog_weekly_sets WHERE user_id = 'u2';",
                "SELECT user_id FROM catalog_weekly_set_picks",
                &["u1"],
            ),
            (
                "an account's weekly sets and picks go with it",
                "DELETE FROM auth_users WHERE id = 'u1';",
                "SELECT CAST((SELECT COUNT(*) FROM catalog_weekly_sets WHERE user_id = 'u1') AS TEXT) \
                 || ':' || CAST((SELECT COUNT(*) FROM catalog_weekly_set_picks WHERE user_id = 'u1') AS TEXT) \
                 || ':' || CAST((SELECT COUNT(*) FROM catalog_discover_prefs WHERE user_id = 'u1') AS TEXT)",
                &["0:0:0"],
            ),
            (
                "other account prefs survive",
                "",
                "SELECT user_id FROM catalog_discover_prefs",
                &["u2"],
            ),
        ],
        ..AdditiveUpgrade::base(172, "0172_weekly_sets")
    },
    // 0176: catalog_rotation_lists + catalog_rotation_prefs
    AdditiveUpgrade {
        pre_seed: "INSERT INTO auth_users (id, display_name, created_at)
                       VALUES ('u1', 'One', 1), ('u2', 'Two', 1);
                   INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id)
                       VALUES ('p1', 'Lossless', 1, 1, 'u1'), ('p2', 'Deep cuts', 1, 1, 'u2');",
        preserved_tables: &["catalog_playlists"],
        added_tables: &["catalog_rotation_lists", "catalog_rotation_prefs"],
        post_seed: "INSERT INTO catalog_rotation_lists (user_id, idea, playlist_id, match_count,
                        last_live_at, checked_at) VALUES ('u1', 'lossless', 'p1', 30, 5, 5);
                    INSERT INTO catalog_rotation_lists (user_id, idea, decade, match_count)
                        VALUES ('u1', 'decade', 1990, 25);
                    INSERT INTO catalog_rotation_lists (user_id, idea, playlist_id)
                        VALUES ('u2', 'deep_cuts', 'p2');
                    INSERT INTO catalog_rotation_prefs (user_id, enabled, updated_at)
                        VALUES ('u2', 0, 1);",
        refused: &[
            (
                "duplicate user idea",
                "",
                "INSERT INTO catalog_rotation_lists (user_id, idea) VALUES ('u1', 'lossless')",
            ),
            (
                "invalid idea",
                "",
                "INSERT INTO catalog_rotation_lists (user_id, idea) VALUES ('u1', 'mood')",
            ),
            (
                "duplicate playlist_id",
                "",
                "INSERT INTO catalog_rotation_lists (user_id, idea, playlist_id) \
                 VALUES ('u1', 'five_stars', 'p1')",
            ),
            (
                "unknown user rotation list",
                "",
                "INSERT INTO catalog_rotation_lists (user_id, idea) VALUES ('nobody', 'lossless')",
            ),
            (
                "non-decade year",
                "",
                "UPDATE catalog_rotation_lists SET decade = 1995 WHERE idea = 'decade'",
            ),
            (
                "invalid pinned bool",
                "",
                "UPDATE catalog_rotation_lists SET pinned = 2",
            ),
            (
                "invalid enabled bool",
                "",
                "UPDATE catalog_rotation_prefs SET enabled = 2",
            ),
        ],
        cascades: &[
            (
                "deleted playlist clears playlist_id and keeps last_live_at",
                "DELETE FROM catalog_playlists WHERE id = 'p1';",
                "SELECT idea || ' ' || COALESCE(playlist_id, '-') || ' ' || last_live_at \
                 FROM catalog_rotation_lists WHERE user_id = 'u1' AND idea = 'lossless'",
                &["lossless - 5"],
            ),
            (
                "an account's rotation rows go with it",
                "DELETE FROM auth_users WHERE id = 'u2';",
                "SELECT CAST((SELECT COUNT(*) FROM catalog_rotation_lists WHERE user_id = 'u2') AS TEXT) \
                 || ':' || CAST((SELECT COUNT(*) FROM catalog_rotation_prefs WHERE user_id = 'u2') AS TEXT)",
                &["0:0"],
            ),
        ],
        ..AdditiveUpgrade::base(176, "0176_rotation_lists")
    },
    // 0177: catalog_stated_artists
    AdditiveUpgrade {
        pre_seed: "INSERT INTO auth_users (id, display_name, created_at)
                       VALUES ('u1', 'One', 1), ('u2', 'Two', 1);",
        preserved_tables: &["auth_users"],
        added_tables: &["catalog_stated_artists"],
        post_seed: "INSERT INTO catalog_stated_artists (user_id, artist_mbid_lower, artist_mbid,
                        artist_name, stated_at)
                        VALUES ('u1', 'a', 'A', 'Someone', 1), ('u2', 'a', 'A', 'Someone', 1);",
        refused: &[
            (
                "duplicate stated artist",
                "",
                "INSERT INTO catalog_stated_artists (user_id, artist_mbid_lower, artist_mbid, \
                 artist_name, stated_at) VALUES ('u1', 'a', 'A', 'Someone', 2)",
            ),
            (
                "unknown user stated artist",
                "",
                "INSERT INTO catalog_stated_artists (user_id, artist_mbid_lower, artist_mbid, \
                 artist_name, stated_at) VALUES ('nobody', 'a', 'A', 'Someone', 1)",
            ),
        ],
        cascades: &[(
            "an account's stated artists go with it",
            "DELETE FROM auth_users WHERE id = 'u1';",
            "SELECT user_id FROM catalog_stated_artists",
            &["u2"],
        )],
        ..AdditiveUpgrade::base(177, "0177_stated_artists")
    },
    // 0183: library_sound_analyses
    AdditiveUpgrade {
        pre_seed: "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                       album_artist_id, grouping_source, created_at, updated_at)
                   VALUES ('a', 'r', 'k', 'A', 'a', '00000000-0000-4000-8000-000000000002',
                       'automatic', 1, 1);
                   INSERT INTO local_tracks (id, local_album_id, root_id, file_path,
                       relative_path, path_hash, file_size_bytes, file_mtime_ns,
                       stat_revision, title, title_folded, album_title, album_title_folded,
                       file_format, ingest_source, imported_at, membership_source)
                   VALUES ('t', 'a', 'r', '/m/t', 't', 't', 1, 1, '1:1', 'T', 't', 'A', 'a',
                       'flac', 'scan', 1, 'automatic');",
        preserved_tables: &["local_tracks"],
        added_tables: &["library_sound_analyses"],
        exact_added_objects: &[
            (
                "index",
                "sqlite_autoindex_library_sound_analyses_1",
                "library_sound_analyses",
            ),
            ("table", "library_sound_analyses", "library_sound_analyses"),
        ],
        post_seed: "INSERT INTO library_sound_analyses (local_track_id, analysis_version,
                        stat_revision, model, outcome, vector, tags, analysed_seconds, analysed_at)
                    VALUES ('t', 1, '1:1', 'MSD_musicnn', 'analysed', zeroblob(800), zeroblob(50),
                        240.0, 1),
                           ('t', 2, '1:1', 'MSD_musicnn', 'undecodable', NULL, NULL, 0.0, 1);",
        refused: &[
            (
                "analysed with NULL vector",
                "",
                "INSERT INTO library_sound_analyses (local_track_id, analysis_version, stat_revision, \
                 model, outcome, vector, tags, analysed_seconds, analysed_at) \
                 VALUES ('t', 3, '1:1', 'MSD_musicnn', 'analysed', NULL, zeroblob(50), 1.0, 1)",
            ),
            (
                "analysed with NULL tags",
                "",
                "INSERT INTO library_sound_analyses (local_track_id, analysis_version, stat_revision, \
                 model, outcome, vector, tags, analysed_seconds, analysed_at) \
                 VALUES ('t', 3, '1:1', 'MSD_musicnn', 'analysed', zeroblob(800), NULL, 1.0, 1)",
            ),
            (
                "analysed with 799-byte vector",
                "",
                "INSERT INTO library_sound_analyses (local_track_id, analysis_version, stat_revision, \
                 model, outcome, vector, tags, analysed_seconds, analysed_at) \
                 VALUES ('t', 3, '1:1', 'MSD_musicnn', 'analysed', zeroblob(799), zeroblob(50), 1.0, 1)",
            ),
            (
                "too_short with blobs",
                "",
                "INSERT INTO library_sound_analyses (local_track_id, analysis_version, stat_revision, \
                 model, outcome, vector, tags, analysed_seconds, analysed_at) \
                 VALUES ('t', 3, '1:1', 'MSD_musicnn', 'too_short', zeroblob(800), zeroblob(50), 1.0, 1)",
            ),
            (
                "invalid outcome",
                "",
                "INSERT INTO library_sound_analyses (local_track_id, analysis_version, stat_revision, \
                 model, outcome, vector, tags, analysed_seconds, analysed_at) \
                 VALUES ('t', 3, '1:1', 'MSD_musicnn', 'unreadable', NULL, NULL, 1.0, 1)",
            ),
            (
                "duplicate track + version",
                "",
                "INSERT INTO library_sound_analyses (local_track_id, analysis_version, stat_revision, \
                 model, outcome, vector, tags, analysed_seconds, analysed_at) \
                 VALUES ('t', 1, '1:1', 'MSD_musicnn', 'over_time', NULL, NULL, 1.0, 1)",
            ),
        ],
        cascades: &[(
            "deleting track deletes analyses",
            "DELETE FROM local_tracks WHERE id = 't';",
            "SELECT CAST(COUNT(*) AS TEXT) FROM library_sound_analyses",
            &["0"],
        )],
        ..AdditiveUpgrade::base(183, "0183_library_sound_analyses")
    },
    // 0191: media_scrobble_status
    AdditiveUpgrade {
        pre_seed: "INSERT INTO auth_users (id, display_name, created_at)
                       VALUES ('u1', 'One', 1), ('u2', 'Two', 1);",
        preserved_tables: &["auth_users"],
        added_tables: &["media_scrobble_status"],
        post_seed: "INSERT INTO media_scrobble_status
                        (user_id, service, last_scrobbled_at, last_error_code, last_error_at, updated_at)
                    VALUES
                        ('u1', 'lastfm', 1000, NULL, NULL, 1000),
                        ('u1', 'listenbrainz', NULL, 'CREDENTIAL_REFUSED', 2000, 2000),
                        ('u2', 'lastfm', 3000, NULL, NULL, 3000);",
        refused: &[
            (
                "invalid service",
                "",
                "INSERT INTO media_scrobble_status (user_id, service, updated_at) \
                 VALUES ('u1', 'spotify', 1)",
            ),
            (
                "unknown user",
                "",
                "INSERT INTO media_scrobble_status (user_id, service, updated_at) \
                 VALUES ('ghost', 'lastfm', 1)",
            ),
            (
                "duplicate user + service",
                "",
                "INSERT INTO media_scrobble_status (user_id, service, updated_at) \
                 VALUES ('u1', 'lastfm', 1)",
            ),
        ],
        cascades: &[(
            "rows cascade with account",
            "DELETE FROM auth_users WHERE id = 'u1';",
            "SELECT user_id || ':' || service FROM media_scrobble_status",
            &["u2:lastfm"],
        )],
        ..AdditiveUpgrade::base(191, "0191_media_scrobble_status")
    },
    // 0192: auth_api_keys
    AdditiveUpgrade {
        pre_seed: "INSERT INTO auth_users (id, display_name, role, created_at)
                       VALUES ('u1', 'Admin One', 'admin', 1), ('u2', 'Admin Two', 'admin', 1);",
        preserved_tables: &["auth_users"],
        added_tables: &["auth_api_keys"],
        post_seed: "INSERT INTO auth_api_keys
                        (id, user_id, name, key_prefix, token_hash, scope, created_at, expires_at,
                         last_used_at, revoked)
                    VALUES
                        ('k1', 'u1', 'Homepage', 'dnk_12345678', 'hash-1', 'stats_health', 1000, NULL, NULL, 0),
                        ('k2', 'u2', 'Script', 'dnk_abcdefgh', 'hash-2', 'full_access', 2000, 9000, 3000, 0);",
        refused: &[
            (
                "invalid scope",
                "",
                "INSERT INTO auth_api_keys (id, user_id, name, key_prefix, token_hash, scope, created_at) \
                 VALUES ('b1', 'u1', 'Bad scope', 'dnk_00000000', 'h-bad-1', 'admin', 1)",
            ),
            (
                "invalid revoked bool",
                "",
                "INSERT INTO auth_api_keys (id, user_id, name, key_prefix, token_hash, scope, created_at, revoked) \
                 VALUES ('b2', 'u1', 'Bad revoked', 'dnk_00000000', 'h-bad-2', 'read_only', 1, 2)",
            ),
            (
                "unknown user",
                "",
                "INSERT INTO auth_api_keys (id, user_id, name, key_prefix, token_hash, scope, created_at) \
                 VALUES ('b3', 'ghost', 'Ghost user', 'dnk_00000000', 'h-bad-3', 'read_only', 1)",
            ),
            (
                "duplicate token_hash",
                "",
                "INSERT INTO auth_api_keys (id, user_id, name, key_prefix, token_hash, scope, created_at) \
                 VALUES ('b4', 'u1', 'Dup hash', 'dnk_00000000', 'hash-1', 'read_only', 1)",
            ),
        ],
        cascades: &[(
            "rows cascade with account",
            "DELETE FROM auth_users WHERE id = 'u1';",
            "SELECT id FROM auth_api_keys",
            &["k2"],
        )],
        ..AdditiveUpgrade::base(192, "0192_api_keys")
    },
    // 0194: compat_shares + compat_share_tracks
    AdditiveUpgrade {
        pre_seed: "INSERT INTO auth_users (id, display_name, role, created_at)
                       VALUES ('u1', 'One', 'trusted', 1), ('u2', 'Two', 'admin', 1);",
        preserved_tables: &["auth_users"],
        added_tables: &["compat_shares", "compat_share_tracks"],
        post_seed: "INSERT INTO compat_shares (id, user_id, created_at, expires_at) VALUES
                        (1, 'u1', 1, 2), (2, 'u2', 1, 2);
                    INSERT INTO compat_share_tracks (share_id, position, file_id) VALUES
                        (1, 0, 't1'), (1, 1, 't2'), (2, 0, 't1');",
        refused: &[(
            "unknown user share",
            "",
            "INSERT INTO compat_shares (user_id, created_at, expires_at) VALUES ('ghost', 1, 2)",
        )],
        cascades: &[(
            "shares and tracks cascade with account",
            "DELETE FROM auth_users WHERE id = 'u1';",
            "SELECT share_id || ':' || file_id FROM compat_share_tracks",
            &["2:t1"],
        )],
        ..AdditiveUpgrade::base(194, "0194_compat_shares")
    },
    // 0197: catalog_playlist_folders + catalog_playlist_placements
    AdditiveUpgrade {
        added_tables: &["catalog_playlist_folders", "catalog_playlist_placements"],
        ..AdditiveUpgrade::base(197, "0197_playlist_folders")
    },
    // 0207: app_custom_cards + app_custom_card_state + app_card_feeds
    AdditiveUpgrade {
        pre_seed: "PRAGMA foreign_keys = ON;
                   INSERT INTO auth_users (id, display_name, created_at) VALUES
                       ('u-owner', 'Owner', 1),
                       ('u-admin', 'Admin', 1);",
        added_tables: &[
            "app_custom_cards",
            "app_custom_card_state",
            "app_card_feeds",
        ],
        post_seed: "INSERT INTO app_custom_cards (id, owner_user_id, updated_by_user_id, scope, kind,
                        stock, title, capabilities_json, definition_json, content_hash, created_at, updated_at)
                    VALUES
                        ('c-personal', 'u-owner', 'u-owner', 'personal', 'visual', 'torn', 'Mine',
                         '{}', '{}', '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef', 1, 1),
                        ('c-house', NULL, 'u-admin', 'house', 'code', 'paper', 'House',
                         '{}', '{}', '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef', 1, 1);
                    INSERT INTO app_custom_card_state (user_id, card_id, key, value_json, updated_at)
                    VALUES
                        ('u-owner', 'c-personal', 'k1', '1', 1),
                        ('u-owner', 'c-house', 'k2', '2', 1),
                        ('u-admin', 'c-house', 'k3', '3', 1);
                    INSERT INTO app_card_feeds (slug, url, format, updated_by_user_id, created_at, updated_at)
                    VALUES ('vinyl-news', 'https://example.com/news.xml', 'rss', 'u-admin', 1, 1);",
        refused: &[
            (
                "acid stock rejected",
                "",
                "INSERT INTO app_custom_cards (id, owner_user_id, scope, kind, stock, title, \
                 capabilities_json, definition_json, content_hash, created_at, updated_at) \
                 VALUES ('c-bad-stock', 'u-owner', 'personal', 'visual', 'acid', 'Bad', \
                 '{}', '{}', '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef', 1, 1)",
            ),
            (
                "torn stock rejected on code card",
                "",
                "INSERT INTO app_custom_cards (id, owner_user_id, scope, kind, stock, title, \
                 capabilities_json, definition_json, content_hash, created_at, updated_at) \
                 VALUES ('c-bad-torn', 'u-owner', 'personal', 'code', 'torn', 'Bad', \
                 '{}', '{}', '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef', 1, 1)",
            ),
            (
                "house card with owner_user_id rejected",
                "",
                "INSERT INTO app_custom_cards (id, owner_user_id, scope, kind, stock, title, \
                 capabilities_json, definition_json, content_hash, created_at, updated_at) \
                 VALUES ('c-bad-house', 'u-owner', 'house', 'visual', 'plain', 'Bad', \
                 '{}', '{}', '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef', 1, 1)",
            ),
            (
                "personal card with null owner_user_id rejected",
                "",
                "INSERT INTO app_custom_cards (id, owner_user_id, scope, kind, stock, title, \
                 capabilities_json, definition_json, content_hash, created_at, updated_at) \
                 VALUES ('c-bad-personal', NULL, 'personal', 'visual', 'plain', 'Bad', \
                 '{}', '{}', '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef', 1, 1)",
            ),
            (
                "uppercase content_hash rejected",
                "",
                "INSERT INTO app_custom_cards (id, owner_user_id, scope, kind, stock, title, \
                 capabilities_json, definition_json, content_hash, created_at, updated_at) \
                 VALUES ('c-bad-hash', 'u-owner', 'personal', 'visual', 'plain', 'Bad', \
                 '{}', '{}', '0123456789ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef', 1, 1)",
            ),
            (
                "invalid feed slug rejected",
                "",
                "INSERT INTO app_card_feeds (slug, url, format, created_at, updated_at) \
                 VALUES ('-bad_slug', 'https://example.com/feed.json', 'json', 1, 1)",
            ),
            (
                "feed cache_ttl_seconds below 60 rejected",
                "",
                "INSERT INTO app_card_feeds (slug, url, format, cache_ttl_seconds, created_at, updated_at) \
                 VALUES ('fast-feed', 'https://example.com/feed.json', 'json', 30, 1, 1)",
            ),
        ],
        cascades: &[
            (
                "deleting owner cascades personal card and owner state",
                "DELETE FROM auth_users WHERE id = 'u-owner';",
                "SELECT CAST((SELECT COUNT(*) FROM app_custom_cards WHERE id = 'c-personal') AS TEXT) \
                 || ':' || CAST((SELECT COUNT(*) FROM app_custom_card_state WHERE user_id = 'u-owner') AS TEXT) \
                 || ':' || CAST((SELECT COUNT(*) FROM app_custom_card_state WHERE user_id = 'u-admin') AS TEXT)",
                &["0:0:1"],
            ),
            (
                "deleting admin SET NULLs updated_by_user_id and cascades state",
                "DELETE FROM auth_users WHERE id = 'u-admin';",
                "SELECT COALESCE((SELECT updated_by_user_id FROM app_custom_cards WHERE id = 'c-house'), 'NULL') \
                 || ':' || COALESCE((SELECT updated_by_user_id FROM app_card_feeds WHERE slug = 'vinyl-news'), 'NULL') \
                 || ':' || CAST((SELECT COUNT(*) FROM app_custom_card_state) AS TEXT)",
                &["NULL:NULL:0"],
            ),
        ],
        ..AdditiveUpgrade::base(207, "0207_custom_cards")
    },
    // 0215: catalog_jams + catalog_jam_people + catalog_jam_songs
    AdditiveUpgrade {
        pre_seed: "INSERT INTO auth_users (id, display_name, created_at) \
                   VALUES ('host', 'Host', 1), ('guest', 'Guest', 1);",
        added_tables: &["catalog_jams", "catalog_jam_people", "catalog_jam_songs"],
        post_seed: "INSERT INTO catalog_jams (id, host_user_id, name, playing_json, created_at, expires_at)
                        VALUES ('a', 'host', 'A', '{}', 1, 2), ('b', 'guest', 'B', '{}', 1, 2);
                    INSERT INTO catalog_jam_people (id, jam_id, user_id, state)
                        VALUES (1, 'a', 'host', 'joined'), (2, 'b', 'host', 'invited');",
        refused: &[
            (
                "one Jam per host",
                "UNIQUE",
                "INSERT INTO catalog_jams (id, host_user_id, name, playing_json, created_at, \
                 expires_at) VALUES ('c', 'host', 'C', '{}', 1, 2)",
            ),
            (
                "one joined Jam per person",
                "UNIQUE",
                "UPDATE catalog_jam_people SET state = 'joined' WHERE id = 2",
            ),
        ],
        ..AdditiveUpgrade::base(215, "0215_catalog_jams")
    },
    // 0233: media_scrobblers + media_scrobbler_links + media_scrobbler_sends
    AdditiveUpgrade {
        pre_seed: "INSERT INTO auth_users (id, display_name, created_at) \
                   VALUES ('u1', 'One', 1), ('u2', 'Two', 1);",
        preserved_tables: &["auth_users"],
        added_tables: &[
            "media_scrobblers",
            "media_scrobbler_links",
            "media_scrobbler_sends",
        ],
        without_rowid_tables: &["media_scrobbler_links", "media_scrobbler_sends"],
        exact_added_objects: &[
            (
                "index",
                "media_scrobbler_links_scrobbler",
                "media_scrobbler_links",
            ),
            ("index", "media_scrobblers_name", "media_scrobblers"),
            (
                "index",
                "sqlite_autoindex_media_scrobblers_1",
                "media_scrobblers",
            ),
            ("table", "media_scrobbler_links", "media_scrobbler_links"),
            ("table", "media_scrobbler_sends", "media_scrobbler_sends"),
            ("table", "media_scrobblers", "media_scrobblers"),
        ],
        post_seed: "INSERT INTO media_scrobblers (id, name, base_url, enabled, created_at, updated_at)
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
        refused: &[
            (
                "blank name",
                "",
                "INSERT INTO media_scrobblers (id, name, base_url, created_at, updated_at) \
                 VALUES ('x', '  ', 'https://x.example', 1, 1)",
            ),
            (
                "ftp base_url",
                "",
                "INSERT INTO media_scrobblers (id, name, base_url, created_at, updated_at) \
                 VALUES ('x', 'K lip', 'ftp://x.example', 1, 1)",
            ),
            (
                "duplicate case-insensitive name",
                "",
                "INSERT INTO media_scrobblers (id, name, base_url, created_at, updated_at) \
                 VALUES ('x', 'koito', 'https://x.example', 1, 1)",
            ),
            (
                "invalid scrobbler enabled bool",
                "",
                "INSERT INTO media_scrobblers (id, name, base_url, enabled, created_at, updated_at) \
                 VALUES ('x', 'Other', 'https://x.example', 2, 1, 1)",
            ),
            (
                "invalid link enabled bool",
                "",
                "INSERT INTO media_scrobbler_links \
                 (user_id, scrobbler_id, enabled, created_at, updated_at) \
                 VALUES ('u2', 's2', 2, 1, 1)",
            ),
            (
                "invalid problem value",
                "",
                "INSERT INTO media_scrobbler_links \
                 (user_id, scrobbler_id, enabled, problem, problem_at, created_at, updated_at) \
                 VALUES ('u2', 's2', 1, 'nope', 1, 1, 1)",
            ),
            (
                "problem without problem_at",
                "",
                "INSERT INTO media_scrobbler_links \
                 (user_id, scrobbler_id, enabled, problem, created_at, updated_at) \
                 VALUES ('u2', 's2', 1, 'token_refused', 1, 1)",
            ),
            (
                "send for unlinked account",
                "",
                "INSERT INTO media_scrobbler_sends (user_id, scrobbler_id, played_at, play_id) \
                 VALUES ('u2', 's2', 1000, 'play-x')",
            ),
        ],
        cascades: &[
            (
                "links cascade with account",
                "DELETE FROM auth_users WHERE id = 'u1';",
                "SELECT user_id || ':' || scrobbler_id FROM media_scrobbler_links ORDER BY 1",
                &["u2:s1"],
            ),
            (
                "sends cascade with link",
                "",
                "SELECT CAST(COUNT(*) AS TEXT) FROM media_scrobbler_sends",
                &["0"],
            ),
            (
                "links cascade with server",
                "DELETE FROM media_scrobblers WHERE id = 's1';",
                "SELECT CAST(COUNT(*) AS TEXT) FROM media_scrobbler_links",
                &["0"],
            ),
        ],
        ..AdditiveUpgrade::base(233, "0233_scrobble_servers")
    },
];

fn verify_additive(spec: &AdditiveUpgrade, step: UpgradeStep<'_>) {
    let ctx = format!("migration {} ({})", spec.version, spec.name);
    let connection = step.pre_clone();
    if !spec.pre_seed.is_empty() {
        connection
            .execute_batch(spec.pre_seed)
            .unwrap_or_else(|error| panic!("{ctx}: pre_seed failed: {error}"));
    }
    let preserved_before: Vec<Vec<String>> = spec
        .preserved_tables
        .iter()
        .map(|table| table_rows(&connection, table, "rowid, *"))
        .collect();
    let appended_before: Vec<Vec<String>> = spec
        .appended_defaults
        .iter()
        .map(|(table, _)| table_rows(&connection, table, "rowid, *"))
        .collect();

    let connection = step.apply_and_match_schema(connection);

    for (table, before) in spec.preserved_tables.iter().zip(&preserved_before) {
        assert_eq!(
            &table_rows(&connection, table, "rowid, *"),
            before,
            "{ctx}: preserved rows in {table}"
        );
    }
    for ((table, suffix), before) in spec.appended_defaults.iter().zip(&appended_before) {
        let after = table_rows(&connection, table, "rowid, *");
        let expected: Vec<String> = before.iter().map(|row| format!("{row}{suffix}")).collect();
        assert_eq!(
            after, expected,
            "{ctx}: pre-existing rows in {table} keep values with default {suffix}"
        );
    }

    for table in spec.added_tables {
        let ddl = step
            .after_schema
            .iter()
            .find(|(kind, name, _, _)| kind == "table" && name == table)
            .and_then(|(_, _, _, sql)| sql.as_deref());
        if spec.without_rowid_tables.contains(table) {
            assert!(
                ddl.is_some_and(|sql| sql.contains("STRICT") && sql.ends_with("WITHOUT ROWID")),
                "{ctx}: {table} must be STRICT, WITHOUT ROWID: {ddl:?}"
            );
        } else {
            assert!(
                ddl.is_some_and(|sql| sql.ends_with("STRICT")),
                "{ctx}: {table} must be STRICT: {ddl:?}"
            );
        }
        assert_eq!(
            scalar(&connection, &format!("SELECT COUNT(*) FROM {table}")),
            0,
            "{ctx}: {table} starts empty"
        );
    }

    if !spec.exact_added_objects.is_empty() {
        assert!(
            step.before_schema
                .iter()
                .all(|row| step.after_schema.contains(row)),
            "{ctx}: nothing existing may change"
        );
        let added = step.added_schema_rows();
        let actual: Vec<(&str, &str, &str)> = added
            .iter()
            .map(|(kind, name, table, _)| (kind.as_str(), name.as_str(), table.as_str()))
            .collect();
        assert_eq!(
            actual, spec.exact_added_objects,
            "{ctx}: exact added objects"
        );
    } else {
        let before: Vec<_> = step
            .before_schema
            .iter()
            .filter(|(kind, name, table, _)| {
                !spec.added_tables.contains(&table.as_str())
                    && !(kind == "table" && spec.altered_tables.contains(&name.as_str()))
            })
            .cloned()
            .collect();
        let after: Vec<_> = schema_rows(&connection)
            .into_iter()
            .filter(|(kind, name, table, _)| {
                !spec.added_tables.contains(&table.as_str())
                    && !(kind == "table" && spec.altered_tables.contains(&name.as_str()))
            })
            .collect();
        assert_eq!(
            after, before,
            "{ctx}: nothing outside added tables {:?} and altered table DDL {:?} changes",
            spec.added_tables, spec.altered_tables
        );
    }

    for (index, expected_columns) in spec.index_columns {
        assert_eq!(
            texts(
                &connection,
                "SELECT name FROM pragma_index_info(?1) ORDER BY seqno",
                [index],
            ),
            *expected_columns,
            "{ctx}: index {index} columns"
        );
    }

    for (query, expected_fragment) in spec.plan_checks {
        let plan = query_plan_lines(&connection, query).join(" ");
        assert!(
            plan.contains(expected_fragment),
            "{ctx}: expected {expected_fragment} in plan: {plan}"
        );
    }

    if !spec.post_seed.is_empty() || !spec.refused.is_empty() || !spec.cascades.is_empty() {
        connection
            .execute_batch("PRAGMA foreign_keys = ON;")
            .unwrap();
    }
    if !spec.post_seed.is_empty() {
        connection
            .execute_batch(spec.post_seed)
            .unwrap_or_else(|error| panic!("{ctx}: post_seed failed: {error}"));
    }
    for (label, query, expected) in spec.post_checks {
        assert_eq!(
            texts(&connection, query, []),
            *expected,
            "{ctx}: post_check {label}"
        );
    }
    for (label, expected_err, sql) in spec.refused {
        let error = connection
            .execute_batch(sql)
            .expect_err(&format!("{ctx}: refused ({label}) must fail: {sql}"))
            .to_string();
        if !expected_err.is_empty() {
            assert!(
                error.contains(expected_err),
                "{ctx}: refused ({label}) expected `{expected_err}`, got `{error}`"
            );
        }
    }
    for (label, delete_sql, check_sql, expected) in spec.cascades {
        if !delete_sql.is_empty() {
            connection
                .execute_batch(delete_sql)
                .unwrap_or_else(|error| panic!("{ctx}: cascade ({label}) delete failed: {error}"));
        }
        assert_eq!(
            texts(&connection, check_sql, []),
            *expected,
            "{ctx}: cascade ({label})"
        );
    }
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
    (
        "0245_overhaul_indexes.sql",
        "38861ceec3105be592622b1eb409a4a14c872d5cc6d28041b1c8f00b2dc55817",
    ),
    (
        "0246_scheduled_requests.sql",
        "3f7946891ab29e41ae5ad0387697231fbda9e57ad61abf43b34b6100613726cb",
    ),
    (
        "0247_audio_forensics.sql",
        "817655acf7fcae8e1dd05c98130a32afabf0a29741820d11573632567310ea08",
    ),
    (
        "0248_mastering_lab_v2.sql",
        "e5d06e74cbe6dd5a73fc83b21d1abe7e12b86761526d59963646569565379045",
    ),
    (
        "0249_per_track_libraries.sql",
        "5f3a349a05488183eba47f47209c75d4b46fc61087d2890f1640925ded412774",
    ),
    (
        "0250_unheld_songs.sql",
        "1ac81c0a51a0543d1eecdf3ea9d23ddc1d883801f91314f56ee660c9ca6bd245",
    ),
    (
        "0251_spotify_album_overrides.sql",
        "0aba0ad9db7c3373a0750423942e0da201b8dea3699ba97f4f9e1fc6a39915a1",
    ),
];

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

/// 0136 narrows the held-files reason list. A held row keeps its id and
/// every column, the rest of the schema is unchanged, and the narrowed list
/// refuses a download-only reason. A row holding a reason outside the list
/// is kept and reads as held by an earlier version.
fn held_reasons_narrow_and_every_held_row_is_kept(step: UpgradeStep<'_>) {
    let held_at_135 = |reason: &str| {
        let connection = step.pre_clone();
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
        connection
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
    let connection = held_at_135("weak_match");
    let before_row = row(&connection);
    let connection = step.apply(connection);
    assert_eq!(
        row(&connection),
        before_row,
        "the held row is kept as it was"
    );
    step.assert_schema_unchanged_except_table_ddl(&connection, &["acquire_held_files"]);
    let refused = connection.execute(
        "UPDATE acquire_held_files SET reason = 'no_better_copy' WHERE id = 42",
        [],
    );
    assert!(refused.is_err(), "a download-only reason is no held reason");

    let connection = step.apply(held_at_135("corrupt"));
    assert_eq!(
        texts(
            &connection,
            "SELECT reason || ':' || path FROM acquire_held_files",
            []
        ),
        ["held_by_earlier_version:a/01.flac"]
    );
}

/// 0137 makes the retired-albums index partial (only retired rows) and
/// indexes a run's album moves by track. Rows are untouched and nothing
/// else in the schema changes.
fn scan_indexes_upgrade_and_keep_every_row(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let before_rows = rows(&connection);
    let connection = step.apply(connection);
    assert_eq!(rows(&connection), before_rows, "rows are untouched");
    step.assert_schema_unchanged_except_names(&connection, &changed);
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
fn lookup_indexes_upgrade_and_keep_every_row(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let link_columns = |connection: &Connection| {
        texts(
            connection,
            "SELECT name FROM pragma_table_info('catalog_youtube_links') ORDER BY cid",
            [],
        )
    };
    let (before_rows, mut columns) = (rows(&connection), link_columns(&connection));
    let connection = step.apply(connection);
    assert_eq!(rows(&connection), before_rows, "rows are untouched");
    step.assert_schema_unchanged_except_names(&connection, &changed);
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
fn album_listing_revision_upgrade_moves_on_listing_changes(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let connection = step.apply(connection);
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

/// 0140 rebuilds the catalog action log to take the undo of an artist
/// join, keeping every row, id and rowid and every index, and gives artist
/// id checks a disambiguation column, empty on carried rows. Nothing else
/// changes.
fn artist_join_undo_upgrade_keeps_the_action_log(step: UpgradeStep<'_>) {
    const ARTIST: &str = "00000000-0000-4000-8000-000000000002";
    let connection = step.pre_clone();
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
    let indexes = |connection: &Connection| {
        texts(
            connection,
            "SELECT name FROM sqlite_master WHERE type = 'index'
                 AND tbl_name = 'library_catalog_actions' ORDER BY name",
            [],
        )
    };
    let (before_actions, before_checks, before_indexes) = (
        actions(&connection),
        checks(&connection),
        indexes(&connection),
    );
    assert_eq!(before_actions.len(), 3);
    let connection = step.apply(connection);
    assert_eq!(
        actions(&connection),
        before_actions,
        "every row and rowid kept"
    );
    assert_eq!(checks(&connection), before_checks, "checks kept");
    step.assert_schema_unchanged_except(
        &connection,
        &[
            "library_catalog_actions",
            "library_identify_artist_id_checks",
        ],
    );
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

/// 0141 lets the import folder's work belong to no user: drop import jobs
/// gain their source (every carried job an upload), and a held entry may
/// have no owner and no expiry, a held file may sit in the import folder or
/// be held as unreadable. Every row keeps its id and rowid, no foreign key
/// breaks, the indexes come back, nothing else in the schema changes, and
/// the held triggers bump an owner's revision as before and no longer fail
/// on an entry of no user.
fn import_folder_upgrade_keeps_every_row(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let connection = step.apply(connection);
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

/// 0142 gives each managed file's record the release and release track
/// it was written from, NULL on carried rows, which keep their revisions.
/// Nothing else in the schema changes.
fn management_applied_release_upgrade_keeps_every_row(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
    connection
        .execute_batch(
            // The row alone, without the track it belongs to.
            "PRAGMA foreign_keys = OFF;
             INSERT INTO library_track_management_identity (local_track_id,
                 applied_album_identity_revision, applied_track_identity_revision)
             VALUES ('t1', 3, 5);",
        )
        .unwrap();
    let connection = step.apply(connection);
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
    step.assert_schema_unchanged_except_names(&connection, &["library_track_management_identity"]);
}

/// 0143 adds each person's appearance and their custom CSS saves, empty,
/// both going with their account. Every carried row stays and nothing else
/// in the schema changes.
fn appearance_upgrade_keeps_every_row(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'U', 1);
             INSERT INTO app_section_prefs (user_id, page, section_key, enabled, updated_at)
             VALUES ('u1', 'home', 'recent', 0, 2);",
        )
        .unwrap();
    let added = ["app_user_appearances", "app_custom_css_saves"];
    let carried = |connection: &Connection| {
        texts(
            connection,
            "SELECT user_id || ':' || page || ':' || section_key FROM app_section_prefs",
            [],
        )
    };
    let before_rows = carried(&connection);
    let connection = step.apply(connection);
    step.assert_schema_unchanged_except(&connection, &added);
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
fn v3_cover_paths_upgrade_moves_v2_covers(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let connection = step.apply(connection);
    step.assert_schema_unchanged(&connection);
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

/// 0147 gives each file's management record the stat revision of the file
/// a profile run last placed from the album's match, NULL on carried rows,
/// which keep every value. Nothing else in the schema changes.
fn management_written_stat_upgrade_keeps_every_row(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
    connection
        .execute_batch(
            // The row alone, without the track it belongs to.
            "PRAGMA foreign_keys = OFF;
             INSERT INTO library_track_management_state (local_track_id,
                 applied_projection_hash, written_sha256, last_outcome, row_revision)
             VALUES ('t1', 'placed', 'placed', 'succeeded', 4);",
        )
        .unwrap();
    let connection = step.apply(connection);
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
    step.assert_schema_unchanged_except_names(&connection, &["library_track_management_state"]);
}

/// 0148 gives each blocklist row the reason and detail of the check that
/// blocklisted it, NULL on carried rows, which keep every value. Nothing
/// else in the schema changes.
fn download_quarantine_reason_upgrade_keeps_every_row(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
    connection
        .execute_batch(
            "INSERT INTO download_quarantine (source, identity, release_group_mbid, reason,
                 quarantined_at)
             VALUES ('soulseek', 'peer/a.flac', 'rg-1', 'verify_failed', 5);",
        )
        .unwrap();
    let connection = step.apply(connection);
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
    step.assert_schema_unchanged_except_names(&connection, &["download_quarantine"]);
}

/// 0150 stores library entries under the web player's source name: the
/// names Subsonic and Jellyfin apps and v2 wrote become `local`, in the
/// source and in the list of sources, each name kept once in its first
/// place. Other entries and the schema stay as they were.
fn playlist_local_source_upgrade_renames_old_local_names(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let connection = step.apply(connection);
    step.assert_schema_unchanged(&connection);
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
fn display_name_chosen_upgrade_marks_only_typed_names(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let connection = step.apply(connection);
    step.assert_schema_unchanged_except_names(&connection, &["auth_users"]);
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

/// 0154 adds `library_scan_confirmed_scopes` and nullable missing/indexed
/// counts on `library_scan_failures` and `library_scan_held_scopes`. Existing
/// failure and held-scope rows survive with NULL counts, and the new table's
/// foreign keys cascade on run delete and set null on user delete.
fn confirmed_scopes_upgrade_preserves_existing_holds_and_failures(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let connection = step.apply(connection);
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

/// 0156 lets an attempt be stored under the source `deezer`. The attempts
/// table is rebuilt: every row keeps its id and rowid, the old orphan of
/// its child stays the only one, the child's key still names it, nothing
/// else in the schema changes, and the triggers still move the revisions.
fn download_attempts_deezer_upgrade_keeps_every_row(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let before_rows = rows(&connection);
    let before_table = table(&connection);
    assert_eq!(
        orphans(&connection),
        ["download_import_decisions:2:download_attempts"]
    );
    let connection = step.apply(connection);
    assert_eq!(rows(&connection), before_rows, "every row as it was");
    step.assert_schema_unchanged_except_table_ddl(&connection, &["download_attempts"]);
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
fn play_history_upgrade_plays_go_with_the_account(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let connection = step.apply(connection);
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
fn discover_feedback_upgrade_carries_every_hidden_album(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let before_resolutions = table_rows(&connection, "catalog_mbid_resolutions", "rowid, *");
    let before_users = table_rows(&connection, "auth_users", "rowid, *");
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM catalog_ignored_releases"),
        3
    );
    let connection = step.apply(connection);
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
    step.assert_schema_unchanged_except(
        &connection,
        &["catalog_ignored_releases", "catalog_discover_feedback"],
    );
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
fn discover_picks_upgrade_keeps_every_row_with_no_place(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let before: Vec<Vec<String>> = kept
        .iter()
        .map(|table| table_rows(&connection, table, "rowid, *"))
        .collect();
    let connection = step.apply(connection);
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
    step.assert_schema_unchanged_except(
        &connection,
        &[
            "request_history_requesters",
            "acquire_discovery_batches",
            "catalog_discover_feedback",
            "catalog_discover_picks",
        ],
    );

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

/// 0167 gives request batches their source and their albums a song count
/// and a request generation: every batch made before is Discover's and its
/// albums carry neither, and nothing else changes. A source outside its
/// list, a count below one and a negative generation are refused.
fn request_batch_sources_upgrade_reads_old_batches_as_discovers(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let connection = step.apply(connection);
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
    step.assert_schema_unchanged_except_names(&connection, &tables);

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

/// Upgrading an instance keeps existing sessions valid and outside the
/// replacement namespace reserved for newly connected apps.
fn app_connect_upgrade_preserves_existing_sessions(step: UpgradeStep<'_>) {
    let conn = step.pre_clone();
    conn.execute_batch(
        "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u', 'Listener', 1);
         INSERT INTO auth_tokens
             (id, user_id, token_hash, issued_at, expires_at, last_seen_at, session_kind, label)
         VALUES ('browser', 'u', 'browser-hash', 1, 100, 1, 'standard', NULL),
                ('phone',   'u', 'phone-hash',   1, 100, 1, 'companion', 'My Player');",
    )
    .unwrap();
    let conn = step.apply(conn);
    assert_eq!(
        texts(
            &conn,
            "SELECT token_hash FROM auth_tokens WHERE revoked = 0 AND app_connect_key IS NULL ORDER BY id",
            []
        ),
        ["browser-hash", "phone-hash"]
    );
}

/// 0174 fills `local_albums.primary_format` from each album's indexed
/// tracks: the most common codec (ALAC for an m4a file with a bit depth,
/// the first by name on a tie), lowercased, and NULL for an album with no
/// indexed track.
fn album_primary_format_upgrade_backfills_every_album(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let connection = step.apply(connection);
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
fn loudness_edges_upgrade_reads_old_rows_as_version_one(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let before = table_rows(&connection, "library_loudness_measurements", "rowid, *");
    let connection = step.apply(connection);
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
    step.assert_schema_unchanged_except_names(&connection, &["library_loudness_measurements"]);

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

/// 0178 rebuilds the page cache with the three kinds left. Home's rows, the
/// Daily Mixes and a Discover page of today's shape are copied with their
/// rowids; the queue deck's rows, the Top Picks memo and a Discover page
/// that would not read (from before the weekly set, naming a section that
/// left, or not JSON) are dropped. An album that only shares a gone key's
/// name keeps its page, and nothing else in the schema changes.
fn cached_page_kinds_upgrade_keeps_the_live_rows(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let connection = step.apply(connection);
    connection
        .execute_batch("PRAGMA foreign_keys = ON")
        .unwrap();
    assert_eq!(
        table_rows(&connection, "catalog_cached_pages", columns),
        kept
    );
    let table_sql = step
        .after_schema
        .iter()
        .find(|(_, name, _, _)| name == "catalog_cached_pages")
        .and_then(|(_, _, _, sql)| sql.as_deref())
        .unwrap();
    assert!(
        table_sql.contains("CHECK (page IN ('discover', 'home', 'daily_mixes'))")
            && table_sql.ends_with("STRICT"),
        "{table_sql}"
    );
    step.assert_schema_unchanged_except(&connection, &["catalog_cached_pages"]);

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
fn section_switches_upgrade_carries_each_change(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let connection = step.apply(connection);
    step.assert_schema_unchanged(&connection);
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
fn tuning_statements_upgrade_carries_every_row(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let connection = step.apply(connection);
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
fn band_links_upgrade_carries_every_fetch_row_and_path(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let connection = step.apply(connection);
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
    let after_schema = schema_rows(&connection);
    for (_, name, table, sql) in &after_schema {
        if (rebuilt.contains(&table.as_str()) || table == added) && name == table {
            assert!(
                sql.as_deref().is_some_and(|sql| sql.ends_with("STRICT")),
                "{name}: {sql:?}"
            );
        }
    }
    step.assert_schema_unchanged_except(
        &connection,
        &[
            "catalog_fact_fetches",
            "catalog_discover_candidate_paths",
            "catalog_band_links",
        ],
    );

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
fn discover_depth_upgrade_reads_everyone_as_next_door(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let connection = step.apply(connection);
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

/// 0184 adds the Daily Mixes' two tables, empty, and rebuilds the page
/// cache without its mixes memo: Home's rows and a Discover page that does
/// not name the mixes are copied with their rowids; the memo and a Discover
/// page holding the mixes in their old shape go. A person's mixes go with
/// their account, a mix's tracks with their mix, and a track is a library
/// track or a new one with its reason and album, never both.
fn daily_mixes_upgrade_adds_two_tables_and_drops_the_memo(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let connection = step.apply(connection);
    connection
        .execute_batch("PRAGMA foreign_keys = ON")
        .unwrap();
    assert_eq!(
        table_rows(&connection, "catalog_cached_pages", columns),
        kept
    );
    step.assert_schema_unchanged_except(
        &connection,
        &[
            "catalog_cached_pages",
            "catalog_mixes",
            "catalog_mix_tracks",
        ],
    );
    let after = schema_rows(&connection);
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
fn discover_app_playlists_upgrade_reads_everyone_as_on(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at)
                 VALUES ('u1', 'One', 1), ('u2', 'Two', 1);
             INSERT INTO catalog_discover_prefs (user_id, set_day, depth, updated_at)
                 VALUES ('u1', 'monday', 'far_out', 5);",
        )
        .unwrap();
    let prefs = table_rows(&connection, "catalog_discover_prefs", "rowid, *");
    let connection = step.apply(connection);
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

/// 0186 adds the 10 targeted lookup/partial indexes and drops the 9 strictly
/// redundant indexes cleanly when upgrading from 0185.
fn efficiency_indexes_upgrade_adds_targeted_and_drops_redundant(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
    let connection = step.apply(connection);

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

/// Upgrading through migration 187 drops the DELETE immutability triggers on
/// custom edition manifests and tracks so empty albums can be forgotten, while
/// keeping UPDATE immutability intact.
fn forget_empty_album_custom_editions_allows_delete_keeps_update_immutable(step: UpgradeStep<'_>) {
    let conn = step.pre_clone();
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
    let conn = step.apply(conn);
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

/// 0188 adds `sidebar_expanded` to `app_user_appearances`, defaulting existing
/// rows to 0 (collapsed), allowing 0 and 1, and refusing values outside 0/1.
fn sidebar_expanded_upgrade_defaults_existing_rows_and_checks_bounds(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'Ada', 1);
             INSERT INTO app_user_appearances
                 (user_id, theme, custom_css, custom_css_enabled, updated_at)
             VALUES ('u1', 'dark', 'a {}', 1, 10);",
        )
        .unwrap();
    let connection = step.apply(connection);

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
fn metadata_snapshots_expiry_index_upgrade_covers_prune_query(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
    let mut connection = step.apply(connection);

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
                    == "droppedneedle_library::sql::EXPIRED_METADATA_SNAPSHOT_CANDIDATES" =>
            {
                Some(one.text().to_owned())
            }
            _ => None,
        })
        .expect("EXPIRED_METADATA_SNAPSHOT_CANDIDATES must be registered");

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

fn lastfm_scrobbling_only_upgrade_strips_read_tables_and_preserves_scrobbling(
    step: UpgradeStep<'_>,
) {
    use droppedneedle_catalog::discover::models::{EvidenceSource, PickEvidence};

    let connection = step.pre_clone();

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
    let connection = step.apply(connection);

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

fn library_publish_swaps_and_sidecars_upgrade_preserves_journal_and_triggers(
    step: UpgradeStep<'_>,
) {
    let connection = step.pre_clone();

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
    let connection = step.apply(connection);
    connection
        .execute_batch("PRAGMA foreign_keys = ON;")
        .unwrap();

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

/// 0195 lets a list on rotation be Needle Drop: the rows, their playlists
/// and the one-list-a-playlist index come across unchanged, the table is
/// still STRICT, and an idea outside the list is still refused.
fn needle_drop_list_upgrade_keeps_the_rows(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let connection = step.apply(connection);
    connection
        .execute_batch("PRAGMA foreign_keys = ON")
        .unwrap();
    assert_eq!(
        table_rows(&connection, "catalog_rotation_lists", "rowid, *"),
        rows
    );
    let after_schema = schema_rows(&connection);
    let names = |schema: &[SchemaRow]| {
        let mut names: Vec<String> = schema.iter().map(|(_, name, _, _)| name.clone()).collect();
        names.sort();
        names
    };
    assert_eq!(
        names(&after_schema),
        names(step.before_schema),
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
fn year_review_include_listens_upgrade_keeps_the_rows(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1);
             INSERT INTO user_listening_prefs (user_id, scrobble_to_lastfm, updated_at)
                 VALUES ('u1', 1, 42);",
        )
        .unwrap();
    let connection = step.apply(connection);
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

/// Saved rules start empty on upgrade and leave with their owner.
fn smart_playlist_upgrade_preserves_ratings_and_cascades_rules(step: UpgradeStep<'_>) {
    let conn = step.pre_clone();
    conn.execute_batch(
        "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u', 'Listener', 1);
         INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at)
         VALUES ('u', 'track', 'track-one', 5, 1);",
    )
    .unwrap();
    let conn = step.apply(conn);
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

/// 0199 adds `track_popularity_flames` to `app_user_appearances`: a saved
/// row keeps its fields and shows every flame, and only the three choices
/// are stored.
fn track_popularity_upgrade_defaults_existing_appearance(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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

    let connection = step.apply(connection);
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
fn play_history_user_artist_upgrade_indexes_artist_plays(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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

    let connection = step.apply(connection);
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
fn multi_album_artist_ownership_upgrade_backfills_and_tracks_credits(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();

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

    let connection = step.apply(connection);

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
fn download_tasks_cleared_at_upgrade_keeps_tasks_shown(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1);
             INSERT INTO download_tasks (id, user_id, release_group_mbid, artist_name,
                 album_title, status, created_at, updated_at)
             VALUES ('t1', 'u1', 'rg-1', 'Band', 'LP', 'failed', 1, 1);",
        )
        .unwrap();

    let connection = step.apply(connection);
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

/// 0204 creates app_page_layouts and app_shared_page_layouts, seeds only users
/// who disabled Home entries in app_section_prefs (with explicit `hidden` and
/// `show_year_in_review`), leaves untouched users rowless, clears migrated
/// Home rows while keeping Discover and Sidebar rows intact, and enforces
/// CASCADE / SET NULL foreign keys.
fn upgrade_0203_to_0204_migrates_home_section_prefs_cleanly(step: UpgradeStep<'_>) {
    use droppedneedle::layouts::models::{
        BoardItem, BuiltinHomeWidget, PageLayoutDocument, WidgetWidth,
    };

    let connection = step.pre_clone();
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

    let connection = step.apply(connection);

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
    // Historical backfill predates `ListeningClock` (the 18th built-in widget,
    // appended at read time by `merge_missing_builtins`).
    assert_eq!(all_off_doc.hidden, BuiltinHomeWidget::ALL[..17].to_vec());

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
fn upgrade_0204_to_0205_keys_format_stats_by_codec(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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

    let connection = step.apply(connection);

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
fn upgrade_0205_to_0206_backfills_applied_folder_artwork_hash(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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

    let connection = step.apply(connection);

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

/// 0208 adds 12 missing indexes, drops 8 dead/redundant indexes, narrows
/// `idx_local_tracks_recording_lower` to a partial index on non-NULL values,
/// and puts every companion query onto its index.
fn efficiency_indexes_wave_upgrade_plans_and_index_deltas(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();

    let connection = step.apply(connection);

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
fn trigger_guards_and_perf_upgrade_keeps_parity_and_skips_noops(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
    let connection = step.apply(connection);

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
fn local_track_isrcs_upgrade_backfills_triggers_and_seeks_covering_index(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();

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

    let connection = step.apply(connection);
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

/// Release-date indexes can be added to a populated library, normalizing
/// malformed month/day fragments and replacing `idx_local_albums_latest_release`.
fn original_release_sort_upgrade_keeps_existing_album_dates(step: UpgradeStep<'_>) {
    let conn = step.pre_clone();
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
    let conn = step.apply(conn);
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

/// The backfill and triggers agree with history through insert, retarget,
/// track move, detach, single delete, and account removal.
fn server_play_counts_upgrade_and_keep_in_step_with_history(step: UpgradeStep<'_>) {
    let conn = step.pre_clone();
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
    let conn = step.apply(conn);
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

/// 0213 adds one unread column: a request asked before it keeps its task
/// and its ordinary place in the download queue.
fn direct_track_order_upgrade_keeps_requests_in_order(step: UpgradeStep<'_>) {
    let conn = step.pre_clone();
    conn.execute_batch(
        "INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, artist_name, \
             album_title, requested_at, status, download_task_id, request_kind) \
         VALUES ('track:example', 'example', 'Example', 'Single', 0, 'downloading', \
             'existing', 'track')",
    )
    .unwrap();
    let conn = step.apply(conn);
    assert_eq!(
        scalar(
            &conn,
            "SELECT count(*) FROM request_history \
             WHERE direct_at IS NULL AND download_task_id = 'existing'"
        ),
        1
    );
}

/// 0214 adds the kind of thing a share was made from: a share made before
/// keeps its row and reads as songs picked in an app.
fn share_kind_upgrade_keeps_shares_as_picked_songs(step: UpgradeStep<'_>) {
    let conn = step.pre_clone();
    conn.execute_batch(
        "INSERT INTO auth_users (id, display_name, role, created_at) \
             VALUES ('u1', 'One', 'trusted', 1); \
         INSERT INTO compat_shares (user_id, description, created_at, expires_at) \
             VALUES ('u1', 'Old', 1, 2)",
    )
    .unwrap();
    let conn = step.apply(conn);
    assert_eq!(
        scalar(
            &conn,
            "SELECT count(*) FROM compat_shares WHERE kind IS NULL AND description = 'Old'"
        ),
        1
    );
}

/// 0216 adds guest columns and the guest token index: a live Jam keeps its
/// people and songs, a person is an account or a guest (never both or
/// neither), a token is never used twice, and deleting the host leaves
/// nothing in the three tables.
fn jam_guests_upgrade_keeps_live_jams_and_holds_guest_rules(step: UpgradeStep<'_>) {
    let conn = step.pre_clone();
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

    let conn = step.apply(conn);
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

/// 0217 adds `members_steer`: a live Jam defaults to off (0) and any value
/// outside 0..=1 is refused.
fn jam_members_steer_upgrade_defaults_off_and_checks_bool(step: UpgradeStep<'_>) {
    let conn = step.pre_clone();
    conn.execute_batch(
        "INSERT INTO auth_users (id, display_name, created_at) VALUES ('host', 'Host', 1);
         INSERT INTO catalog_jams (id, host_user_id, name, playing_json, created_at, expires_at)
             VALUES ('j1', 'host', 'Party', '{}', 1, 100);",
    )
    .unwrap();

    let conn = step.apply(conn);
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
fn split_joined_genres_upgrade_splits_local_rows_and_drops_legacy_objects(step: UpgradeStep<'_>) {
    let conn = step.pre_clone();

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

    let conn = step.apply(conn);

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

/// 0219 adds optimistic revision tracking and time-bounded create-retry
/// receipts: existing smart playlists keep their rows at revision 1, deleted
/// playlists leave tombstones via ON DELETE SET NULL, and pruning uses the
/// partial expiry index.
fn smart_playlist_sync_upgrade_keeps_rules_and_indexes_tombstones(step: UpgradeStep<'_>) {
    let conn = step.pre_clone();
    conn.execute_batch(
        "INSERT INTO auth_users (id, display_name, role, created_at) VALUES ('u', 'Listener', 'trusted', 1);
         INSERT INTO catalog_smart_playlists (id, user_id, name, min_rating) VALUES ('p', 'u', 'Liked', 4);",
    )
    .unwrap();

    let conn = step.apply(conn);
    conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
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
fn smart_playlist_rules_upgrade_preserves_fks_and_converts_min_rating(step: UpgradeStep<'_>) {
    let conn = step.pre_clone();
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

    let conn = step.apply(conn);
    conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();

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

/// 0221 keys live-event cursors and resolutions by source and admits
/// 'jambase' across all four source-keyed tables in one pass: existing
/// cursors copy only to sources that already held resolution or feed data
/// for that artist, TM and Skiddle resolutions fold into the unified pair,
/// old tables drop, foreign keys stay clean, and both feed indexes survive.
fn live_event_providers_upgrade_keys_cursor_and_resolutions_by_source(step: UpgradeStep<'_>) {
    let conn = step.pre_clone();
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

    let conn = step.apply(conn);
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
fn track_recordings_upgrade_follows_the_rule(step: UpgradeStep<'_>) {
    const REC_A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
    const REC_B: &str = "AAAAAAAA-0000-4000-8000-000000000002";
    const REC_C: &str = "aaaaaaaa-0000-4000-8000-000000000003";
    let conn = step.pre_clone();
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

    let conn = step.apply(conn);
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
fn shared_recording_ratings_upgrade_keeps_the_invariant(step: UpgradeStep<'_>) {
    const A: &str = "aaaaaaaa-0000-4000-8000-00000000000a";
    const B: &str = "aaaaaaaa-0000-4000-8000-00000000000b";
    const C: &str = "aaaaaaaa-0000-4000-8000-00000000000c";
    const D: &str = "aaaaaaaa-0000-4000-8000-00000000000d";
    const E: &str = "aaaaaaaa-0000-4000-8000-00000000000e";
    const X: &str = "aaaaaaaa-0000-4000-8000-00000000000f";
    let conn = step.pre_clone();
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

    let conn = step.apply(conn);
    conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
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

/// 0224 adds `approved_by` and its partial index on `auth_tokens`: existing
/// sessions keep `approved_by = NULL`, the CHECK constraint rejects setting
/// `approved_by` on non-App-Connect or self-referencing rows, and revoking a
/// session's children uses `idx_auth_tokens_approved_by` with no table scan.
fn app_connect_in_app_approval_upgrade_keeps_sessions_and_indexes_children(step: UpgradeStep<'_>) {
    let conn = step.pre_clone();
    conn.execute_batch(
        "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u', 'Listener', 1);
         INSERT INTO auth_tokens
             (id, user_id, token_hash, issued_at, expires_at, last_seen_at, session_kind, label, app_connect_key)
         VALUES ('browser', 'u', 'browser-hash', 1, 100, 1, 'standard', NULL, NULL),
                ('manual',  'u', 'manual-hash',  1, 100, 1, 'companion', 'Script', NULL),
                ('phone',   'u', 'phone-hash',   1, 100, 1, 'companion', 'App · Phone', 'app/Phone');",
    )
    .unwrap();

    let conn = step.apply(conn);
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

/// 0229 gives every account the whole library with adds never waiting, has
/// everyone on a request still to be met and each watching watch's owner
/// wait for it as of their own ask (`acquire_album_waits`), and adds each
/// person's library (`library_user_albums`) empty, with its three
/// indexes and the trigger that carries `added` rows along with a song
/// moving to another album.
/// The trigger never writes over a removal and never carries an ask; rows
/// go with their account and their album; a bad mode, flag or state is
/// refused.
fn per_user_libraries_upgrade_keeps_everyone_whole_and_follows_songs(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let connection = step.apply(connection);
    let after = schema_rows(&connection);
    let changed = |rows: &[SchemaRow], others: &[SchemaRow]| {
        rows.iter()
            .filter(|row| !others.contains(row))
            .map(|(kind, name, _, _)| format!("{kind} {name}"))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        changed(step.before_schema, &after),
        ["table auth_users"],
        "only the table gaining columns changes"
    );
    assert_eq!(
        changed(&after, step.before_schema),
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
fn holdings_write_perf_upgrade_drops_trigger_and_widens_album_index(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let connection = step.apply(connection);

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
                if one.name() == "droppedneedle_library::holdings::sql::PEOPLE_ON" =>
            {
                Some(one.text().to_owned())
            }
            _ => None,
        })
        .expect("PEOPLE_ON must be registered");
    let latest = migrated();
    let plan: Vec<String> = latest
        .prepare(&format!("EXPLAIN QUERY PLAN {follow_sql}"))
        .unwrap()
        .query_map(rusqlite::params!["a", "b"], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(
        plan.iter()
            .any(|line| line.contains("COVERING INDEX idx_library_user_albums_album")),
        "PEOPLE_ON must use covering index: {plan:?}"
    );
    let kept = texts(
        &connection,
        "SELECT user_id || ' ' || local_album_id || ' ' || state || ' ' || changed_at
         FROM library_user_albums",
        [],
    );
    assert_eq!(kept, ["u1 a added 5"]);
}

/// 0231 adds `idx_library_user_albums_removed` and `library_user_stats`,
/// backfills it from `library_user_albums`, keeps its revision advancing,
/// and stays in exact parity across real `holdings` writers (including
/// set-based `LAND_MANY` matching single-row `LAND`).
fn library_user_stats_upgrade_and_triggers_match_holdings(step: UpgradeStep<'_>) {
    use droppedneedle_auth::{LibraryMode, LibrarySetting, Principal, Role};
    use droppedneedle_library::holdings::{self, Holder, Placed, Wants};

    let connection = step.pre_clone();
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
    let connection = step.apply(connection);
    let after_schema = schema_rows(&connection);
    let changed = |rows: &[SchemaRow], others: &[SchemaRow]| {
        rows.iter()
            .filter(|row| !others.contains(row))
            .map(|(kind, name, _, _)| format!("{kind} {name}"))
            .collect::<Vec<_>>()
    };
    assert!(
        changed(step.before_schema, &after_schema).is_empty(),
        "0231 changes no existing schema object"
    );
    assert_eq!(
        changed(&after_schema, step.before_schema),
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

    // The writers need the whole schema (0245 keeps single songs).
    let connection = migrate(connection, &Chain::new(MIGRATIONS, None)).unwrap();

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
    let batch = ["a1", "a2", "a3", "a4", "a5"].map(|album| Placed {
        album: album.to_owned(),
        tracks: Vec::new(),
    });
    let u3_holder = [Holder {
        user_id: "u3".to_owned(),
        approval: true,
        asked_at: 300,
        wants: Wants::Album,
        pressed_at: None,
    }];
    let u4_holder = [Holder {
        user_id: "u4".to_owned(),
        approval: true,
        asked_at: 300,
        wants: Wants::Album,
        pressed_at: None,
    }];
    // Single-row loop on u3 vs set-based LAND_MANY on u4.
    let u3_rev = revision_of(&connection, "u3").unwrap();
    for placed in &batch {
        holdings::land(&connection, std::slice::from_ref(placed), &u3_holder, 600).unwrap();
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

    connection
        .execute(
            "UPDATE local_tracks SET local_album_id = 'a5' WHERE local_album_id = 'a1'",
            [],
        )
        .unwrap();
    holdings::follow_moved_albums(&connection).unwrap();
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

/// 0232 adds `local_albums.indexed_track_count`, backfills it from indexed
/// tracks, and keeps it and `has_indexed_track` equal to recomputed source
/// counts inside `trg_user_album_plays_track_{insert,delete,update}` with zero
/// new tables or triggers.
fn album_indexed_track_count_upgrade_and_triggers_match_tracks(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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
    let connection = step.apply(connection);
    let after_schema = schema_rows(&connection);
    let object_names = |rows: &[SchemaRow]| -> Vec<String> {
        rows.iter()
            .map(|(kind, name, _, _)| format!("{kind} {name}"))
            .collect()
    };
    assert_eq!(
        object_names(&after_schema),
        object_names(step.before_schema),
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

/// 0234 widens `catalog_smart_playlists.sort` for random and personal
/// orders while preserving rows, rowids, revisions, rules JSON and 0219's
/// create receipts. The rebuilt schema matches a fresh migration and the
/// foreign-keys-off guard refuses running inside a transaction.
fn smart_playlist_sorts_upgrade_keeps_rows_and_creates(step: UpgradeStep<'_>) {
    let at = step.at;
    let conn = step.pre_clone();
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

    let conn = step.apply_and_match_schema(conn);
    conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();

    let before = step.before_schema;
    let after = step.after_schema;
    assert_eq!(
        before.len(),
        after.len(),
        "0234 adds or drops no schema row"
    );
    let changed: Vec<_> = before
        .iter()
        .zip(after)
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
    let guarded = step.pre_clone();
    guarded
        .execute_batch("PRAGMA foreign_keys = ON; BEGIN IMMEDIATE;")
        .unwrap();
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

/// 0235 adds `include_smart_playlists`: a saved choice keeps its public
/// switch and reads on (1); any value outside 0..=1 is refused.
fn compat_smart_playlists_switch_upgrade_defaults_on_and_checks_bool(step: UpgradeStep<'_>) {
    let conn = step.pre_clone();
    conn.execute_batch(
        "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'U', 1);
         INSERT INTO compat_user_settings (user_id, include_public_playlists) VALUES ('u1', 1);",
    )
    .unwrap();
    let conn = step.apply(conn);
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
fn css_themes_upgrade_keeps_appearance_rows(step: UpgradeStep<'_>) {
    let conn = step.pre_clone();
    conn.execute_batch(
        "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'U', 1);
         INSERT INTO auth_users (id, display_name, created_at) VALUES ('u2', 'V', 2);
         INSERT INTO app_user_appearances (user_id, theme, custom_css, updated_at)
             VALUES ('u1', 'dark', 'a { color: red; }', 3);
         INSERT INTO app_custom_css_saves (user_id, css, saved_at)
             VALUES ('u1', 'a { color: red; }', 4);",
    )
    .unwrap();
    let conn = step.apply(conn);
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
fn css_theme_sharing_upgrade_keeps_phase_one_themes_private(step: UpgradeStep<'_>) {
    let conn = step.pre_clone();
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
    let conn = step.apply(conn);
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
fn playlist_track_batches_upgrade_rebuilds_items_and_keeps_rows(step: UpgradeStep<'_>) {
    let conn = step.pre_clone();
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

    let conn = step.apply_and_match_schema(conn);
    conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();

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

/// 0239 adds nullable `sample_rate`, `bit_depth`, and `bit_rate` columns to
/// `acquire_held_files`: pre-migration rows survive with NULL specs and new
/// inserts store integer audio properties.
fn held_audio_specs_upgrade_preserves_existing_rows(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1);
             INSERT INTO acquire_held_entries (id, user_id, origin, group_key, state, created_at, expires_at)
             VALUES (1, 'u1', 'download', 'album:rg-1', 'held', 100, 200);
             INSERT INTO acquire_held_files (id, entry_id, root, path, original_name, file_format, source, reason, state, created_at)
             VALUES (10, 1, 'held', '10.flac', '01.flac', 'flac', 'soulseek', 'weak_match', 'held', 100);",
        )
        .unwrap();

    let connection = step.apply(connection);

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
fn notifications_upgrade_and_checks(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u1', 'One', 1);",
        )
        .unwrap();

    let connection = step.apply_and_match_schema(connection);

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
fn held_tags_unsupported_upgrade_preserves_rows_and_accepts_reason(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();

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

    let connection = step.apply_and_match_schema(connection);

    // Pre-0241 row survives with all columns, including file stats and 0239 audio specs.
    type HeldFileRow = (
        String,
        String,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
    );
    let pre: HeldFileRow = connection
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
fn playlist_missing_album_index_upgrade_creates_partial_index(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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

    let connection = step.apply_and_match_schema(connection);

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
fn import_request_batches_upgrade_widens_source_check_and_keeps_rows(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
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

    let connection = step.apply_and_match_schema(connection);
    connection
        .execute_batch("PRAGMA foreign_keys = ON")
        .unwrap();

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
fn upgrade_0243_to_0244_and_explain_plans(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();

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

    let connection = step.apply_and_match_schema(connection);
    connection
        .execute_batch("PRAGMA foreign_keys = ON")
        .unwrap();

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

/// Upgrading `0244 -> 0245` is strictly index-only (+11 created, -6 dropped,
/// +5 net): every table, column, trigger, and view stays identical, all 11
/// new narrow/partial indexes exist with their predicates, and all 6 dead or
/// shadowed indexes are gone.
fn upgrade_0244_to_0245_overhaul_indexes(step: UpgradeStep<'_>) {
    let before_non_index: Vec<_> = step
        .before_schema
        .iter()
        .filter(|(kind, _, _, _)| kind != "index")
        .cloned()
        .collect();
    let before_index_count = step
        .before_schema
        .iter()
        .filter(|(kind, _, _, _)| kind == "index")
        .count();

    let connection = step.apply_and_match_schema(step.pre_clone());

    let after_schema = schema_rows(&connection);
    let after_non_index: Vec<_> = after_schema
        .iter()
        .filter(|(kind, _, _, _)| kind != "index")
        .cloned()
        .collect();
    assert_eq!(
        after_non_index, before_non_index,
        "0245 must be strictly index-only (no table, trigger, or view changes)"
    );
    let after_index_count = after_schema
        .iter()
        .filter(|(kind, _, _, _)| kind == "index")
        .count();
    assert_eq!(
        after_index_count,
        before_index_count + 5,
        "0245 must have +11 created, -6 dropped = +5 net indexes"
    );

    let index_sql: BTreeMap<String, String> = connection
        .prepare("SELECT name, COALESCE(sql, '') FROM sqlite_master WHERE type = 'index'")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();

    for (added, required_fragment) in [
        (
            "idx_download_tasks_rgmbid_lower",
            "WHERE release_group_mbid != ''",
        ),
        (
            "idx_download_tasks_landed_recent",
            "WHERE status IN ('completed', 'partial') AND release_group_mbid != ''",
        ),
        (
            "idx_download_tasks_unsettled_shown",
            "WHERE cleared_at IS NULL AND status IN ('failed', 'partial')",
        ),
        (
            "idx_download_tasks_shown_settled",
            "ON download_tasks(user_id, status, id)",
        ),
        (
            "idx_download_tasks_upgrade_created",
            "WHERE origin = 'upgrade'",
        ),
        (
            "idx_local_tracks_embedded_artist_lower",
            "WHERE embedded_artist_mbid IS NOT NULL",
        ),
        (
            "idx_local_tracks_embedded_album_artist_lower",
            "WHERE embedded_album_artist_mbid IS NOT NULL",
        ),
        (
            "idx_identify_jobs_finished_updated",
            "WHERE state IN ('succeeded', 'failed', 'attention')",
        ),
        (
            "idx_library_publish_journal_import_source",
            "WHERE source_sha256 IS NOT NULL",
        ),
        (
            "idx_library_publish_operations_created",
            "ON library_publish_operations(created_at)",
        ),
        (
            "idx_catalog_playlist_tracks_local_cover",
            "substr(cover_url, 1, 23) = '/api/v3/library/albums/'",
        ),
    ] {
        let ddl = index_sql
            .get(added)
            .unwrap_or_else(|| panic!("expected index {added} to exist after 0245"));
        assert!(
            ddl.contains(required_fragment),
            "index {added} missing expected clause `{required_fragment}`: {ddl}"
        );
    }

    for dropped in [
        "idx_download_activity_landed",
        "idx_local_track_identity_release_track",
        "idx_local_track_identity_recording",
        "idx_local_tracks_recording",
        "idx_local_album_identity_release",
        "idx_local_album_identity_rg",
    ] {
        assert!(
            !index_sql.contains_key(dropped),
            "expected dead/shadowed index {dropped} to be dropped by 0245"
        );
    }
}

/// Upgrading `0245 -> 0246` adds nullable `scheduled_for TEXT` with ISO
/// `YYYY-MM-DD` CHECK and partial index `idx_request_history_scheduled`
/// while preserving existing `request_history` rows with `scheduled_for = NULL`.
/// Verifies `EXPLAIN QUERY PLAN` for scheduled-request and upcoming-feed
/// statements BOTH without `sqlite_stat1` (fresh install) and with
/// `sqlite_stat1` (post-`ANALYZE`).
fn upgrade_0245_to_0246_scheduled_requests(step: UpgradeStep<'_>) {
    let pre = step.pre_clone();
    pre.execute_batch(
        "PRAGMA foreign_keys = ON;
         INSERT INTO auth_users (id, display_name, role, created_at)
           VALUES ('u1', 'Ada', 'admin', 1000);
         INSERT INTO request_history (
           musicbrainz_id_lower, musicbrainz_id, artist_name, album_title,
           requested_at, status, monitor_artist, auto_download_artist,
           user_id, requested_by_name, request_kind, dispatch_authorized,
           generation, origin
         ) VALUES (
           'rg-existing', 'rg-existing', 'Artist', 'Existing Album',
           1000, 'pending', 0, 0, 'u1', 'Ada', 'album', 1, 1, 'user'
         );
         INSERT INTO acquire_followed_artists (
           user_id, artist_mbid_lower, artist_mbid, artist_name,
           auto_download, followed_at, updated_at
         ) VALUES ('u1', 'ar-1', 'ar-1', 'Artist', 0, 1000, 1000);
         INSERT INTO acquire_new_release_feed (
           release_group_mbid_lower, release_group_mbid, artist_mbid_lower,
           artist_name, title, primary_type, first_release_date, discovered_at
         ) VALUES (
           'rg-future', 'rg-future', 'ar-1', 'Artist', 'Future Album',
           'Album', '2027-10-16', 2000
         );",
    )
    .unwrap();

    let connection = step.apply_and_match_schema(pre);

    // Existing row preserved with scheduled_for = NULL.
    let existing_sched: Option<String> = connection
        .query_row(
            "SELECT scheduled_for FROM request_history WHERE musicbrainz_id_lower = 'rg-existing'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(existing_sched, None);

    // CHECK rejects partial/malformed dates and accepts valid YYYY-MM-DD.
    for bad in ["2026-10", "bad", "2026/10/16", "20261016", ""] {
        let err = connection
            .execute(
                "UPDATE request_history SET scheduled_for = ?1 \
                 WHERE musicbrainz_id_lower = 'rg-existing'",
                [bad],
            )
            .expect_err("CHECK must reject malformed scheduled_for");
        assert!(
            matches!(err, rusqlite::Error::SqliteFailure(_, _)),
            "unexpected error for {bad:?}: {err:?}"
        );
    }
    connection
        .execute(
            "INSERT INTO request_history (
               musicbrainz_id_lower, musicbrainz_id, artist_name, album_title,
               requested_at, status, monitor_artist, auto_download_artist,
               user_id, requested_by_name, request_kind, dispatch_authorized,
               generation, origin, scheduled_for
             ) VALUES (
               'rg-sched', 'rg-sched', 'Artist', 'Scheduled Album',
               2000, 'queued', 0, 0, 'u1', 'Ada', 'album', 1, 1, 'user', '2027-10-16'
             )",
            [],
        )
        .unwrap();

    let assert_plans = |conn: &rusqlite::Connection, phase: &str| {
        let plan_of = |sql: &str| -> Vec<String> {
            conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap()
                .query_map([], |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };

        let next_sched = plan_of(
            "SELECT MIN(scheduled_for) FROM request_history \
             INDEXED BY idx_request_history_scheduled \
             WHERE scheduled_for IS NOT NULL AND status = 'queued' AND download_task_id IS NULL",
        );
        assert!(
            next_sched
                .iter()
                .any(|l| l.contains("idx_request_history_scheduled")),
            "[{phase}] NEXT_SCHEDULED_DATE must use idx_request_history_scheduled: {next_sched:?}"
        );
        assert!(
            next_sched
                .iter()
                .all(|l| !l.contains("SCAN") && !l.contains("TEMP B-TREE")),
            "[{phase}] NEXT_SCHEDULED_DATE must not scan or use temp B-tree: {next_sched:?}"
        );

        let due_sched = plan_of(
            "SELECT rh.musicbrainz_id_lower FROM request_history rh \
             INDEXED BY idx_request_history_scheduled \
             WHERE rh.scheduled_for IS NOT NULL AND rh.scheduled_for <= '2027-10-16' \
               AND rh.status = 'queued' AND rh.download_task_id IS NULL \
             ORDER BY rh.scheduled_for, rh.requested_at, rh.musicbrainz_id_lower LIMIT 50",
        );
        assert!(
            due_sched
                .iter()
                .any(|l| l.contains("idx_request_history_scheduled")),
            "[{phase}] DUE_SCHEDULED must use idx_request_history_scheduled: {due_sched:?}"
        );
        assert!(
            due_sched
                .iter()
                .all(|l| !l.contains("SCAN") && !l.contains("TEMP B-TREE")),
            "[{phase}] DUE_SCHEDULED must not scan or use temp B-tree: {due_sched:?}"
        );

        let upcoming_page = plan_of(
            "SELECT n.release_group_mbid, n.title FROM acquire_new_release_feed n \
             INDEXED BY idx_acquire_new_release_feed_date \
             CROSS JOIN acquire_followed_artists f \
               ON f.artist_mbid_lower = n.artist_mbid_lower AND f.user_id = 'u1' \
             WHERE n.first_release_date > '2026-12-27' \
             ORDER BY n.first_release_date ASC, n.discovered_at DESC LIMIT 20 OFFSET 0",
        );
        assert!(
            upcoming_page
                .iter()
                .any(|l| l.contains("idx_acquire_new_release_feed_date")),
            "[{phase}] UPCOMING_FEED_PAGE must use idx_acquire_new_release_feed_date: {upcoming_page:?}"
        );
        assert!(
            upcoming_page.iter().all(|l| !l.contains("SCAN")),
            "[{phase}] UPCOMING_FEED_PAGE must not table-scan: {upcoming_page:?}"
        );
    };

    // Phase 1: fresh install WITHOUT sqlite_stat1.
    assert_plans(&connection, "without sqlite_stat1");

    // Phase 2: post-ANALYZE WITH sqlite_stat1.
    connection.execute_batch("ANALYZE;").unwrap();
    assert_plans(&connection, "with sqlite_stat1");
}

fn upgrade_0246_to_0247_audio_forensics(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
    // Seed a pre-0247 v2 loudness row and a pre-0247 held file row.
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES ('u-247', 'Ada', 1000); \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id, grouping_source, created_at, updated_at) \
             VALUES ('alb-247', 'root-247', 'k-247', 'Album 247', 'album 247', '00000000-0000-4000-8000-000000000002', 'automatic', 1000, 1000); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title, album_title_folded, file_format, ingest_source, imported_at, membership_source) \
             VALUES ('trk-247', 'alb-247', 'root-247', '/music-247/01.flac', '01.flac', 'h-247', 1000000, 1000, 'rev-247', 'Track 1', 'track 1', 'Album 247', 'album 247', 'flac', 'scan', 1000, 'automatic'); \
             INSERT INTO library_loudness_measurements (local_track_id, stat_revision, outcome, peak, blocks, measured_at, sound_start_ms, fade_start_ms, sound_end_ms, measure_version) \
             VALUES ('trk-247', 'rev-247', 'measured', 0.9, X'01', 2000, 100, 190000, 200000, 2); \
             INSERT INTO acquire_held_entries (id, user_id, origin, group_key, state, created_at, expires_at) \
             VALUES (247, 'u-247', 'upload', 'upload:247', 'held', 1000, 2000); \
             INSERT INTO acquire_held_files (id, entry_id, root, path, original_name, file_format, source, reason, state, created_at) \
             VALUES (2470, 247, 'drop', 'sub/01.flac', '01.flac', 'flac', 'upload', 'corrupt', 'held', 1000);",
        )
        .unwrap();

    let connection = step.apply_and_match_schema(connection);

    // Existing v2 loudness row survives with NULL forensic columns.
    let (ver, dr, wf): (i64, Option<f64>, Option<Vec<u8>>) = connection
        .query_row(
            "SELECT measure_version, dr_score, waveform FROM library_loudness_measurements WHERE local_track_id = 'trk-247'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!((ver, dr, wf), (2, None, None));

    // Existing held file survives rebuild with NULL forensic scalars.
    let (reason, f_dr): (String, Option<f64>) = connection
        .query_row(
            "SELECT reason, forensic_dr_score FROM acquire_held_files WHERE id = 2470",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(reason, "corrupt");
    assert_eq!(f_dr, None);

    // CHECKs reject cross-outcome violations and oversized waveforms.
    assert!(
        connection
            .execute(
                "UPDATE library_loudness_measurements SET unmeasurable_reason = 'truncated' WHERE local_track_id = 'trk-247'",
                [],
            )
            .is_err(),
        "unmeasurable_reason must be rejected when outcome = 'measured'"
    );
    assert!(
        connection
            .execute(
                "UPDATE library_loudness_measurements SET dr_score = 75.0 WHERE local_track_id = 'trk-247'",
                [],
            )
            .is_err(),
        "dr_score > 60 must be rejected"
    );
    assert!(
        connection
            .execute(
                "UPDATE library_loudness_measurements SET waveform = ?1 WHERE local_track_id = 'trk-247'",
                [vec![1u8; 257]],
            )
            .is_err(),
        "waveform > 256 bytes must be rejected"
    );

    // Valid v3 update succeeds.
    connection
        .execute(
            "UPDATE library_loudness_measurements SET measure_version = 3, dr_score = 11.4, \
             lra_lu = 7.2, true_peak_dbtp = -0.3, flac_md5_status = 'pass', \
             transcode_verdict = 'clean', spectral_cutoff_hz = 21500, transcode_confidence = 0.0, \
             bit_depth_padded = 0, effective_bit_depth = 24, waveform = ?1 \
             WHERE local_track_id = 'trk-247'",
            [vec![128u8; 80]],
        )
        .unwrap();

    // New held reasons and forensic scalars succeed.
    connection
        .execute(
            "INSERT INTO acquire_held_files (id, entry_id, root, path, original_name, file_format, source, reason, state, created_at, forensic_dr_score, forensic_existing_dr_score, forensic_cutoff_hz, forensic_confidence, forensic_md5_mismatch) \
             VALUES (2471, 247, 'drop', 'sub/02.flac', '02.flac', 'flac', 'upload', 'suspect_transcode', 'held', 1001, NULL, NULL, 16000, 0.91, 0), \
                    (2472, 247, 'drop', 'sub/03.flac', '03.flac', 'flac', 'upload', 'lower_dynamic_range', 'held', 1002, 5.8, 12.1, NULL, NULL, NULL)",
            [],
        )
        .unwrap();

    // Verify all 6 new indexes work cleanly with and without sqlite_stat1.
    let assert_plans = |conn: &rusqlite::Connection, phase: &str| {
        let plan_of = |sql: &str| -> Vec<String> {
            conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap()
                .query_map([], |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        let p_ver = plan_of(
            "SELECT COUNT(*) FROM library_loudness_measurements \
             INDEXED BY idx_loudness_version_outcome \
             WHERE measure_version >= 3 AND outcome = 'measured'",
        );
        assert!(
            p_ver
                .iter()
                .any(|l| l.contains("idx_loudness_version_outcome")),
            "[{phase}] backfill progress must use idx_loudness_version_outcome: {p_ver:?}"
        );
        for (idx, pred) in [
            (
                "idx_loudness_issues_corrupt_md5",
                "m.flac_md5_status = 'fail'",
            ),
            (
                "idx_loudness_issues_unmeasurable",
                "m.outcome = 'unmeasurable'",
            ),
            (
                "idx_loudness_issues_transcode",
                "m.transcode_verdict = 'suspect'",
            ),
            ("idx_loudness_issues_padded", "m.bit_depth_padded = 1"),
        ] {
            let p = plan_of(&format!(
                "SELECT m.local_track_id FROM library_loudness_measurements m INDEXED BY {idx} \
                 CROSS JOIN local_tracks t ON t.id = m.local_track_id \
                 WHERE {pred} AND +t.availability = 'indexed' AND m.stat_revision = t.stat_revision \
                 ORDER BY m.measured_at DESC, m.local_track_id DESC LIMIT 50"
            ));
            assert!(
                p.iter().any(|l| l.contains(idx)),
                "[{phase}] must use {idx}: {p:?}"
            );
            assert!(
                p.iter()
                    .all(|l| !l.contains("SCAN local_tracks") && !l.contains("TEMP B-TREE")),
                "[{phase}] {idx} must not scan local_tracks or temp B-tree: {p:?}"
            );
        }
        let p_fail = plan_of(
            "SELECT e.local_track_id, COUNT(*), MAX(e.ended_at) \
             FROM media_playback_events e INDEXED BY idx_media_playback_events_failed_track \
             WHERE e.ended_by = 'failed' AND e.local_track_id IS NOT NULL \
             GROUP BY e.local_track_id",
        );
        assert!(
            p_fail
                .iter()
                .any(|l| l.contains("idx_media_playback_events_failed_track")),
            "[{phase}] failed playback radar must use idx_media_playback_events_failed_track: {p_fail:?}"
        );
    };
    assert_plans(&connection, "without sqlite_stat1");
    connection.execute_batch("ANALYZE;").unwrap();
    assert_plans(&connection, "with sqlite_stat1");
}

fn upgrade_0247_to_0248_mastering_lab_v2(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON; \
             INSERT INTO auth_users (id, display_name, created_at) VALUES ('u-248', 'Ada', 1000); \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id, grouping_source, created_at, updated_at) \
             VALUES ('alb-248', 'root-248', 'k-248', 'Album 248', 'album 248', '00000000-0000-4000-8000-000000000002', 'automatic', 1000, 1000); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title, album_title_folded, file_format, ingest_source, imported_at, membership_source) \
             VALUES ('trk-248', 'alb-248', 'root-248', '/music-248/01.flac', '01.flac', 'h-248', 1000000, 1000, 'rev-248', 'Track 1', 'track 1', 'Album 248', 'album 248', 'flac', 'scan', 1000, 'automatic'); \
             INSERT INTO library_loudness_measurements (local_track_id, stat_revision, outcome, peak, blocks, measured_at, measure_version, dr_score, lra_lu, true_peak_dbtp, flac_md5_status, transcode_verdict) \
             VALUES ('trk-248', 'rev-248', 'measured', 0.9, X'01', 2000, 3, 12.5, 8.0, -0.5, 'pass', 'clean'); \
             INSERT INTO acquire_held_entries (id, user_id, origin, group_key, state, created_at, expires_at) \
             VALUES (248, 'u-248', 'upload', 'upload:248', 'held', 1000, 2000); \
             INSERT INTO acquire_held_files (id, entry_id, root, path, original_name, file_format, source, reason, state, created_at) \
             VALUES (2480, 248, 'drop', 'sub/01.flac', '01.flac', 'flac', 'upload', 'suspect_transcode', 'held', 1000); \
             INSERT INTO catalog_smart_playlists (rowid, id, user_id, name, revision, rules_json, sort, sort_order, item_limit) \
             VALUES (42, 'sp-248', 'u-248', 'Dynamic Masters', 3, '{\"match\":\"all\",\"rules\":[]}', 'rating', 'desc', 50); \
             INSERT INTO catalog_smart_playlist_creates (user_id, idempotency_key, request_hash, playlist_id, created_at) \
             VALUES ('u-248', 'k-248', 'hash-248', 'sp-248', 1000);",
        )
        .unwrap();

    let connection = step.apply_and_match_schema(connection);
    connection
        .execute_batch("PRAGMA foreign_keys = ON;")
        .unwrap();

    // Existing rows survive with NULL new columns and preserved rowid / FK references.
    let (sp_rowid, sp_sort, sp_rev): (i64, String, i64) = connection
        .query_row(
            "SELECT rowid, sort, revision FROM catalog_smart_playlists WHERE id = 'sp-248'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!((sp_rowid, sp_sort.as_str(), sp_rev), (42, "rating", 3));
    let linked_sp: Option<String> = connection
        .query_row(
            "SELECT playlist_id FROM catalog_smart_playlist_creates WHERE idempotency_key = 'k-248'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(linked_sp.as_deref(), Some("sp-248"));

    // dynamic_range sort is now accepted; unknown sort stays rejected.
    connection
        .execute(
            "UPDATE catalog_smart_playlists SET sort = 'dynamic_range' WHERE id = 'sp-248'",
            [],
        )
        .unwrap();
    assert!(
        connection
            .execute(
                "UPDATE catalog_smart_playlists SET sort = 'not_a_sort' WHERE id = 'sp-248'",
                [],
            )
            .is_err()
    );

    // spectral_profile <= 68 bytes and plr_db range checks work on both tables.
    assert!(
        connection
            .execute(
                "UPDATE library_loudness_measurements SET spectral_profile = ?1 WHERE local_track_id = 'trk-248'",
                [vec![100u8; 69]],
            )
            .is_err()
    );
    assert!(
        connection
            .execute(
                "UPDATE acquire_held_files SET spectral_profile = ?1 WHERE id = 2480",
                [vec![100u8; 69]],
            )
            .is_err()
    );
    connection
        .execute(
            "UPDATE library_loudness_measurements SET spectral_profile = ?1, plr_db = 13.5 WHERE local_track_id = 'trk-248'",
            [vec![120u8; 68]],
        )
        .unwrap();
    connection
        .execute(
            "UPDATE acquire_held_files SET spectral_profile = ?1 WHERE id = 2480",
            [vec![120u8; 68]],
        )
        .unwrap();

    // library_audio_health_dismissals enforces XOR target, closed category, and uniqueness.
    connection
        .execute(
            "INSERT INTO library_audio_health_dismissals (local_track_id, category, dismissed_at) VALUES ('trk-248', 'suspect_transcode', 5000)",
            [],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO library_audio_health_dismissals (local_album_id, category, dismissed_at) VALUES ('alb-248', 'upsampled_hires', 5000)",
            [],
        )
        .unwrap();
    assert!(
        connection
            .execute(
                "INSERT INTO library_audio_health_dismissals (local_track_id, local_album_id, category, dismissed_at) VALUES ('trk-248', 'alb-248', 'padded_bit_depth', 5000)",
                [],
            )
            .is_err(),
        "both track and album set must fail CHECK"
    );
    assert!(
        connection
            .execute(
                "INSERT INTO library_audio_health_dismissals (local_track_id, category, dismissed_at) VALUES ('trk-248', 'corrupt_md5', 5000)",
                [],
            )
            .is_err(),
        "corrupt_md5 cannot be dismissed"
    );

    // Verify all new indexes work cleanly with and without sqlite_stat1.
    let assert_plans = |conn: &rusqlite::Connection, phase: &str| {
        let plan_of = |sql: &str| -> Vec<String> {
            conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap()
                .query_map([], |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        for (idx, sql) in [
            (
                "idx_loudness_issues_upsampled",
                "SELECT m.local_track_id FROM library_loudness_measurements m INDEXED BY idx_loudness_issues_upsampled \
                 WHERE m.transcode_verdict = 'upsampled_hires' ORDER BY m.measured_at DESC, m.local_track_id DESC LIMIT 50",
            ),
            (
                "USING COVERING INDEX idx_loudness_dr",
                "SELECT m.local_track_id FROM library_loudness_measurements m INDEXED BY idx_loudness_dr \
                 WHERE m.measure_version >= 3 AND m.outcome = 'measured' AND m.dr_score BETWEEN 10.0 AND 20.0",
            ),
            (
                "USING COVERING INDEX idx_loudness_lra",
                "SELECT m.local_track_id FROM library_loudness_measurements m INDEXED BY idx_loudness_lra \
                 WHERE m.measure_version >= 3 AND m.outcome = 'measured' AND m.lra_lu BETWEEN 5.0 AND 15.0",
            ),
            (
                "USING COVERING INDEX idx_loudness_true_peak",
                "SELECT m.local_track_id FROM library_loudness_measurements m INDEXED BY idx_loudness_true_peak \
                 WHERE m.measure_version >= 3 AND m.outcome = 'measured' AND m.true_peak_dbtp BETWEEN -3.0 AND 0.0",
            ),
            (
                "USING COVERING INDEX idx_loudness_plr",
                "SELECT m.local_track_id FROM library_loudness_measurements m INDEXED BY idx_loudness_plr \
                 WHERE m.measure_version >= 3 AND m.outcome = 'measured' AND m.plr_db BETWEEN 10.0 AND 20.0",
            ),
            (
                "idx_media_playback_events_finished_track",
                "SELECT 1 FROM media_playback_events e INDEXED BY idx_media_playback_events_finished_track \
                 WHERE e.ended_by = 'finished' AND e.local_track_id = 'trk-248' AND e.ended_at > 5000",
            ),
        ] {
            let p = plan_of(sql);
            assert!(
                p.iter().any(|l| l.contains(idx)),
                "[{phase}] must use {idx}: {p:?}"
            );
            assert!(
                p.iter().all(|l| !l.contains("TEMP B-TREE")),
                "[{phase}] {idx} must not use temp B-tree: {p:?}"
            );
        }
    };
    assert_plans(&connection, "without sqlite_stat1");
    connection.execute_batch("ANALYZE;").unwrap();
    assert_plans(&connection, "with sqlite_stat1");
}

/// 0249 leaves everyone the songs they had: no row but for the songs of an
/// album someone had taken out, and its triggers keep up from there.
fn per_track_libraries_upgrade_keeps_everyones_songs(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
    let track = |id: &str, album: &str, imported_at: i64| {
        format!(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path,
                 relative_path, path_hash, file_size_bytes, file_mtime_ns,
                 stat_revision, title, title_folded, album_title, album_title_folded,
                 file_format, availability, ingest_source, imported_at, membership_source)
             VALUES ('{id}', '{album}', 'r', '{id}', '{id}', '{id}', 1000, 1, '1:1', '{id}',
                 '{id}', 'A', 'a', 'flac', 'indexed', 'scan', {imported_at}, 'automatic');"
        )
    };
    connection
        .execute_batch(&format!(
            "INSERT INTO auth_users (id, display_name, created_at, library_mode)
               VALUES ('whole', 'W', 1, 'whole'), ('own', 'O', 1, 'own');
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_id, grouping_source, created_at, updated_at)
               SELECT value, 'r', value, 'A', 'a', '00000000-0000-4000-8000-000000000002',
                 'automatic', 1, 1 FROM json_each('[\"a1\",\"a2\"]');
             {} {} {} {}
             INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at)
               VALUES ('whole', 'a1', 'removed', 10), ('own', 'a1', 'added', 5);",
            track("t1", "a1", 1),
            track("t2", "a1", 10),
            track("later", "a1", 11),
            track("t4", "a2", 1),
        ))
        .unwrap();
    let rows = |connection: &Connection| {
        let mut rows = ["auth_users", "local_tracks"]
            .map(|table| table_rows(connection, table, "*"))
            .concat();
        rows.extend(texts(
            connection,
            "SELECT user_id || ' ' || local_album_id || ' ' || state || ' ' || changed_at \
             FROM library_user_albums ORDER BY 1",
            [],
        ));
        rows
    };
    let before = rows(&connection);

    let connection = step.apply_and_match_schema(connection);
    assert_eq!(rows(&connection), before);
    let marks = || {
        texts(
            &connection,
            "SELECT user_id || ' ' || local_track_id || ' ' || state || ' ' || changed_at \
             || ' ' || by_album FROM library_user_track_marks ORDER BY 1",
            [],
        )
    };
    assert_eq!(marks(), ["whole t1 removed 10 1", "whole t2 removed 10 1"]);
    for empty in [
        "library_user_partial_albums",
        "library_track_moves",
        "acquire_wait_origins",
    ] {
        assert_eq!(
            scalar(&connection, &format!("SELECT COUNT(*) FROM {empty}")),
            0,
            "{empty}"
        );
    }

    let revision =
        "SELECT COALESCE((SELECT revision FROM library_user_stats WHERE user_id = 'own'), 0)";
    let was = scalar(&connection, revision);
    connection
        .execute_batch(&format!(
            "INSERT INTO library_user_partial_albums (user_id, local_album_id) VALUES ('own', 'a1');
             {}
             UPDATE local_tracks SET local_album_id = 'a2' WHERE id = 't1';",
            track("new", "a1", 20)
        ))
        .unwrap();
    assert_eq!(
        marks()[0],
        "own new absent 0 0",
        "a song new on a part is not in it"
    );
    assert!(scalar(&connection, revision) > was, "the library moved on");
    assert_eq!(
        texts(
            &connection,
            "SELECT local_track_id || ' ' || from_album_id FROM library_track_moves",
            []
        ),
        ["t1 a1"]
    );

    // Flipping by_album on an existing mark must advance library_user_stats.revision.
    let whole_rev =
        "SELECT COALESCE((SELECT revision FROM library_user_stats WHERE user_id = 'whole'), 0)";
    let rev_before = scalar(&connection, whole_rev);
    connection
        .execute(
            "UPDATE library_user_track_marks SET by_album = 0 \
             WHERE user_id = 'whole' AND local_track_id = 't1'",
            [],
        )
        .unwrap();
    assert!(
        scalar(&connection, whole_rev) > rev_before,
        "by_album flip must bump library_user_stats.revision"
    );

    // Verify covering partial indexes with and without sqlite_stat1.
    let assert_plans = |conn: &Connection, phase: &str| {
        let asked_plan = query_plan_lines(
            conn,
            "SELECT m.user_id, m.local_track_id, m.changed_at \
             FROM library_user_track_marks m INDEXED BY idx_library_user_track_marks_asked \
             WHERE m.user_id = 'own' AND m.state = 'asked' AND m.by_album = 0",
        );
        assert!(
            asked_plan
                .iter()
                .any(|l| l.contains("USING COVERING INDEX idx_library_user_track_marks_asked")),
            "[{phase}] asked single-song lookup must use covering partial index: {asked_plan:?}"
        );
        let whole_asked_plan = query_plan_lines(
            conn,
            "SELECT p.user_id, p.local_album_id \
             FROM library_user_partial_albums p INDEXED BY idx_library_user_partial_albums_whole_asked \
             WHERE p.user_id = 'own' AND p.whole_asked = 1",
        );
        assert!(
            whole_asked_plan.iter().any(|l| {
                l.contains("USING COVERING INDEX idx_library_user_partial_albums_whole_asked")
            }),
            "[{phase}] whole_asked lookup must use covering partial index: {whole_asked_plan:?}"
        );
    };
    assert_plans(&connection, "without sqlite_stat1");
    connection.execute_batch("ANALYZE;").unwrap();
    assert_plans(&connection, "with sqlite_stat1");
}

/// 0250 adds `acquire_unheld_songs`, five covering/partial indexes, and
/// `trg_acquire_unheld_songs_availability` on `local_tracks`. Existing rows
/// stay untouched, the trigger clears a track's unheld row only when its
/// availability changes, and the CHECK and FK CASCADE constraints bite.
fn unheld_songs_upgrade_creates_table_indexes_and_trigger(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
    connection
        .execute_batch(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_id, grouping_source, created_at, updated_at)
               VALUES ('a1', 'r1', 'a1', 'Al', 'al', '00000000-0000-4000-8000-000000000002',
                 'automatic', 1, 1);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path,
                 relative_path, path_hash, file_size_bytes, file_mtime_ns,
                 stat_revision, title, title_folded, album_title, album_title_folded,
                 file_format, availability, ingest_source, imported_at, membership_source)
               VALUES ('t1', 'a1', 'r1', 'a/1.flac', 'a/1.flac', 'h1', 1000, 1, '1:1',
                 'One', 'one', 'Al', 'al', 'flac', 'indexed', 'scan', 1, 'automatic'),
                      ('t2', 'a1', 'r1', 'a/2.flac', 'a/2.flac', 'h2', 1000, 1, '1:1',
                 'Two', 'two', 'Al', 'al', 'flac', 'indexed', 'scan', 1, 'automatic');",
        )
        .unwrap();
    let before = table_rows(&connection, "local_tracks", "*");

    let connection = step.apply_and_match_schema(connection);
    assert_eq!(table_rows(&connection, "local_tracks", "*"), before);
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM acquire_unheld_songs"),
        0
    );

    // Negative timestamps are refused by CHECK (unheld_since >= 0).
    let neg = connection.execute(
        "INSERT INTO acquire_unheld_songs (local_track_id, unheld_since) VALUES ('t1', -1)",
        [],
    );
    assert!(neg.is_err(), "negative unheld_since must fail CHECK");

    connection
        .execute(
            "INSERT INTO acquire_unheld_songs (local_track_id, unheld_since) \
             VALUES ('t1', 100), ('t2', 200)",
            [],
        )
        .unwrap();

    // Unrelated local_tracks UPDATE leaves acquire_unheld_songs untouched.
    connection
        .execute(
            "UPDATE local_tracks SET title = 'One (Edit)' WHERE id = 't1'",
            [],
        )
        .unwrap();
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM acquire_unheld_songs WHERE local_track_id = 't1'"
        ),
        1
    );

    // Availability change clears the unheld row atomically via trigger.
    connection
        .execute(
            "UPDATE local_tracks SET availability = 'missing' WHERE id = 't1'",
            [],
        )
        .unwrap();
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM acquire_unheld_songs WHERE local_track_id = 't1'"
        ),
        0,
        "availability change must clear acquire_unheld_songs"
    );

    // Deleting the track cascades via FK.
    connection
        .execute("DELETE FROM local_tracks WHERE id = 't2'", [])
        .unwrap();
    assert_eq!(
        scalar(&connection, "SELECT COUNT(*) FROM acquire_unheld_songs"),
        0,
        "track delete must cascade acquire_unheld_songs"
    );
}

/// 0251 adds `acquire_spotify_album_overrides`, rebuilds
/// `catalog_playlist_source_songs` to accept `album_pick = 'manual'`, keeps
/// every row, rowid and existing index, and adds partial indexes used by
/// sibling propagation and filed-key lookups.
fn spotify_album_overrides_upgrade_keeps_source_songs_and_indexes(step: UpgradeStep<'_>) {
    let connection = step.pre_clone();
    connection
        .execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) \
             VALUES ('u1', 'One', 1), ('u2', 'Two', 1);
             INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id) \
             VALUES ('p1', 'One', 1, 1, 'u1'), ('p2', 'Two', 1, 1, 'u1');
             INSERT INTO catalog_playlist_tracks \
             (id, playlist_id, position, track_name, artist_name, album_name, \
              source_type, created_at) \
             VALUES ('e1', 'p1', 0, 'Song', 'Artist', 'Album', '', 1), \
                    ('e2', 'p1', 1, 'Song 2', 'Artist', 'Album', '', 1), \
                    ('e3', 'p2', 0, 'Song', 'Artist', 'Album', '', 1);
             INSERT INTO catalog_playlist_source_songs \
             (playlist_id, source_song_id, entry_id, seen_at, album_source_id, \
              album_title, album_artist, album_kind, album_tracks, album_pick, \
              followed_up_at, filed_kind, filed_key, look_again_at, looks) \
             VALUES ('p1', 'sp1', 'e1', 10, 'spAlbum1', 'Album', 'Artist', \
                     'album', 10, 'kept_spotify', NULL, NULL, NULL, NULL, 0), \
                    ('p1', 'sp2', 'e2', 11, 'spAlbum1', 'Album', 'Artist', \
                     'album', 10, 'own_album', NULL, 'album', \
                     '11111111-1111-4111-8111-111111111111', NULL, 2), \
                    ('p2', 'sp3', 'e3', 12, 'spAlbum1', 'Album', 'Artist', \
                     'album', 10, NULL, NULL, NULL, NULL, NULL, 0);",
        )
        .unwrap();
    let before = table_rows(&connection, "catalog_playlist_source_songs", "rowid, *");
    let before_indexes = texts(
        &connection,
        "SELECT name FROM sqlite_master WHERE type = 'index' \
         AND tbl_name = 'catalog_playlist_source_songs' ORDER BY name",
        [],
    );

    let connection = step.apply_and_match_schema(connection);
    assert_eq!(
        table_rows(&connection, "catalog_playlist_source_songs", "rowid, *"),
        before,
        "every source-song row and rowid stays"
    );
    for index in [
        "idx_catalog_playlist_source_songs_entry",
        "idx_catalog_playlist_source_songs_open",
        "idx_catalog_playlist_source_songs_album_source",
        "idx_catalog_playlist_source_songs_filed",
    ] {
        assert!(
            before_indexes.contains(&index.to_owned())
                || index == "idx_catalog_playlist_source_songs_album_source"
                || index == "idx_catalog_playlist_source_songs_filed",
            "index {index} exists"
        );
        assert_eq!(
            scalar(
                &connection,
                &format!(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = '{index}'"
                )
            ),
            1,
            "index {index} exists after 0251"
        );
    }

    // album_pick accepts manual and refuses other values.
    connection
        .execute_batch(
            "UPDATE catalog_playlist_source_songs SET album_pick = 'manual' \
             WHERE playlist_id = 'p1' AND source_song_id = 'sp1';",
        )
        .unwrap();
    assert!(
        connection
            .execute_batch(
                "UPDATE catalog_playlist_source_songs SET album_pick = 'mine' \
                 WHERE playlist_id = 'p1' AND source_song_id = 'sp1';"
            )
            .is_err(),
        "unknown album_pick must fail CHECK"
    );

    // Override rows validate length, cascade on account removal, and upsert.
    connection
        .execute_batch("PRAGMA foreign_keys = ON;")
        .unwrap();
    connection
        .execute_batch(
            "INSERT INTO acquire_spotify_album_overrides \
             (user_id, spotify_album_id, release_group_mbid, album_title, updated_at) \
             VALUES ('u1', 'spAlbum1', 'aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee', 'Album', 5), \
                    ('u2', 'spAlbum2', 'aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee', 'Album 2', 6);",
        )
        .unwrap();
    assert!(
        connection
            .execute_batch(
                "INSERT INTO acquire_spotify_album_overrides \
                 (user_id, spotify_album_id, release_group_mbid, album_title, updated_at) \
                 VALUES ('u1', '', 'aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee', 'Album', 5)"
            )
            .is_err(),
        "empty spotify album id must fail CHECK"
    );
    assert!(
        connection
            .execute_batch(
                "INSERT INTO acquire_spotify_album_overrides \
                 (user_id, spotify_album_id, release_group_mbid, album_title, updated_at) \
                 VALUES ('u1', 'spAlbum9', 'short', 'Album', 5)"
            )
            .is_err(),
        "short release group id must fail CHECK"
    );
    connection
        .execute_batch(
            "INSERT INTO acquire_spotify_album_overrides \
             (user_id, spotify_album_id, release_group_mbid, album_title, updated_at) \
             VALUES ('u2', 'spAlbum1', 'aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee', 'Album', 7);",
        )
        .unwrap();
    connection
        .execute_batch("DELETE FROM auth_users WHERE id = 'u1';")
        .unwrap();
    assert_eq!(
        scalar(
            &connection,
            "SELECT COUNT(*) FROM acquire_spotify_album_overrides"
        ),
        2,
        "deleting the user cascades their overrides"
    );
    connection
        .execute_batch(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 200), \
             m(y) AS (SELECT 1 UNION ALL SELECT y + 1 FROM m WHERE y < 5) \
             INSERT INTO auth_users (id, display_name, created_at) \
             SELECT 'ux' || x, 'User', 1 FROM n; \
             WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 200), \
             m(y) AS (SELECT 1 UNION ALL SELECT y + 1 FROM m WHERE y < 5) \
             INSERT INTO acquire_spotify_album_overrides \
             (user_id, spotify_album_id, release_group_mbid, album_title, updated_at) \
             SELECT 'ux' || x, 'spAlbum' || y, \
                    'aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee', 'Album', 5 FROM n, m;",
        )
        .unwrap();

    // Query plans stay index-driven with and without sqlite_stat1.
    let source_album_songs = "SELECT e.track_name, e.isrc \
         FROM catalog_playlist_source_songs s \
         JOIN catalog_playlist_tracks e ON e.id = s.entry_id \
         WHERE s.playlist_id = 'p1' AND s.album_source_id = 'spAlbum1' \
         ORDER BY e.position";
    let sibling_propagation = "SELECT s.playlist_id, s.entry_id \
         FROM catalog_playlist_source_songs s \
         JOIN catalog_playlists p ON p.id = s.playlist_id \
         JOIN catalog_playlist_tracks e ON e.id = s.entry_id \
         WHERE s.album_source_id = 'spAlbum1' AND p.user_id = 'u2' \
         AND e.library_file_id IS NULL AND e.source_type = '' \
         AND COALESCE(e.available_sources, '[]') IN ('[]', '') \
         AND (s.album_pick IS NOT 'own_album' \
              OR (s.playlist_id = 'p1' AND s.entry_id = 'e1')) \
         ORDER BY CASE WHEN s.playlist_id = 'p1' THEN 0 ELSE 1 END, \
         s.playlist_id, s.entry_id LIMIT 500";
    let override_lookup = "SELECT release_group_mbid, album_title \
         FROM acquire_spotify_album_overrides \
         WHERE user_id = 'u2' AND spotify_album_id IN ('spAlbum1', 'spAlbum2')";
    let filed_key_remaining = "SELECT EXISTS (SELECT 1 FROM catalog_playlist_source_songs s \
         JOIN catalog_playlists p ON p.id = s.playlist_id \
         WHERE p.user_id = 'u2' AND s.filed_kind = 'album' \
         AND s.filed_key = '11111111-1111-4111-8111-111111111111')";
    let assert_plans = |conn: &Connection, phase: &str| {
        for (name, query) in [
            ("SOURCE_ALBUM_SONGS", source_album_songs),
            ("sibling propagation", sibling_propagation),
        ] {
            let plan = query_plan_lines(conn, query).join("\n");
            assert!(
                plan.contains("idx_catalog_playlist_source_songs_album_source")
                    && plan.contains("SEARCH s"),
                "[{phase}] {name} must use the source-album index: {plan}"
            );
        }
        let plan = query_plan_lines(conn, filed_key_remaining).join("\n");
        assert!(
            plan.contains("idx_catalog_playlist_source_songs_filed") && plan.contains("SEARCH s"),
            "[{phase}] FILED_KEY_REMAINING must use the filed-key index: {plan}"
        );
        let plan = query_plan_lines(conn, override_lookup).join("\n");
        assert!(
            plan.contains("SEARCH acquire_spotify_album_overrides")
                && !plan.contains("SCAN acquire_spotify_album_overrides"),
            "[{phase}] override lookup must use the primary key: {plan}"
        );
    };
    assert_plans(&connection, "without sqlite_stat1");
    connection.execute_batch("ANALYZE;").unwrap();
    assert_plans(&connection, "with sqlite_stat1");
}
