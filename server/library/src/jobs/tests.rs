use droppedneedle_kernel::db::{DbConfig, open_runtime};
use droppedneedle_kernel::test_support::ScratchDir;
use droppedneedle_kernel::test_support::template::copy_to;

/// The job table's lease statements keep the promises the kernel's
/// lease core relies on: a stale owner changes nothing, a lease that
/// ran out is requeued for its kind, and every held job is requeued at
/// start.
#[tokio::test]
async fn the_job_table_keeps_the_lease_promises() {
    let dir = ScratchDir::new("library-jobs-lease").unwrap();
    let path = dir.join("library.db");
    copy_to(&path).unwrap();
    let runtime = open_runtime(&DbConfig::new(
        &path,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    ))
    .await
    .unwrap();
    let kind = super::OperationKind::ExplicitReidentification.as_str();
    droppedneedle_kernel::test_support::check_conformance(
        runtime.db(),
        super::STATEMENTS,
        kind,
        move |tx| {
            tx.execute(
                "INSERT INTO library_operation_jobs (id, kind, state, created_at, updated_at) \
             VALUES ('job', ?1, 'queued', 0, 0)",
                [kind],
            )?;
            tx.query_row(
                "SELECT rowid FROM library_operation_jobs WHERE id = 'job'",
                [],
                |row| row.get(0),
            )
        },
    )
    .await
    .unwrap();
    runtime.shutdown().await;
}

