use super::*;
use droppedneedle_kernel::db::{Db, DbError, Lane};

#[test]
fn load_overrides_for_albums_matches_planner_overrides_byte_for_byte() {
    let dir = droppedneedle_kernel::test_support::ScratchDir::new("mgmt-overrides-parity").unwrap();
    let path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
    let db = Db::open_for_tests(&path).unwrap();

    db.write_blocking(Lane::Foreground, "test.seed_overrides", |tx| {
        tx.execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar1', 'Artist', 'artist', 'person', 1, 1);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, grouping_source, created_at, updated_at)
               VALUES
                 ('al1', 'r1', 'g1', 'Album 1', 'album 1', 'ar1', 'automatic', 1, 1),
                 ('al2', 'r1', 'g2', 'Album 2', 'album 2', 'ar1', 'automatic', 1, 1);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
               path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
               album_title, album_title_folded, file_format, ingest_source, imported_at,
               membership_source, availability)
               VALUES
                 ('t1', 'al1', 'r1', '/m/1.flac', '1.flac', 'h1', 10, 1, 'sr1', 'S1', 's1',
                  'Album 1', 'album 1', 'flac', 'scan', 1, 'automatic', 'indexed'),
                 ('t2', 'al1', 'r1', '/m/2.flac', '2.flac', 'h2', 10, 1, 'sr2', 'S2', 's2',
                  'Album 1', 'album 1', 'flac', 'scan', 1, 'automatic', 'missing'),
                 ('t3', 'al2', 'r1', '/m/3.flac', '3.flac', 'h3', 10, 1, 'sr3', 'S3', 's3',
                  'Album 2', 'album 2', 'flac', 'scan', 1, 'automatic', 'indexed');
             INSERT INTO library_management_overrides
               (id, subject_kind, local_album_id, local_track_id, field_name, value_json,
                mode, reason, subject_revision, row_revision, created_at, updated_at)
               VALUES
                 ('ov-a2', 'album', 'al1', NULL, 'genre', '[\"Shoegaze\",\"Dream Pop\"]',
                  'replace', 'tag_editor', 1, 3, 10, 10),
                 ('ov-a1', 'album', 'al1', NULL, 'year', '\"1994\"',
                  'preserve', 'tag_editor', 1, 2, 10, 10),
                 ('ov-t1', 'track', NULL, 't1', 'title', '\"Override Title\"',
                  'replace', 'tag_editor', 1, 5, 10, 10),
                 ('ov-t2', 'track', NULL, 't2', 'genre', '[]',
                  'clear', 'tag_editor', 1, 7, 10, 10);",
        )?;
        Ok::<_, DbError>(())
    })
    .unwrap();

    db.read_blocking("test.compare_overrides", |conn| {
        let album_ids = vec!["al1".to_owned(), "al2".to_owned(), "al1".to_owned()];
        let track_ids = vec![
            "t1".to_owned(),
            "t2".to_owned(),
            "t3".to_owned(),
            "t1".to_owned(),
        ];
        let batch = load_overrides_for_albums(conn, &album_ids, &track_ids)?;
        for (album_id, track_id) in [("al1", "t1"), ("al1", "t2"), ("al2", "t3")] {
            let single = super::super::planner::overrides(conn, album_id, track_id)?;
            let batched = batch.for_track(album_id, track_id);
            assert_eq!(
                batched.fields, single.fields,
                "{album_id}/{track_id} fields"
            );
            assert_eq!(
                batched.revision, single.revision,
                "{album_id}/{track_id} revision"
            );
            assert_eq!(
                batch.revision_for(album_id, track_id),
                single.revision,
                "{album_id}/{track_id} revision_for"
            );
        }
        Ok::<_, DbError>(())
    })
    .unwrap();
}

fn dummy_planned_item(ordinal: i64, album_id: &str) -> PlannedItem {
    PlannedItem {
        ordinal,
        bundle_ordinal: 0,
        album_id: album_id.to_owned(),
        artist_id: None,
        album_revision: 1,
        track_id: None,
        source_root: "r1".to_owned(),
        source_rel: format!("Artist/Album/{ordinal:04}.flac"),
        dest_root: Some("r1".to_owned()),
        dest_rel: Some(format!("Artist/Album/{ordinal:04}.flac")),
        eligibility: Eligibility::Eligible,
        estimated_bytes: 0,
        fingerprint: format!("fp-{ordinal:04}"),
        desired: DesiredDocument::default(),
        diff: ItemDiff::default(),
        facts: ItemFacts::default(),
    }
}

