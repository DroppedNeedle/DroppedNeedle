//! The jobs table keeps the lease promises its runner and other leased
//! tables rely on, and a busy put-back never spends an attempt or fails a
//! job.

use std::sync::Arc;

use rusqlite::named_params;

use super::{JobKind, JobQueue, KindSpec, Outcome, State};
use crate::db::{DbConfig, DbRuntime, Lane, open_runtime};
use crate::test_support::ManualClock;
use crate::test_support::ScratchDir;
use crate::test_support::template::copy_to;

const KIND: JobKind = JobKind::new("test.unit");

async fn open(name: &str) -> (DbRuntime, ScratchDir) {
    let dir = ScratchDir::new(&format!("jobs-{name}")).unwrap();
    let path = dir.join("library.db");
    copy_to(&path).unwrap();
    (
        open_runtime(&DbConfig::new(
            &path,
            std::sync::Arc::new(crate::clock::SystemClock),
        ))
        .await
        .unwrap(),
        dir,
    )
}

#[tokio::test]
async fn the_jobs_table_statements_keep_the_lease_promises() {
    let (runtime, _dir) = open("conformance").await;
    crate::test_support::check_conformance(runtime.db(), super::STATEMENTS, "test.unit", |tx| {
        tx.query_row(
            "INSERT INTO durable_jobs (kind, idempotency_key, state, not_before_at, payload_json, created_at, updated_at) \
             VALUES (:kind, 'k', 'queued', 0, '{}', 0, 0) RETURNING id",
            named_params! { ":kind": "test.unit" },
            |row| row.get(0),
        )
    })
    .await
    .unwrap();
    runtime.shutdown().await;
}

#[tokio::test]
async fn a_busy_answer_returns_the_attempt_and_never_fails_the_job() {
    let (runtime, _dir) = open("busy").await;
    let queue = JobQueue::new(runtime.db().clone(), Arc::new(ManualClock::at(1_000_000)));
    let spec = KindSpec::new(KIND).max_attempts(1);
    let claimed = {
        let (queue, spec) = (queue.clone(), spec);
        runtime
            .db()
            .write(Lane::Background, "test-claim", move |tx| {
                queue.enqueue(tx, KIND, "k", &())?;
                queue.claim_in(tx, &spec)
            })
            .await
            .unwrap()
            .unwrap()
    };
    assert_eq!(claimed.attempt, 1);

    queue
        .finish(&claimed.lease, &spec, Outcome::Busy, 0)
        .await
        .unwrap();

    let row = queue.get(claimed.lease.id()).await.unwrap().unwrap();
    assert_eq!(
        (row.state, row.attempts, row.last_error.as_deref()),
        (State::Queued, 0, Some("BUSY"))
    );
    assert_eq!(row.not_before_at, 1_002_000);
    runtime.shutdown().await;
}

#[tokio::test]
async fn enqueue_wakes_only_matching_kind_after_commit_and_ignores_unrelated_writes() {
    const KIND_A: JobKind = JobKind::new("test.kind.a");
    const KIND_B: JobKind = JobKind::new("test.kind.b");

    let (runtime, _dir) = open("kind-wakes").await;
    let queue = JobQueue::new(runtime.db().clone(), Arc::new(ManualClock::at(1_000_000)));
    let mut wake_a = queue.subscribe_kind(KIND_A);
    let wake_b = queue.subscribe_kind(KIND_B);

    // 1. An unrelated DB write commits rows but wakes 0 job kinds.
    runtime
        .db()
        .write(Lane::Background, "test-unrelated", |tx| {
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS unrelated_test_rows (x INTEGER); \
                 INSERT INTO unrelated_test_rows (x) VALUES (1);",
            )?;
            Ok::<_, crate::db::DbError>(())
        })
        .await
        .unwrap();
    assert!(
        !wake_a.has_changed().unwrap(),
        "unrelated write must not wake A"
    );
    assert!(
        !wake_b.has_changed().unwrap(),
        "unrelated write must not wake B"
    );

    // 2. A rolled-back enqueue of KIND_A wakes 0 runners.
    let q_rollback = queue.clone();
    let rolled_back: Result<(), crate::db::DbError> = runtime
        .db()
        .write(Lane::Background, "test-rollback", move |tx| {
            q_rollback
                .enqueue(tx, KIND_A, "k-rollback", &())
                .map_err(|error| crate::db::DbError::WriteFailed {
                    operation: "enqueue".to_owned(),
                    cause: error.to_string(),
                })?;
            Err(crate::db::DbError::WriteFailed {
                operation: "abort".to_owned(),
                cause: "intentional rollback".to_owned(),
            })
        })
        .await;
    assert!(rolled_back.is_err());
    assert!(
        !wake_a.has_changed().unwrap(),
        "rolled-back enqueue must not wake A"
    );
    assert!(
        !wake_b.has_changed().unwrap(),
        "rolled-back enqueue must not wake B"
    );

    // 3. A committed enqueue of KIND_A wakes ONLY KIND_A (not KIND_B).
    let q_commit = queue.clone();
    runtime
        .db()
        .write(Lane::Background, "test-commit-a", move |tx| {
            q_commit.enqueue(tx, KIND_A, "k-commit", &())
        })
        .await
        .unwrap();
    assert!(
        wake_a.has_changed().unwrap(),
        "committed enqueue of A must wake A"
    );
    let _ = wake_a.borrow_and_update();
    assert!(
        !wake_b.has_changed().unwrap(),
        "committed enqueue of A must not wake B"
    );

    // 4. A separate JobQueue handle over the same Db wakes the same kind.
    let second_queue = JobQueue::new(runtime.db().clone(), Arc::new(ManualClock::at(1_000_000)));
    runtime
        .db()
        .write(Lane::Background, "test-commit-second-handle", move |tx| {
            second_queue.enqueue(tx, KIND_A, "k-commit-2", &())
        })
        .await
        .unwrap();
    assert!(
        wake_a.has_changed().unwrap(),
        "separate JobQueue handle on the same Db must wake A"
    );

    runtime.shutdown().await;
}