/// Every operation job state/progress/control change bumps the `'operation'`
/// event stream revision so SSE followers emit `activity.changed`, and the
/// activity feed surfaces `Pausing` and `Stopping` while `control_request` is
/// pending on a running job.
#[tokio::test]
async fn operation_stream_revision_bumps_and_activity_surfaces_pausing_stopping() {
    use crate::activity::feed::{ActivityState, FeedInputs, build};
    use crate::activity::store::{IdentificationSnapshot, library_revisions, operation_work};
    use crate::jobs::{
        ControlChange, ControlRequest, NewJob, OperationKind, OperationState, Tally,
    };
    use droppedneedle_kernel::db::{DbError, Lane};

    let dir = ScratchDir::new("library-jobs-operation-stream").unwrap();
    let path = dir.join("library.db");
    copy_to(&path).unwrap();
    let runtime = open_runtime(&DbConfig::new(
        &path,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    ))
    .await
    .unwrap();
    let db = runtime.db();

    let op_rev = || -> u64 {
        db.read_blocking("test.op_rev", |conn| {
            Ok::<_, DbError>(
                library_revisions(conn)?
                    .get("operation")
                    .copied()
                    .unwrap_or(0),
            )
        })
        .unwrap()
    };
    let feed_state = |job_id: &str| -> Option<ActivityState> {
        let ops = db
            .read_blocking("test.op_work", |conn| {
                Ok::<_, DbError>(operation_work(conn)?)
            })
            .unwrap();
        let feed = build(FeedInputs {
            runs: &[],
            latest_terminal: None,
            identification: &IdentificationSnapshot::default(),
            operations: &ops,
            revisions: Default::default(),
            admin: true,
            provider_unavailable: false,
            now: 100.0,
        });
        feed.work_items
            .into_iter()
            .find(|item| item.id == job_id)
            .map(|item| item.state)
    };

    let mut last = op_rev();
    assert_eq!(last, 0);

    // 1. Insert queued job -> bumps operation stream.
    db.write_blocking(Lane::Foreground, "test.insert", |tx| {
        Ok::<_, DbError>(super::insert(
            tx,
            &NewJob {
                id: "job-1",
                kind: OperationKind::ExplicitReidentification,
                requested_by: None,
                idempotency_key: None,
                catalog_revision: None,
                expected_work_count: 10,
                now: 10.0,
            },
        )?)
    })
    .unwrap();
    let after_insert = op_rev();
    assert!(after_insert > last, "insert must bump operation stream");
    last = after_insert;
    assert_eq!(feed_state("job-1"), Some(ActivityState::Queued));

    // 2. Claim -> bumps operation stream and surfaces Running.
    let claimed = db
        .write_blocking(Lane::Foreground, "test.claim", |tx| {
            super::claim(
                tx,
                OperationKind::ExplicitReidentification,
                "worker-1",
                11.0,
            )
        })
        .unwrap()
        .expect("claimed job");
    let after_claim = op_rev();
    assert!(after_claim > last, "claim must bump operation stream");
    last = after_claim;
    assert_eq!(feed_state("job-1"), Some(ActivityState::Running));

    // 3. Planning total & progress -> each bumps operation stream.
    db.write_blocking(Lane::Foreground, "test.planning_total", |tx| {
        Ok::<_, DbError>(super::set_planning_total(
            tx, "job-1", "worker-1", 20, 12.0,
        )?)
    })
    .unwrap();
    let after_total = op_rev();
    assert!(
        after_total > last,
        "set_planning_total must bump operation stream"
    );
    last = after_total;

    db.write_blocking(Lane::Foreground, "test.planning_progress", |tx| {
        Ok::<_, DbError>(super::update_planning_progress(
            tx, "job-1", "worker-1", 5, 13.0,
        )?)
    })
    .unwrap();
    let after_progress = op_rev();
    assert!(
        after_progress > last,
        "update_planning_progress must bump operation stream"
    );
    last = after_progress;

    // 4. Request Pause -> bumps operation stream and surfaces Pausing.
    assert!(
        db.write_blocking(Lane::Foreground, "test.pause_req", |tx| {
            Ok::<_, DbError>(super::control(
                tx,
                "job-1",
                ControlChange::Request(ControlRequest::Pause),
                claimed.row_revision,
                14.0,
            )?)
        })
        .unwrap()
    );
    let after_pause_req = op_rev();
    assert!(
        after_pause_req > last,
        "pause control request must bump operation stream"
    );
    last = after_pause_req;
    assert_eq!(feed_state("job-1"), Some(ActivityState::Pausing));

    // 5. Checkpoint halts to Paused -> bumps operation stream and surfaces Paused.
    let paused = db
        .write_blocking(Lane::Foreground, "test.checkpoint_pause", |tx| {
            Ok::<_, DbError>(super::checkpoint(tx, "job-1", "worker-1", 15.0)?)
        })
        .unwrap()
        .expect("paused job");
    assert_eq!(paused.state, OperationState::Paused);
    let after_paused = op_rev();
    assert!(
        after_paused > last,
        "checkpoint pause must bump operation stream"
    );
    assert_eq!(feed_state("job-1"), Some(ActivityState::Paused));

    // 6. Resume -> claim -> request Stop -> surfaces Stopping -> checkpoint stops.
    assert!(
        db.write_blocking(Lane::Foreground, "test.continue", |tx| {
            Ok::<_, DbError>(super::control(
                tx,
                "job-1",
                ControlChange::Continue,
                paused.row_revision,
                16.0,
            )?)
        })
        .unwrap()
    );
    let resumed = db
        .write_blocking(Lane::Foreground, "test.reclaim", |tx| {
            super::claim(
                tx,
                OperationKind::ExplicitReidentification,
                "worker-2",
                17.0,
            )
        })
        .unwrap()
        .expect("reclaimed");
    last = op_rev();

    assert!(
        db.write_blocking(Lane::Foreground, "test.stop_req", |tx| {
            Ok::<_, DbError>(super::control(
                tx,
                "job-1",
                ControlChange::Request(ControlRequest::Stop),
                resumed.row_revision,
                18.0,
            )?)
        })
        .unwrap()
    );
    let after_stop_req = op_rev();
    assert!(
        after_stop_req > last,
        "stop control request must bump operation stream"
    );
    last = after_stop_req;
    assert_eq!(feed_state("job-1"), Some(ActivityState::Stopping));

    let stopped = db
        .write_blocking(Lane::Foreground, "test.checkpoint_stop", |tx| {
            Ok::<_, DbError>(super::checkpoint(tx, "job-1", "worker-2", 19.0)?)
        })
        .unwrap()
        .expect("stopped job");
    assert_eq!(stopped.state, OperationState::Stopped);
    let after_stopped = op_rev();
    assert!(
        after_stopped > last,
        "checkpoint stop must bump operation stream"
    );
    assert_eq!(feed_state("job-1"), None);

    // 7. Finishing a second job bumps operation stream.
    db.write_blocking(Lane::Foreground, "test.insert2", |tx| {
        Ok::<_, DbError>(super::insert(
            tx,
            &NewJob {
                id: "job-2",
                kind: OperationKind::ExplicitReidentification,
                requested_by: None,
                idempotency_key: None,
                catalog_revision: None,
                expected_work_count: 1,
                now: 20.0,
            },
        )?)
    })
    .unwrap();
    db.write_blocking(Lane::Foreground, "test.claim2", |tx| {
        super::claim(
            tx,
            OperationKind::ExplicitReidentification,
            "worker-3",
            21.0,
        )
    })
    .unwrap()
    .expect("claimed job-2");
    last = op_rev();
    assert!(
        db.write_blocking(Lane::Foreground, "test.finish2", |tx| {
            Ok::<_, DbError>(super::finish(
                tx,
                "job-2",
                "worker-3",
                OperationState::Succeeded,
                "OK",
                Tally::AllSucceeded,
                22.0,
            )?)
        })
        .unwrap()
    );
    assert!(op_rev() > last, "finish must bump operation stream");

    runtime.shutdown().await;
}