#[test]
fn commit_ready_job_chunks_over_500_and_recovers_orphaned_staging() {
    use crate::jobs::OperationState;
    use crate::management::models::{JobIntent, JobMode, Revisions};

    let dir =
        droppedneedle_kernel::test_support::ScratchDir::new("mgmt-commit-ready-chunk").unwrap();
    let path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
    let db = Db::open_for_tests(&path).unwrap();

    db.write_blocking(Lane::Foreground, "test.seed_album", |tx| {
        tx.execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar-chunk', 'Artist', 'artist', 'person', 1, 1);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, grouping_source, created_at, updated_at)
               VALUES ('al-chunk', 'r1', 'g-chunk', 'Box', 'box', 'ar-chunk', 'automatic', 1, 1);",
        )?;
        Ok::<_, DbError>(())
    })
    .unwrap();

    let count = PLAN_ITEM_CHUNK_SIZE + 5;
    let items: Vec<PlannedItem> = (0..count as i64)
        .map(|ord| dummy_planned_item(ord, "al-chunk"))
        .collect();
    let summary = Summary {
        bundle_count: 1,
        item_count: count as i64,
        ..Summary::default()
    };
    let revisions = Revisions {
        profile: "p1".to_owned(),
        settings: "s1".to_owned(),
        naming: "n1".to_owned(),
        policy: "pol1".to_owned(),
        overrides: "ov1".to_owned(),
    };
    let intent = JobIntent::default();
    let new_job = NewJob {
        id: "job-chunk-505",
        requested_by: None,
        idempotency_key: Some("idem-chunk-505"),
        mode: JobMode::Preview.as_str(),
        selection_json: "{}",
        profile_snapshot_json: "{}",
        revisions: &revisions,
        catalog_revision: 1,
        now: 100.0,
        expires_at: 200.0,
        target_root_id: None,
        linked_job_id: Some("job-chunk-505"),
        summary: &summary,
        origin: Origin::Manual,
        intent: &intent,
        proposed_settings_revision: None,
    };

    let active_staged = ActiveStaged::default();
    let committed = commit_ready_job(
        ReadyJobStore {
            db: &db,
            tx_name: "test.commit_505",
            boot_id: "boot-live",
            active_staged: &active_staged,
        },
        &new_job,
        &items,
        |tx| Ok(job_for_key(tx, "idem-chunk-505")?),
        |_tx| Ok(true),
    )
    .expect("commit_ready_job succeeds for 505 items");
    match committed {
        ReadyJobCommit::Committed { job, result } => {
            assert!(result);
            assert_eq!(job.state, OperationState::Ready);
        }
        ReadyJobCommit::Existing(other) => panic!("unexpected existing job {other}"),
    }

    // Verify all 505 items stored, staging_cursor cleared, key attached, and
    // linked_operation_job_id restored.
    db.read_blocking("test.verify_505", |conn| {
        let item_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM library_management_plan_items WHERE job_id = 'job-chunk-505'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(item_count, count as i64);
        let snap = snapshot(conn, "job-chunk-505")?.expect("snapshot");
        assert_eq!(snap.idempotency_key.as_deref(), Some("idem-chunk-505"));
        assert_eq!(snap.linked_job_id.as_deref(), Some("job-chunk-505"));
        let cursor: Option<String> = conn.query_row(
            "SELECT staging_cursor FROM library_management_job_snapshots WHERE job_id = 'job-chunk-505'",
            [],
            |row| row.get(0),
        )?;
        assert!(cursor.is_none());
        Ok::<_, super::super::models::ManagementError>(())
    })
    .unwrap();

    // Verify live boot_id cursors are skipped by recovery, foreign boot_id
    // cursors are cleaned up / rolled back / completed in bounded chunks,
    // and held replans block discard, control, and duplicate item reads.
    let live_staged_cursor = staged_cursor("boot-live");
    let foreign_staged_cursor = staged_cursor("boot-old");
    let live_replan_cursor = replan_staging_cursor("boot-live", 0, 1000);
    let foreign_replan_cursor = replan_staging_cursor("boot-old", 0, 1000);
    let foreign_replan_swap_cursor = replan_swap_cursor("boot-old", 0, 1000);
    let foreign_fill_in_cursor = fill_in_staging_cursor("boot-old", 0, 1000);
    let foreign_fill_in_swap_cursor = fill_in_swap_cursor("boot-old", 0, 1000);

    db.write_blocking(Lane::Background, "test.seed_crashed_staged", |tx| {
        for (id, cursor) in [
            ("job-live-staged", live_staged_cursor.as_str()),
            ("job-orphan", foreign_staged_cursor.as_str()),
        ] {
            jobs::insert_staged(
                tx,
                &NewJobRow {
                    id,
                    kind: OperationKind::LibraryManagement,
                    requested_by: None,
                    idempotency_key: None,
                    catalog_revision: Some(1),
                    expected_work_count: 0,
                    now: 100.0,
                },
            )?;
            let row = NewJob {
                id,
                idempotency_key: None,
                linked_job_id: None,
                ..new_job
            };
            insert_snapshot_row(tx, &row, ManagementPhase::Ready, Some(cursor))?;
        }

        // Seed 505 items onto job-orphan so cleanup exercises bounded <= 500 deletes.
        let orphan_snap = snapshot(tx, "job-orphan")?.expect("orphan snap");
        insert_items(tx, "job-orphan", &orphan_snap, &items, 100.0)?;

        // Hold job-chunk-505 with a foreign replan cursor and staged duplicate item.
        let extra = dummy_planned_item(1000, "al-chunk");
        let snap = snapshot(tx, "job-chunk-505")?.expect("snap");
        insert_items(tx, "job-chunk-505", &snap, &[extra], 101.0)?;
        let before_hold = snap.job.row_revision;
        assert!(jobs::hold_ready_for_replan(tx, "job-chunk-505", 101.0)?);
        let held = jobs::job(tx, "job-chunk-505")?.expect("held job");
        assert_eq!(
            held.row_revision,
            before_hold + 1,
            "hold_ready_for_replan must bump row_revision"
        );
        set_staging_cursor(tx, "job-chunk-505", Some(&foreign_replan_cursor))?;

        // Unpublished staged job must return NotFound even when row_revision mismatches.
        let staged_ctrl = jobs::store::request_control(
            tx,
            "job-live-staged",
            crate::jobs::models::Control::Stop,
            999_999,
            None,
            101.0,
        )
        .expect_err("control on staged job must return NotFound");
        assert!(matches!(
            staged_ctrl,
            crate::jobs::models::OperationError::NotFound(_)
        ));

        // While held, discard and control must refuse without touching the row.
        assert!(!jobs::discard_preview(
            tx,
            "job-chunk-505",
            held.row_revision,
            101.0
        )?);
        let ctrl_err = jobs::store::request_control(
            tx,
            "job-chunk-505",
            crate::jobs::models::Control::Stop,
            held.row_revision,
            None,
            101.0,
        )
        .expect_err("control on held replan must be rejected");
        assert!(matches!(
            ctrl_err,
            crate::jobs::models::OperationError::Conflict(_)
        ));

        // Readers (including stale_inputs) must hide staged rows and unpublished/held jobs.
        tx.execute(
            "UPDATE library_management_plan_items SET eligibility = 'stale' \
             WHERE job_id = 'job-chunk-505' AND ordinal = 1000",
            [],
        )?;
        assert_eq!(stale_inputs(tx, "job-chunk-505")?, (0, Vec::new()));
        assert_eq!(bundle_items(tx, "job-chunk-505", 0)?.len(), count);
        let buckets = preview_album_bucket_counts(tx, "job-chunk-505")?;
        assert_eq!(buckets.ready + buckets.needs_call + buckets.organized, 1);
        let active_count: i64 = tx.query_row(
            crate::activity::sql::ACTIVE_OPERATION_COUNT.text(),
            [],
            |row| row.get(0),
        )?;
        assert_eq!(
            active_count, 0,
            "staged and held replan jobs must stay out of activity count"
        );
        let overview_active: Option<String> = tx
            .query_row(mgmt_sql::OVERVIEW_ACTIVE_JOB.text(), [], |row| row.get(0))
            .optional()?;
        assert!(
            overview_active.is_none(),
            "held jobs must stay out of overview active job"
        );

        // Also seed a foreign replan_swap, foreign fill_in, and foreign fill_in_swap.
        for (id, phase, state_queued, cursor) in [
            (
                "job-live-replan",
                ManagementPhase::Ready,
                true,
                live_replan_cursor.as_str(),
            ),
            (
                "job-replan-swap",
                ManagementPhase::Ready,
                true,
                foreign_replan_swap_cursor.as_str(),
            ),
            (
                "job-fill-in",
                ManagementPhase::Applying,
                false,
                foreign_fill_in_cursor.as_str(),
            ),
            (
                "job-fill-in-swap",
                ManagementPhase::Applying,
                false,
                foreign_fill_in_swap_cursor.as_str(),
            ),
        ] {
            jobs::insert_ready(
                tx,
                &NewJobRow {
                    id,
                    kind: OperationKind::LibraryManagement,
                    requested_by: None,
                    idempotency_key: None,
                    catalog_revision: Some(1),
                    expected_work_count: 0,
                    now: 100.0,
                },
            )?;
            let row = NewJob {
                id,
                idempotency_key: None,
                linked_job_id: None,
                ..new_job
            };
            insert_snapshot_row(tx, &row, phase, Some(cursor))?;
            if state_queued {
                assert!(jobs::hold_ready_for_replan(tx, id, 100.0).is_ok());
                tx.execute(
                    "UPDATE library_operation_jobs SET state = 'queued' WHERE id = ?1",
                    params![id],
                )?;
            } else {
                tx.execute(
                    "UPDATE library_operation_jobs SET state = 'queued' WHERE id = ?1",
                    params![id],
                )?;
            }
            let s = snapshot(tx, id)?.expect("seeded snap");
            let old_item = dummy_planned_item(0, "al-chunk");
            let new_item = dummy_planned_item(1000, "al-chunk");
            insert_items(tx, id, &s, &[old_item, new_item], 100.0)?;
        }
        Ok::<_, super::super::models::ManagementError>(())
    })
    .unwrap();

    // Hold live guards for the current-boot cursors, then verify recovery
    // leaves guarded jobs untouched and recovers every foreign cursor cleanly.
    let _guard_staged = active_staged.enter("job-live-staged");
    let _guard_replan = active_staged.enter("job-live-replan");
    recover_staged_jobs(&db, "boot-live", &active_staged, 102.0).expect("recover_staged_jobs");

    db.read_blocking("test.verify_recovered", |conn| {
        assert!(snapshot(conn, "job-orphan")?.is_none());
        assert!(
            snapshot(conn, "job-live-staged")?.is_some(),
            "live boot_id staged job must survive recovery"
        );
        let live_replan = snapshot(conn, "job-live-replan")?.expect("live replan");
        assert_eq!(live_replan.job.state, OperationState::Queued);
        assert_eq!(
            live_replan.staging_cursor.as_deref(),
            Some(live_replan_cursor.as_str())
        );

        let recovered = snapshot(conn, "job-chunk-505")?.expect("recovered replan");
        assert_eq!(recovered.job.state, OperationState::Ready);
        assert!(recovered.staging_cursor.is_none());
        let item_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM library_management_plan_items WHERE job_id = 'job-chunk-505'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(item_count, count as i64);

        let replan_swap = snapshot(conn, "job-replan-swap")?.expect("replan swap");
        assert_eq!(replan_swap.job.state, OperationState::Ready);
        assert!(replan_swap.staging_cursor.is_none());
        assert_eq!(
            bundle_items(conn, "job-replan-swap", 0)?
                .into_iter()
                .map(|i| i.ordinal)
                .collect::<Vec<_>>(),
            vec![1000]
        );

        let fill_in = snapshot(conn, "job-fill-in")?.expect("fill_in");
        assert!(fill_in.staging_cursor.is_none());
        assert_eq!(
            bundle_items(conn, "job-fill-in", 0)?
                .into_iter()
                .map(|i| i.ordinal)
                .collect::<Vec<_>>(),
            vec![0]
        );

        let fill_in_swap = snapshot(conn, "job-fill-in-swap")?.expect("fill_in_swap");
        assert!(fill_in_swap.staging_cursor.is_none());
        assert_eq!(
            bundle_items(conn, "job-fill-in-swap", 0)?
                .into_iter()
                .map(|i| i.ordinal)
                .collect::<Vec<_>>(),
            vec![1000]
        );
        Ok::<_, super::super::models::ManagementError>(())
    })
    .unwrap();
}

#[test]
fn staged_jobs_query_uses_lease_index_with_and_without_stat1() {
    let dir = droppedneedle_kernel::test_support::ScratchDir::new("mgmt-staged-eqp").unwrap();
    let path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
    let db = Db::open_for_tests(&path).unwrap();

    let explain = |conn: &rusqlite::Connection| -> Vec<String> {
        let mut stmt = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {}", sql::STAGED_JOBS.text()))
            .expect("prepare explain");
        stmt.query_map([], |row| row.get::<_, String>(3))
            .expect("query explain")
            .collect::<rusqlite::Result<Vec<_>>>()
            .expect("collect explain")
    };

    let has_job_state_index = |plan: &[String]| {
        plan.iter().any(|line| {
            line.contains("idx_operation_jobs_lease") || line.contains("idx_operation_jobs_claim")
        })
    };

    db.read_blocking("test.eqp_no_stat1", |conn| {
        let plan = explain(conn);
        assert!(
            has_job_state_index(&plan),
            "expected idx_operation_jobs_lease or idx_operation_jobs_claim without sqlite_stat1, got {plan:?}"
        );
        Ok::<_, DbError>(())
    })
    .unwrap();

    db.write_blocking(Lane::Background, "test.analyze", |tx| {
        tx.execute_batch(
            "ANALYZE; \
             DELETE FROM sqlite_stat1 WHERE tbl IN ('library_operation_jobs', 'library_management_job_snapshots'); \
             INSERT INTO sqlite_stat1 VALUES \
               ('library_operation_jobs', 'idx_operation_jobs_lease', '20000 4000 1'), \
               ('library_operation_jobs', 'idx_operation_jobs_claim', '20000 4000 1'), \
               ('library_operation_jobs', 'idx_library_operation_jobs_recent', '20000 1 1'), \
               ('library_management_job_snapshots', 'sqlite_autoindex_library_management_job_snapshots_1', '20000 1'); \
             ANALYZE sqlite_schema;",
        )?;
        Ok::<_, DbError>(())
    })
    .unwrap();

    db.read_blocking("test.eqp_with_stat1", |conn| {
        let plan = explain(conn);
        assert!(
            has_job_state_index(&plan),
            "expected idx_operation_jobs_lease or idx_operation_jobs_claim with realistic sqlite_stat1, got {plan:?}"
        );
        Ok::<_, DbError>(())
    })
    .unwrap();
}

#[test]
fn recover_staged_jobs_settles_unguarded_same_boot_cursor_and_skips_active() {
    use crate::jobs::OperationState;
    use crate::management::models::{JobIntent, JobMode, Revisions};

    let dir = droppedneedle_kernel::test_support::ScratchDir::new("mgmt-active-staged").unwrap();
    let path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
    let db = Db::open_for_tests(&path).unwrap();

    let revisions = Revisions {
        profile: "p1".to_owned(),
        settings: "s1".to_owned(),
        naming: "n1".to_owned(),
        policy: "pol1".to_owned(),
        overrides: "ov1".to_owned(),
    };
    let intent = JobIntent::default();
    let summary = Summary::default();
    let swap_cursor = replan_swap_cursor("boot-live", 0, 1000);

    db.write_blocking(Lane::Background, "test.seed_same_boot_swaps", |tx| {
        tx.execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar-sb', 'Artist', 'artist', 'person', 1, 1);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, grouping_source, created_at, updated_at)
               VALUES ('al-sb', 'r1', 'g-sb', 'Box', 'box', 'ar-sb', 'automatic', 1, 1);",
        )?;
        for id in ["job-replan-unguarded", "job-replan-guarded"] {
            jobs::insert_ready(
                tx,
                &NewJobRow {
                    id,
                    kind: OperationKind::LibraryManagement,
                    requested_by: None,
                    idempotency_key: None,
                    catalog_revision: Some(1),
                    expected_work_count: 0,
                    now: 100.0,
                },
            )?;
            let row = NewJob {
                id,
                requested_by: None,
                idempotency_key: None,
                mode: JobMode::Preview.as_str(),
                selection_json: "{}",
                profile_snapshot_json: "{}",
                revisions: &revisions,
                catalog_revision: 1,
                now: 100.0,
                expires_at: 200.0,
                target_root_id: None,
                linked_job_id: None,
                summary: &summary,
                origin: Origin::Manual,
                intent: &intent,
                proposed_settings_revision: None,
            };
            insert_snapshot_row(tx, &row, ManagementPhase::Ready, Some(&swap_cursor))?;
            tx.execute(
                "UPDATE library_operation_jobs SET state = 'queued' WHERE id = ?1",
                params![id],
            )?;
            let snap = snapshot(tx, id)?.expect("snap");
            insert_items(
                tx,
                id,
                &snap,
                &[
                    dummy_planned_item(0, "al-sb"),
                    dummy_planned_item(1000, "al-sb"),
                ],
                100.0,
            )?;
        }
        Ok::<_, super::super::models::ManagementError>(())
    })
    .unwrap();

    let active_staged = ActiveStaged::default();
    let g1 = active_staged.enter("job-replan-guarded");
    let g2 = active_staged.enter("job-replan-guarded");
    drop(g1);
    assert!(active_staged.is_active("job-replan-guarded"));
    assert!(!active_staged.is_recovery_needed());

    // Deferral marks recover_on_drop without latching until the final guard drops.
    recover_staged_jobs(&db, "boot-live", &active_staged, 102.0).expect("first recovery");
    assert!(
        !active_staged.is_recovery_needed(),
        "deferred recovery must not latch while a live guard is held"
    );
    db.read_blocking("test.verify_first_recovery", |conn| {
        let unguarded = snapshot(conn, "job-replan-unguarded")?.expect("unguarded");
        assert_eq!(unguarded.job.state, OperationState::Ready);
        assert!(unguarded.staging_cursor.is_none());
        let unguarded_ordinals: Vec<i64> = conn
            .prepare(
                "SELECT ordinal FROM library_management_plan_items \
                 WHERE job_id = 'job-replan-unguarded' ORDER BY ordinal",
            )?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        assert_eq!(unguarded_ordinals, vec![1000]);

        let guarded = snapshot(conn, "job-replan-guarded")?.expect("guarded");
        assert_eq!(guarded.job.state, OperationState::Queued);
        assert_eq!(guarded.staging_cursor.as_deref(), Some(swap_cursor.as_str()));
        let guarded_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM library_management_plan_items WHERE job_id = 'job-replan-guarded'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(guarded_count, 2);
        Ok::<_, super::super::models::ManagementError>(())
    })
    .unwrap();

    drop(g2);
    assert!(!active_staged.is_active("job-replan-guarded"));
    assert!(
        active_staged.take_recovery_needed(),
        "dropping the final deferred guard must latch recovery"
    );
    recover_staged_jobs(&db, "boot-live", &active_staged, 103.0).expect("second recovery");
    db.read_blocking("test.verify_second_recovery", |conn| {
        let guarded = snapshot(conn, "job-replan-guarded")?.expect("guarded settled");
        assert_eq!(guarded.job.state, OperationState::Ready);
        assert!(guarded.staging_cursor.is_none());
        let guarded_ordinals: Vec<i64> = conn
            .prepare(
                "SELECT ordinal FROM library_management_plan_items \
                 WHERE job_id = 'job-replan-guarded' ORDER BY ordinal",
            )?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        assert_eq!(guarded_ordinals, vec![1000]);
        Ok::<_, super::super::models::ManagementError>(())
    })
    .unwrap();

    // mark_unsettled() also latches strictly on final guard drop (refcount 2 -> 1 -> 0).
    let mut u1 = active_staged.enter("job-unsettled");
    let u2 = active_staged.enter("job-unsettled");
    u1.mark_unsettled();
    assert!(!active_staged.is_recovery_needed());
    drop(u1);
    assert!(
        !active_staged.is_recovery_needed(),
        "unsettled latch must wait while another guard remains active"
    );
    drop(u2);
    assert!(
        active_staged.take_recovery_needed(),
        "final guard drop must latch recovery after mark_unsettled"
    );
}
