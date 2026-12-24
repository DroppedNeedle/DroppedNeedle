//! Durability tests for the downloads module.
//!
//! Each test pins one crash-safety behavior against a scratch database
//! and throwaway directories: startup recovery classifies tasks from
//! their rows, failover hands work over only past the lease, and
//! orphan/quarantine sweeps fail closed. Nothing here touches the real
//! library.

use crate::common::Probe;
use droppedneedle_acquire::downloads;

use std::sync::Arc;
use std::time::Instant;

use droppedneedle_acquire::db::AcquireDb;
use droppedneedle_acquire::dispatch::DispatchOrigin;
use droppedneedle_acquire::downloads::journal::Journal;
use droppedneedle_acquire::downloads::worker::run_startup_recovery;
use droppedneedle_acquire::held::store::{
    EntryOrigin, GroupKey, HeldRoot, HeldRows, NewEntry, NewFile,
};
use droppedneedle_acquire::reason::Reason;
use droppedneedle_providers::health::ServiceHealth;

use crate::common::bundles::quiet_ticks;

fn mount_gone() -> TaskOutcome<'static> {
    TaskOutcome::new(Reason::DownloadFailed, "mount gone")
}
use downloads::quarantine::QuarantineReason;
use downloads::recovery::{FAILOVER_CLAIM_LIMIT, FAILOVER_LEASE_SECONDS, StartupAction};
use downloads::state::{AttemptDisposition, AttemptState};
use downloads::store::{NewTask, ReimportStart, TaskOutcome};
use downloads::{
    DownloadStore, OrphanDecision, OrphanEvidence, OrphanPolicy, PollSample, RetryPolicy,
    TaskStatus, Watchdog, WatchdogConfig, WatchdogOutcome, canonical_soulseek_identity,
    classify_startup, plan_retry,
};
use rusqlite::Connection;

/// Scratch directory, removed when the test ends.
fn scratch_dir(tag: &str) -> crate::common::ScratchDir {
    crate::common::ScratchDir::new(tag)
}

/// Scratch journal: a temp-file copy of the migrated database.
fn scratch_store(dir: &std::path::Path) -> Connection {
    crate::common::migrated_db(&dir.join("brief.db"));
    let conn = Connection::open(dir.join("brief.db")).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
    conn.execute(
        "INSERT INTO auth_users (id, display_name, role, created_at) VALUES ('u1', 'brief', 'user', 0)",
        [],
    )
    .unwrap();
    conn
}

fn new_task(id: &str) -> NewTask {
    NewTask {
        id: id.to_string(),
        user_id: "u1".to_string(),
        artist_name: "artist".to_string(),
        album_title: "album".to_string(),
        release_group_mbid: "rg-1".to_string(),
        origin: "user".to_string(),
        retry_count: 0,
    }
}

// Startup recovery reads rows only. Queued tasks re-dispatch; a task
// that was landing (processing with an acquiring, in-use, preserved or
// cleanup-pending attempt) resumes its landing and is never fetched
// again; a downloading or processing task resumes polling while a live
// attempt journaled its client handle, and restarts clean under its keys
// otherwise. Settled tasks are left alone.
#[tokio::test]
async fn startup_recovery_follows_the_task_rows() {
    use StartupAction::{Noop, Redispatch, RestartClean, ResumeLanding, ResumePoll};
    const HANDLE: &str =
        r#"{"source":"soulseek","username":"peer","filenames":["a.flac"],"job_name":""}"#;
    let attempts: [(&str, Option<(AttemptState, &str)>); 10] = [
        ("none", None),
        ("acquiring", Some((AttemptState::Acquiring, HANDLE))),
        ("acquiring-bare", Some((AttemptState::Acquiring, ""))),
        ("in-use", Some((AttemptState::InUse, HANDLE))),
        ("in-use-bare", Some((AttemptState::InUse, ""))),
        ("preserved", Some((AttemptState::Preserved, HANDLE))),
        ("cleanup", Some((AttemptState::CleanupPending, HANDLE))),
        ("removed", Some((AttemptState::WorkspaceRemoved, HANDLE))),
        ("complete", Some((AttemptState::Complete, HANDLE))),
        ("attention", Some((AttemptState::NeedsAttention, HANDLE))),
    ];
    let expected: [(TaskStatus, [StartupAction; 10]); 4] = [
        (TaskStatus::Queued, [Redispatch; 10]),
        (
            TaskStatus::Downloading,
            [
                RestartClean,
                ResumePoll,
                RestartClean,
                ResumePoll,
                RestartClean,
                RestartClean,
                RestartClean,
                RestartClean,
                RestartClean,
                RestartClean,
            ],
        ),
        (
            TaskStatus::Processing,
            [
                RestartClean,
                ResumeLanding,
                ResumeLanding,
                ResumeLanding,
                ResumeLanding,
                ResumeLanding,
                ResumeLanding,
                RestartClean,
                RestartClean,
                RestartClean,
            ],
        ),
        (TaskStatus::Failed, [Noop; 10]),
    ];
    let db = AcquireDb::scratch().unwrap();
    db.add_user("u1", "brief", "user").await.unwrap();
    let journal = Journal::new(db, quiet_ticks());
    let mut cases = Vec::new();
    for (status, actions) in expected {
        for ((attempt, row), action) in attempts.iter().zip(actions) {
            let id = format!("{}-{attempt}", status.as_str());
            let (task_id, row) = (id.clone(), *row);
            journal
                .run("test.seed", move |store| {
                    store.insert_task(&new_task(&task_id), 1.0)?;
                    if status != TaskStatus::Queued {
                        store.transition_task(&task_id, status, 1.0, None)?;
                    }
                    if let Some((state, handle)) = row {
                        store.insert_attempt(
                            &format!("{task_id}-a0"),
                            &task_id,
                            "soulseek",
                            0,
                            "",
                            handle,
                            state,
                            1.0,
                        )?;
                    }
                    Ok(())
                })
                .await
                .unwrap();
            cases.push((id, status, action));
        }
    }
    for (id, status, action) in &cases {
        let rows = journal.read_attempts(id).await.unwrap();
        assert_eq!(classify_startup(*status, &rows), *action, "{id}");
    }

    let report = run_startup_recovery(&journal).await.unwrap();
    let count = |wanted: &[StartupAction]| {
        cases
            .iter()
            .filter(|(_, _, action)| wanted.contains(action))
            .count()
    };
    assert_eq!(report.redispatched, count(&[Redispatch]));
    assert_eq!(report.resumed, count(&[ResumeLanding, ResumePoll]));
    assert_eq!(report.restarted, count(&[RestartClean]));
    for (id, status, action) in &cases {
        let now = journal.read_task(id).await.unwrap().unwrap().status;
        let after = if *action == RestartClean {
            TaskStatus::Queued
        } else {
            *status
        };
        assert_eq!(now, after, "{id}");
    }
}

/// One scratch store: a cleanup lease passes to a successor only once it
/// expires and a stale revision loses, terminal rows never move, and an
/// idempotency key answers the first task.
#[test]
fn the_task_store_hands_each_task_to_one_owner() {
    let dir = scratch_dir("one-owner");
    let conn = scratch_store(&dir);
    let store = DownloadStore::new(&conn);
    let now = 1_700_000_000.0;

    // Failover: the lease.
    store.insert_task(&new_task("lease"), now).unwrap();
    store
        .insert_attempt(
            "a1",
            "lease",
            "usenet",
            0,
            "droppedneedle-job",
            "{}",
            AttemptState::CleanupPending,
            now,
        )
        .unwrap();

    // First orchestrator claims the row.
    let claimed = store
        .claim_cleanup_attempts(
            "worker-a",
            now,
            FAILOVER_CLAIM_LIMIT,
            FAILOVER_LEASE_SECONDS,
        )
        .unwrap();
    assert_eq!(claimed.len(), 1);

    // A successor cannot steal the live lease.
    let stolen = store
        .claim_cleanup_attempts(
            "worker-b",
            now + 10.0,
            FAILOVER_CLAIM_LIMIT,
            FAILOVER_LEASE_SECONDS,
        )
        .unwrap();
    assert!(stolen.is_empty());

    // Past the lease, the successor takes over.
    let taken = store
        .claim_cleanup_attempts(
            "worker-b",
            now + FAILOVER_LEASE_SECONDS + 1.0,
            FAILOVER_CLAIM_LIMIT,
            FAILOVER_LEASE_SECONDS,
        )
        .unwrap();
    assert_eq!(taken.len(), 1);
    assert_eq!(taken[0].lease_owner.as_deref(), Some("worker-b"));

    // A revision-CAS transition against the stale revision fails instead
    // of clobbering the new owner's state.
    let stale = store
        .transition_attempt(
            "a1",
            claimed[0].row_revision,
            AttemptState::Complete,
            now,
            None,
            None,
            true,
        )
        .unwrap();
    assert!(stale.is_none());

    // Terminal rows never move, not even back to queued.
    store.insert_task(&new_task("done"), now).unwrap();
    store
        .transition_task("done", TaskStatus::Failed, now, None)
        .unwrap();
    assert!(
        store
            .transition_task("done", TaskStatus::Queued, now, None)
            .is_err()
    );
    // Finalizing into a non-terminal status is refused, not asserted.
    assert!(
        store
            .finalize_task_and_attempt("done", TaskStatus::Downloading, now, None, None, false)
            .is_err()
    );
    // Startup classification leaves misfed terminal rows alone.
    for status in [
        TaskStatus::Completed,
        TaskStatus::Partial,
        TaskStatus::Failed,
        TaskStatus::Cancelled,
    ] {
        assert_eq!(
            classify_startup(status, &[]),
            StartupAction::Noop,
            "{status:?}"
        );
    }

    // An idempotency key answers the task that claimed it first.
    store.insert_task(&new_task("task-a"), now).unwrap();
    assert!(
        store
            .claim_key("dispatch:k1", "task-a", "dispatch", now)
            .unwrap()
    );
    assert!(
        !store
            .claim_key("dispatch:k1", "task-b", "dispatch", now)
            .unwrap()
    );
    assert_eq!(
        store.task_id_for_key("dispatch:k1").unwrap().as_deref(),
        Some("task-a")
    );
    assert_eq!(store.task_id_for_key("dispatch:missing").unwrap(), None);
}

#[test]
fn stale_tasks_reap_failed_but_keep_their_attempts() {
    let dir = scratch_dir("reap");
    let conn = scratch_store(&dir);
    let store = DownloadStore::new(&conn);
    let now = 1_700_000_000.0;

    store.insert_task(&new_task("dead"), now - 7200.0).unwrap();
    store
        .transition_task("dead", TaskStatus::Downloading, now - 7200.0, None)
        .unwrap();
    store
        .insert_attempt(
            "a-dead",
            "dead",
            "soulseek",
            0,
            "",
            "{}",
            AttemptState::InUse,
            now - 7200.0,
        )
        .unwrap();

    // Failing a dead task preserves its attempt, so cleanup evidence survives.
    store
        .finalize_task_and_attempt(
            "dead",
            TaskStatus::Failed,
            now,
            Some(TaskOutcome::new(
                Reason::DownloadFailed,
                "Download interrupted - no progress after a restart",
            )),
            Some("a-dead"),
            true,
        )
        .unwrap();
    let task = store.get_task("dead").unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Failed);
    assert!(task.completed_at.is_some());
    let attempt = store.get_attempt("a-dead").unwrap().unwrap();
    assert_eq!(attempt.state, AttemptState::Preserved);
}

#[test]
fn auto_retry_sweep_honors_backoff_newest_wins_and_held_gate() {
    let dir = scratch_dir("retry");
    let conn = scratch_store(&dir);
    let store = DownloadStore::new(&conn);
    let now = 1_700_000_000.0;
    let policy = RetryPolicy::default();

    assert_eq!(policy.next_retry_at(0, now, "failed"), Some(now + 900.0));
    assert_eq!(policy.next_retry_at(6, now, "failed"), None);
    assert_eq!(policy.next_retry_at(0, now, "completed"), None);

    // Original failure plus its retry successor: only the newest seeds.
    let mut first = new_task("orig");
    first.release_group_mbid = "rg-retry".to_string();
    store.insert_task(&first, now - 10_000.0).unwrap();
    store
        .transition_task(
            "orig",
            TaskStatus::Failed,
            now - 9000.0,
            Some(TaskOutcome::new(Reason::DownloadFailed, "peer vanished")),
        )
        .unwrap();
    let mut second = new_task("orig-r1");
    second.release_group_mbid = "rg-retry".to_string();
    second.origin = "retry".to_string();
    second.retry_count = 1;
    store.insert_task(&second, now - 8000.0).unwrap();
    store
        .transition_task(
            "orig-r1",
            TaskStatus::Failed,
            now - 7000.0,
            Some(TaskOutcome::new(Reason::DownloadFailed, "peer vanished")),
        )
        .unwrap();

    // A failed upgrade never auto-retries.
    let mut upgrade = new_task("up");
    upgrade.release_group_mbid = "rg-retry".to_string();
    upgrade.origin = "upgrade".to_string();
    store.insert_task(&upgrade, now - 6000.0).unwrap();
    store
        .transition_task("up", TaskStatus::Failed, now - 5000.0, None)
        .unwrap();

    let retryable = store.list_retryable(6).unwrap();
    let ids: Vec<&str> = retryable.iter().map(|task| task.id.as_str()).collect();
    assert_eq!(ids, vec!["orig-r1"]);

    // A held track pauses auto-retry for its task, while its entry is open.
    let held = HeldRows::new(&conn);
    let (entry, _) = held
        .hold(
            &NewEntry {
                user_id: Some("u1".to_owned()),
                origin: EntryOrigin::Download,
                key: GroupKey::Album("rg-retry".to_owned()),
                release_group_mbid: Some("rg-retry".to_owned()),
                recording_mbid: None,
                drop_item_id: None,
                artist_name: None,
                album_title: None,
            },
            &[NewFile {
                source_task_id: Some("orig-r1".to_owned()),
                ..NewFile::new(HeldRoot::Held, "01.flac", Reason::WeakMatch, "soulseek")
            }],
            1,
        )
        .unwrap();
    assert!(held.ask_holds("orig-r1").unwrap());
    assert!(
        !held.ask_holds("up").unwrap(),
        "an upgrade of the album waits on no request's file"
    );
    held.release(entry, 2).unwrap();
    assert!(held.claim(entry).unwrap());
    assert!(
        held.ask_holds("orig-r1").unwrap(),
        "an entry being acted on is open"
    );

    // Retry spawns keep the original terminal and carry the generation.
    let spawn = plan_retry("orig-r1", TaskStatus::Failed, "retry", 1).unwrap();
    assert_eq!(spawn.task_id, "orig-r1-r2");
    assert_eq!(spawn.origin, DispatchOrigin::Retry);
    assert_eq!(spawn.retry_count, 2);
    let upgrade_spawn = plan_retry("up", TaskStatus::Failed, "upgrade", 0).unwrap();
    assert_eq!(upgrade_spawn.origin, DispatchOrigin::Upgrade);
    assert!(plan_retry("live", TaskStatus::Downloading, "user", 0).is_none());
}

/// A copy of a track already held is not held twice, so a later download
/// for the same album owns no held file of its own. It waits on the held
/// one all the same: retrying it would only download another copy into the
/// same hold.
#[test]
fn a_held_track_pauses_later_tasks_for_its_album() {
    let dir = scratch_dir("held-ask");
    let conn = scratch_store(&dir);
    let store = DownloadStore::new(&conn);
    let now = 1_700_000_000.0;
    for (id, group, origin, at) in [
        ("first", "rg-held", "user", now - 9000.0),
        ("again", "rg-held", "wanted", now - 5000.0),
        ("elsewhere", "rg-other", "user", now - 5000.0),
        ("up", "rg-up", "upgrade", now - 9000.0),
        ("asked", "rg-up", "user", now - 5000.0),
    ] {
        let mut task = new_task(id);
        task.release_group_mbid = group.to_owned();
        task.origin = origin.to_owned();
        store.insert_task(&task, at).unwrap();
        store
            .transition_task(
                id,
                TaskStatus::Failed,
                at + 100.0,
                Some(TaskOutcome::new(Reason::TargetOccupied, "occupied")),
            )
            .unwrap();
    }
    let held = HeldRows::new(&conn);
    for (group, task) in [("rg-held", "first"), ("rg-up", "up")] {
        held.hold(
            &NewEntry {
                user_id: Some("u1".to_owned()),
                origin: EntryOrigin::Download,
                key: GroupKey::Album(group.to_owned()),
                release_group_mbid: Some(group.to_owned()),
                recording_mbid: None,
                drop_item_id: None,
                artist_name: None,
                album_title: None,
            },
            &[NewFile {
                source_task_id: Some(task.to_owned()),
                ..NewFile::new(
                    HeldRoot::Held,
                    "01.flac",
                    Reason::TargetOccupied,
                    "soulseek",
                )
            }],
            1,
        )
        .unwrap();
    }

    let mut live = new_task("live");
    live.release_group_mbid = "rg-held".to_owned();
    store.insert_task(&live, now).unwrap();
    store
        .transition_task("live", TaskStatus::Downloading, now, None)
        .unwrap();

    assert!(held.ask_holds("again").unwrap());
    assert!(!held.holds_own_file("again").unwrap());
    assert!(!held.ask_holds("elsewhere").unwrap());
    assert!(
        !held.ask_holds("live").unwrap(),
        "a download still running shows its own state"
    );
    assert!(held.ask_holds("up").unwrap(), "an upgrade's own file");
    assert!(
        !held.ask_holds("asked").unwrap(),
        "an upgrade's held file never pauses a request"
    );
    let ids = ["again", "elsewhere", "live", "up", "asked"].map(str::to_owned);
    let holding = held.asks_holding(&ids).unwrap();
    assert_eq!(
        holding,
        ["again", "up"].map(str::to_owned).into_iter().collect()
    );
}

/// Quarantine rows expire and clear on a manual retry, and a suspect file
/// moves only into the sandbox, never under a stamp that escapes it.
#[test]
fn quarantine_expires_and_holds_files_only_in_its_sandbox() {
    let dir = scratch_dir("quar");
    let conn = scratch_store(&dir);
    let store = DownloadStore::new(&conn);
    let now = 1_700_000_000.0;
    let ttl = 7.0 * 24.0 * 3600.0;

    let identity = canonical_soulseek_identity("Peer\\Music\\Album");
    store
        .record_quarantine(
            "soulseek",
            &identity,
            QuarantineReason::VerifyFailed.as_str(),
            None,
            Some("rg-1"),
            now,
            ttl,
        )
        .unwrap();
    let live = store.load_quarantine_set(now + 60.0, ttl).unwrap();
    assert_eq!(live, vec![("soulseek".to_string(), identity.clone())]);

    // Expired entries disappear from reads and are pruned by the next write.
    assert!(
        store
            .load_quarantine_set(now + ttl + 1.0, ttl)
            .unwrap()
            .is_empty()
    );
    store
        .record_quarantine(
            "usenet",
            "job-1",
            QuarantineReason::Corrupt.as_str(),
            None,
            None,
            now + ttl + 2.0,
            ttl,
        )
        .unwrap();
    let stored: Vec<String> = conn
        .prepare("SELECT identity FROM download_quarantine ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(stored, vec!["job-1"]);

    // Manual retry clears the album scope so the release is reconsidered.
    store
        .record_quarantine(
            "soulseek",
            &identity,
            QuarantineReason::VerifyFailed.as_str(),
            None,
            Some("rg-1"),
            now + ttl + 3.0,
            ttl,
        )
        .unwrap();
    assert_eq!(store.delete_quarantine_for_album("rg-1").unwrap(), 1);
}

#[test]
fn orphan_reconcile_removes_only_proven_debris() {
    let policy = OrphanPolicy::default();
    let name = "droppedneedle-0123456789abcdef0123456789abcdef-3";
    let settled = OrphanEvidence {
        has_cleanup_debt: false,
        task_active: false,
        bundles_settled: true,
        mount_healthy: true,
        client_job_active: false,
        age_seconds: 7.0 * 3600.0,
    };
    assert_eq!(
        policy.evaluate(name, false, Some(settled)),
        OrphanDecision::Remove
    );

    // Every ambiguous answer keeps the folder.
    let ambiguous = [
        OrphanEvidence {
            has_cleanup_debt: true,
            ..settled
        },
        OrphanEvidence {
            task_active: true,
            ..settled
        },
        OrphanEvidence {
            bundles_settled: false,
            ..settled
        },
        OrphanEvidence {
            mount_healthy: false,
            ..settled
        },
        OrphanEvidence {
            client_job_active: true,
            ..settled
        },
        OrphanEvidence {
            age_seconds: 60.0,
            ..settled
        },
    ];
    for evidence in ambiguous {
        assert_eq!(
            policy.evaluate(name, false, Some(evidence)),
            OrphanDecision::Keep
        );
    }
    assert_eq!(policy.evaluate(name, false, None), OrphanDecision::Keep);

    // Foreign names and symlinks are never touched.
    assert_eq!(
        policy.evaluate("someones-album", false, Some(settled)),
        OrphanDecision::Ignore
    );
    assert_eq!(
        policy.evaluate(name, true, Some(settled)),
        OrphanDecision::Ignore
    );

    // End to end over a fake complete dir: only the proven debris goes.
    let mount = scratch_dir("complete");
    let debris = mount.join(name);
    std::fs::create_dir_all(&debris).unwrap();
    std::fs::write(debris.join("01.flac"), b"audio").unwrap();
    let foreign = mount.join("someones-album");
    std::fs::create_dir_all(&foreign).unwrap();

    let mut removed = 0;
    for entry in std::fs::read_dir(&mount).unwrap() {
        let entry = entry.unwrap();
        let entry_name = entry.file_name().to_str().unwrap().to_string();
        let is_symlink = entry.file_type().unwrap().is_symlink();
        if policy.evaluate(&entry_name, is_symlink, Some(settled)) == OrphanDecision::Remove {
            std::fs::remove_dir_all(entry.path()).unwrap();
            removed += 1;
        }
    }
    assert_eq!(removed, 1);
    assert!(!debris.exists());
    assert!(foreign.exists());
}

#[test]
fn watchdog_orders_terminal_ceiling_stall_and_queue() {
    let watchdog = Watchdog::new(WatchdogConfig::default());
    let base = PollSample {
        elapsed_seconds: 10.0,
        idle_seconds: 0.0,
        has_active_transfer: true,
        downloaded_bytes: 100,
        all_terminal: false,
        all_succeeded: false,
        materialize_wait_seconds: 0.0,
    };
    assert_eq!(watchdog.evaluate(&base), WatchdogOutcome::Continue);

    let done = PollSample {
        all_terminal: true,
        all_succeeded: true,
        ..base.clone()
    };
    assert_eq!(watchdog.evaluate(&done), WatchdogOutcome::Completed);
    let failed = PollSample {
        all_terminal: true,
        all_succeeded: false,
        ..base.clone()
    };
    assert_eq!(watchdog.evaluate(&failed), WatchdogOutcome::Terminal);

    let over = PollSample {
        elapsed_seconds: 6.0 * 3600.0 + 1.0,
        ..base.clone()
    };
    assert_eq!(watchdog.evaluate(&over), WatchdogOutcome::Deadline);

    let stalled = PollSample {
        idle_seconds: 31.0 * 60.0,
        ..base.clone()
    };
    assert_eq!(watchdog.evaluate(&stalled), WatchdogOutcome::Stalled);

    let queued = PollSample {
        has_active_transfer: false,
        downloaded_bytes: 0,
        idle_seconds: 121.0 * 60.0,
        elapsed_seconds: 121.0 * 60.0,
        materialize_wait_seconds: 0.0,
        ..base.clone()
    };
    assert_eq!(watchdog.evaluate(&queued), WatchdogOutcome::QueuedTimeout);

    // Past the stall mark with no active transfer and past the materialize
    // window: the materialize fast-fail fires first.
    let never_materialized = PollSample {
        has_active_transfer: false,
        downloaded_bytes: 0,
        idle_seconds: 31.0 * 60.0,
        materialize_wait_seconds: 120.0,
        ..base.clone()
    };
    assert_eq!(
        watchdog.evaluate(&never_materialized),
        WatchdogOutcome::MaterializeTimeout
    );
}

/// Reimport needs a failed or partial task whose attempt still names its
/// files and moves it to processing with its error cleared. Kept files go
/// to cleanup after 90 days or when their task stops, and a reimport and
/// cleanup each take the attempt by compare and set, so neither works on
/// files the other has.
#[test]
fn reimport_and_cleanup_never_share_kept_files() {
    // Case "reimport": the guard is keyed on the attempt journal.
    let dir = scratch_dir("reimport");
    let conn = scratch_store(&dir);
    let now = 1_700_000_000.0;
    let store = DownloadStore::new(&conn);
    for id in ["kept", "bare", "live"] {
        store.insert_task(&new_task(id), now).unwrap();
    }
    let handle = r#"{"source":"soulseek","username":"peer","filenames":["a.flac"],"job_name":""}"#;
    store
        .insert_attempt(
            "kept-a0",
            "kept",
            "soulseek",
            0,
            "",
            handle,
            AttemptState::Preserved,
            now,
        )
        .unwrap();
    store
        .insert_attempt(
            "live-a0",
            "live",
            "soulseek",
            0,
            "",
            handle,
            AttemptState::InUse,
            now,
        )
        .unwrap();
    store
        .transition_task("kept", TaskStatus::Failed, now, Some(mount_gone()))
        .unwrap();
    store
        .transition_task("bare", TaskStatus::Failed, now, Some(mount_gone()))
        .unwrap();

    assert!(store.is_reimportable("kept").unwrap());
    assert!(!store.is_reimportable("bare").unwrap());
    assert!(!store.is_reimportable("live").unwrap());
    assert!(!store.is_reimportable("missing").unwrap());

    assert_eq!(
        store.begin_reimport("kept", "kept-a0", now).unwrap(),
        ReimportStart::Begun
    );
    let row = store.get_task("kept").unwrap().unwrap();
    assert_eq!(row.status, TaskStatus::Processing);
    assert!(row.error_message.is_none());
    assert!(row.completed_at.is_none());
    assert_eq!(
        store.begin_reimport("kept", "kept-a0", now).unwrap(),
        ReimportStart::NotReimportable,
        "already running"
    );
    assert_eq!(
        store.begin_reimport("live", "live-a0", now).unwrap(),
        ReimportStart::NotReimportable
    );
    assert_eq!(
        store.begin_reimport("missing", "missing-a0", now).unwrap(),
        ReimportStart::NotReimportable
    );

    // Case "kept files": a reimport that started keeps them past the 90
    // days, a reimport takes back files cleanup has not leased yet, and
    // files cleanup has leased are never reimported. Its own store, so the
    // 90-day release sees only these rows.
    let dir = scratch_dir("kept-files");
    let conn = scratch_store(&dir);
    let store = DownloadStore::new(&conn);
    let now = 100.0 * 86_400.0;
    let kept_before = now - 90.0 * 86_400.0;
    let handle = r#"{"source":"soulseek","username":"peer","filenames":["a.flac"],"job_name":""}"#;
    for (id, state) in [
        ("young", AttemptState::Preserved),
        ("old", AttemptState::Preserved),
        ("reimported", AttemptState::Preserved),
        ("stopped", AttemptState::Preserved),
        ("leased", AttemptState::CleanupPending),
        ("taken", AttemptState::CleanupPending),
    ] {
        store.insert_task(&new_task(id), 1.0).unwrap();
        store
            .insert_attempt(
                &format!("{id}-a0"),
                id,
                "soulseek",
                0,
                "",
                handle,
                state,
                1.0,
            )
            .unwrap();
        store
            .transition_task(id, TaskStatus::Failed, 1.0, Some(mount_gone()))
            .unwrap();
    }
    conn.execute(
        "UPDATE download_attempts SET completed_at = ?1 WHERE task_id = 'young'",
        [((now - 89.0 * 86_400.0) * 1000.0) as i64],
    )
    .unwrap();
    conn.execute(
        "UPDATE download_attempts SET lease_owner = 'cleaner', lease_expires_at = ?1 \
         WHERE task_id = 'leased'",
        [((now + 60.0) * 1000.0) as i64],
    )
    .unwrap();
    let state = |task: &str| {
        let id = format!("{task}-a0");
        store.get_attempt(&id).unwrap().unwrap().state
    };

    // A reimport that started first keeps its files past the 90 days.
    assert_eq!(
        store
            .begin_reimport("reimported", "reimported-a0", now)
            .unwrap(),
        ReimportStart::Begun
    );
    conn.execute(
        "UPDATE download_attempts SET completed_at = 1.0, updated_at = 1.0 \
         WHERE task_id = 'reimported'",
        [],
    )
    .unwrap();
    // A reimport takes back files cleanup has not leased yet.
    assert_eq!(
        store.begin_reimport("taken", "taken-a0", now).unwrap(),
        ReimportStart::Begun
    );
    assert_eq!(state("taken"), AttemptState::Preserved);
    // Stopping a failed task hands its kept files to cleanup at once.
    let stopped = store.get_task("stopped").unwrap().unwrap();
    store.stop_task(&stopped, now).unwrap();
    assert_eq!(state("stopped"), AttemptState::CleanupPending);

    let released = store.release_kept(now, kept_before).unwrap();
    assert_eq!(released, vec![("old-a0".to_owned(), "old".to_owned())]);
    assert_eq!(state("young"), AttemptState::Preserved);
    assert_eq!(state("reimported"), AttemptState::Preserved);
    assert_eq!(state("old"), AttemptState::CleanupPending);
    let old = store.get_attempt("old-a0").unwrap().unwrap();
    assert_eq!(old.disposition, AttemptDisposition::Discard);

    // Files cleanup has leased are not reimported.
    let claimed = store
        .claim_cleanup_attempts("cleaner", now, 10, 60.0)
        .unwrap();
    assert!(claimed.iter().any(|attempt| attempt.id == "old-a0"));
    for task in ["old", "leased"] {
        assert_eq!(
            store
                .begin_reimport(task, &format!("{task}-a0"), now)
                .unwrap(),
            ReimportStart::FilesGone,
            "{task}"
        );
        assert_eq!(
            store.get_task(task).unwrap().unwrap().status,
            TaskStatus::Failed
        );
    }
}

// A download whose temporary files keep failing to clear shows on service
// health with a warning once its retried cleanup has failed three
// times, and the warning clears as soon as a cleanup succeeds.
#[tokio::test]
async fn failing_cleanup_shows_on_service_health_until_it_clears() {
    let db = AcquireDb::scratch().unwrap();
    db.add_user("u1", "brief", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    journal
        .run("test.seed", |store| {
            store.insert_task(&new_task("t1"), 1_000.0)?;
            store.transition_task("t1", TaskStatus::Cancelled, 1_000.0, None)?;
            store.insert_attempt(
                "t1-a0",
                "t1",
                "plugin:fixed",
                0,
                "fixed-t1-0",
                "{}",
                AttemptState::CleanupPending,
                1_000.0,
            )
        })
        .await
        .unwrap();
    let dir = db.path().parent().unwrap().to_path_buf();
    let platform = crate::common::TestPlatform::on(db.db(), &dir).build().await;
    let (library, _) = crate::common::library::library_at(&platform);
    let source = crate::common::acquire::FixedPlugin::install(&platform, library.core.clone());
    source.serve(&dir.join("staging/downloads"), &[]);
    source.fail_discards(true);
    let health = Arc::new(ServiceHealth::new());
    let worker = crate::common::acquire::worker_with(
        &platform,
        source.host.clone(),
        journal.clone(),
        &platform.settings,
        dir.join("slskd"),
        Arc::new(droppedneedle_acquire::target::Targets::new(
            journal.clone(),
            Arc::new(crate::common::acquire::FixedAlbums::default()),
            crate::common::bundles::closed_catalog(journal.db().db()).await,
        )),
        Arc::new(droppedneedle_acquire::landing::LandingService::new(
            journal,
            Arc::new(
                droppedneedle_acquire::landing::library::LibraryLanding::new(
                    &library,
                    library.imports.releases.clone(),
                ),
            ),
            platform.settings.live(),
            dir.join("held"),
            platform.settings.live(),
            platform.settings.live(),
        )),
        health.clone(),
        droppedneedle_kernel::events::EventHub::new(),
    );
    // Each failed cleanup backs off; make the row due again without waiting.
    let due_now = || {
        db.write("test.due", |tx| {
            tx.execute("UPDATE download_attempts SET next_retry_at = 0", [])?;
            Ok(())
        })
    };

    for pass in 1..=2 {
        due_now().await.unwrap();
        worker.run_once(pass).await;
        assert!(
            health.current(Instant::now()).is_empty(),
            "failure {pass} is a blip"
        );
    }
    due_now().await.unwrap();
    worker.run_once(3).await;
    let live = health.current(Instant::now());
    assert_eq!(live.len(), 1, "{live:?}");
    assert_eq!(live[0].service, "acquisition_cleanup");
    assert_eq!(live[0].capability, "source files");
    assert_eq!(
        live[0].message,
        "Temporary files couldn't be removed for 1 download. \
         Your library is safe. Retrying automatically."
    );

    source.fail_discards(false);
    due_now().await.unwrap();
    worker.run_once(4).await;
    assert!(health.current(Instant::now()).is_empty());
}

// Up to three songs are looked up at once, each holding a transfer slot
// until it starts or fails: a slow search leaves another song free to
// start, the transfer cap still holds, a song cancelled during its search
// is never handed to the client, and a worker rebuilt mid-search hands each
// song over once. Live downloads are checked beside the lookups, never
// behind them: a finished one starts importing while a search is held, and
// nothing is polled while nothing downloads.
#[tokio::test]
async fn song_lookups_overlap_inside_the_transfer_cap() {
    use crate::common::acquire::{FixedAlbums, FixedPlugin, save_policy, worker_over};
    use droppedneedle_acquire::downloads::store::TaskDetails;

    let db = AcquireDb::scratch().unwrap();
    db.add_user("u1", "brief", "user").await.unwrap();
    let dir = db.path().parent().unwrap().to_path_buf();
    let platform = crate::common::TestPlatform::on(db.db(), &dir).build().await;
    let (library, _) = crate::common::library::library_at(&platform);
    let source = FixedPlugin::install(&platform, library.core.clone());
    source.serve(&dir.join("downloads"), &[]);
    source.set_running(true);
    let cap = |slots| {
        save_policy(&platform.settings, |policy| {
            policy.search_review = "off".to_owned();
            policy.max_concurrent_downloads = slots;
        });
    };
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let queue = |songs: &'static [&'static str], first: usize| {
        journal.run("test.queue", move |store| {
            for (n, song) in songs.iter().enumerate() {
                let n = first + n;
                let task = NewTask {
                    release_group_mbid: format!("rg-{n}"),
                    ..new_task(song)
                };
                store.insert_track_task(&task, &format!("rec-{n}"), n as f64)?;
                let details = TaskDetails {
                    track_title: Some((*song).to_owned()),
                    ..Default::default()
                };
                store.set_task_details(song, &details, n as f64)?;
            }
            Ok(())
        })
    };
    queue(&["Amber", "Birch", "Cedar", "Dune", "Elm"], 0)
        .await
        .unwrap();
    let worker = || {
        worker_over(
            &db,
            journal.clone(),
            &platform.settings,
            dir.join("slskd"),
            Arc::new(FixedAlbums::default()),
            Some(source.host.clone()),
            platform.events.clone(),
        )
    };
    let first = worker().await.0;
    let run = |worker: &Arc<downloads::worker::DownloadWorker>, pass| {
        let worker = worker.clone();
        tokio::spawn(async move { worker.work_once(pass).await })
    };
    // A poll round that runs beside a held lookup, never behind it.
    let poll = |worker: &Arc<downloads::worker::DownloadWorker>| {
        let worker = worker.clone();
        async move {
            tokio::time::timeout(std::time::Duration::from_secs(10), worker.poll_once())
                .await
                .expect("the poll round ran beside the held lookup")
        }
    };

    // Nothing downloads yet: no round asks for another.
    assert!(!poll(&first).await);

    // Amber's search is slow. Birch starts beside it, and the two fill the
    // cap of 2, so Cedar waits.
    cap(2);
    let gate = source.hold("Amber");
    let pass = run(&first, 1);
    source.held().await;
    source.added("Birch").await;
    gate.close();
    pass.await.unwrap();
    assert_eq!(source.adds(), ["Birch", "Amber"]);

    // Cedar is cancelled while its search runs: it never reaches the
    // client, and Dune takes the slot it held. Amber and Birch are polled
    // meanwhile, and while they download the rounds keep coming.
    cap(3);
    let gate = source.hold("Cedar");
    let pass = run(&first, 2);
    source.held().await;
    assert!(poll(&first).await);
    journal
        .run("test.cancel", |store| {
            store.cancel_task("Cedar", 10.0).map(|_| ())
        })
        .await
        .unwrap();
    gate.close();
    pass.await.unwrap();
    assert_eq!(source.adds(), ["Birch", "Amber", "Dune"]);

    // The worker stops while Elm's search runs; the one built next hands
    // Elm over once.
    cap(4);
    let gate = source.hold("Elm");
    let pass = run(&first, 3);
    source.held().await;
    pass.abort();
    assert!(pass.await.unwrap_err().is_cancelled());
    gate.close();
    let next = worker().await.0;
    next.work_once(4).await;
    assert_eq!(source.adds(), ["Birch", "Amber", "Dune", "Elm"]);
    for (song, attempts) in [
        ("Amber", 1),
        ("Birch", 1),
        ("Cedar", 0),
        ("Dune", 1),
        ("Elm", 1),
    ] {
        assert_eq!(
            journal.read_attempts(song).await.unwrap().len(),
            attempts,
            "{song}"
        );
    }

    // The four downloads finish while Fir's search is held: the poll round
    // starts their imports at once, without waiting for the lookup.
    queue(&["Fir"], 5).await.unwrap();
    cap(5);
    let gate = source.hold("Fir");
    let pass = run(&next, 5);
    source.held().await;
    source.set_running(false);
    poll(&next).await;
    for song in ["Amber", "Birch", "Dune", "Elm"] {
        let task = journal.read_task(song).await.unwrap().unwrap();
        assert_ne!(task.status, TaskStatus::Downloading, "{song}");
    }
    gate.close();
    pass.await.unwrap();
    next.wait_for_landings().await;
}

const HELD_GROUP: &str = "6d0b7a1e-0000-4000-8000-0000000000a1";
const HELD_RELEASE: &str = "6d0b7a1e-0000-4000-8000-0000000000a2";

const LIVE_GROUP: &str = "6d0b7a1e-0000-4000-8000-0000000000a3";
const LIVE_RELEASE: &str = "6d0b7a1e-0000-4000-8000-0000000000a4";
const DELUXE_RELEASE: &str = "6d0b7a1e-0000-4000-8000-0000000000a5";
const REMASTER_RELEASE: &str = "6d0b7a1e-0000-4000-8000-0000000000a6";
const MYSTERONS: &str = "6d0b7a1e-0000-4000-8000-0000000000c0";
const SOUR_TIMES: &str = "6d0b7a1e-0000-4000-8000-0000000000c1";

use crate::common::library::LookupOnlyReleases;

/// Portishead's "Dummy" with two tracks.
fn held_release() -> droppedneedle_library::matching::Release {
    portishead(
        HELD_RELEASE,
        HELD_GROUP,
        "Dummy",
        &[(MYSTERONS, "Mysterons"), (SOUR_TIMES, "Sour Times")],
    )
}

/// A Portishead album with the tracks `(recording, title)`; each track's
/// id is made from the release's, so no two releases share one.
fn portishead(
    id: &str,
    group: &str,
    title: &str,
    tracks: &[(&str, &str)],
) -> droppedneedle_library::matching::Release {
    use droppedneedle_library::matching::{CreditedArtist, Release, ReleaseMedium, ReleaseTrack};
    Release {
        id: id.to_owned(),
        release_group_id: group.to_owned(),
        title: title.to_owned(),
        artists: vec![CreditedArtist {
            id: "8f6bd1e4-fbe1-4f50-aa9b-94c450ec0f11".to_owned(),
            name: "Portishead".to_owned(),
            sort_name: Some("Portishead".to_owned()),
            join: String::new(),
            disambiguation: None,
        }],
        status: Some("Official".to_owned()),
        media: vec![ReleaseMedium {
            position: 1,
            format: Some("CD".to_owned()),
            title: None,
            track_count: tracks.len() as u32,
        }],
        tracks: tracks
            .iter()
            .enumerate()
            .map(|(index, (recording, title))| ReleaseTrack {
                isrcs: Vec::new(),
                genres: Vec::new(),
                id: format!("{}b{}{index}", &id[..id.len() - 3], &id[id.len() - 1..]),
                recording_id: (*recording).to_owned(),
                title: (*title).to_owned(),
                artists: Vec::new(),
                disc: 1,
                position: index as u32 + 1,
                absolute_position: index as u32 + 1,
                length_ms: None,
            })
            .collect(),
        ..Release::default()
    }
}

/// A held copy in `dir`: a library fixture tagged as track `track`.
fn held_copy(dir: &std::path::Path, name: &str, fixture: &str, title: &str, track: u32) {
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::{TagEdit, save_tags};
    std::fs::create_dir_all(dir).expect("held dir");
    let path = dir.join(name);
    let source = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/library")
        .join(fixture);
    std::fs::copy(source, &path).expect("copy fixture");
    let edits = vec![
        TagEdit::new(TagField::Title, vec![title.to_owned()]),
        TagEdit::new(TagField::Artist, vec!["Portishead".to_owned()]),
        TagEdit::new(TagField::AlbumArtist, vec!["Portishead".to_owned()]),
        TagEdit::new(TagField::Album, vec!["Dummy".to_owned()]),
        TagEdit::new(TagField::TrackNumber, vec![track.to_string()]),
    ];
    save_tags(&path, &edits).expect("tags save");
}

/// Hold the files `(path, track, reason)` in a new download entry of
/// u-ada's under `key`, in `state`. Answers the entry.
async fn seed_held(
    db: &AcquireDb,
    key: &str,
    state: &str,
    files: Vec<(&str, droppedneedle_library::matching::ReleaseTrack, Reason)>,
) -> i64 {
    seed_held_on(db, key, HELD_GROUP, HELD_RELEASE, state, files).await
}

/// [`seed_held`] for an entry about album `group` whose files are paired
/// to tracks of `release`.
async fn seed_held_on(
    db: &AcquireDb,
    key: &str,
    group: &'static str,
    release: &'static str,
    state: &str,
    files: Vec<(&str, droppedneedle_library::matching::ReleaseTrack, Reason)>,
) -> i64 {
    let (key, state) = (key.to_owned(), state.to_owned());
    let files: Vec<(String, String, String, u32, &'static str)> = files
        .into_iter()
        .map(|(path, track, reason)| {
            (
                path.to_owned(),
                track.id,
                track.recording_id,
                track.position,
                reason.code(),
            )
        })
        .collect();
    db.write("test.held", move |tx| {
        tx.execute(
            "INSERT INTO acquire_held_entries (user_id, origin, group_key, \
             release_group_mbid, state, created_at, expires_at) VALUES ('u-ada', \
             'download', ?1, ?2, ?3, 1, 9999999999999)",
            rusqlite::params![key, group, state],
        )?;
        let entry = tx.last_insert_rowid();
        for (path, track, recording, position, reason) in &files {
            tx.execute(
                "INSERT INTO acquire_held_files (entry_id, root, path, original_name, \
                 release_mbid, release_track_mbid, recording_mbid, disc_number, \
                 track_number, reason, source, state, created_at) VALUES (?1, 'held', ?2, \
                 ?2, ?3, ?4, ?5, 1, ?6, ?7, 'soulseek', 'held', 1)",
                rusqlite::params![entry, path, release, track, recording, position, reason],
            )?;
        }
        Ok(entry)
    })
    .await
    .expect("held rows")
}

/// An entry's state, tries and next try.
fn retry_of(db: &AcquireDb, entry: i64) -> (String, i64, Option<i64>) {
    db.db().row(
        "SELECT state, retry_tries, retry_at FROM acquire_held_entries WHERE id = ?1",
        rusqlite::params![entry],
    )
}

/// A held file's state and reason, by its path.
fn held_file(db: &AcquireDb, path: &str) -> (String, String) {
    db.db().row(
        "SELECT state, reason FROM acquire_held_files WHERE path = ?1",
        rusqlite::params![path],
    )
}

/// A file held because its place in the library was taken is retried by
/// itself, exactly as its owner pressing Retry: at the first pass, then 5
/// and 15 minutes later while the place stays taken, and it goes in at the
/// pass after the place is freed. A file a person decides on, in the same
/// entry, is never touched, and an entry a person is acting on is skipped.
const MINUTE: i64 = 60_000;

/// The held list over a real library on a scratch database, with
/// MusicBrainz as `releases` and the clock in the test's hands.
struct HeldRig {
    clock: Arc<droppedneedle_kernel::test_support::ManualClock>,
    db: AcquireDb,
    acquire: droppedneedle_acquire::AcquireSetup,
    music: std::path::PathBuf,
    held_dir: std::path::PathBuf,
    _platform: droppedneedle_kernel::platform::Platform,
    _scratch: AcquireDb,
}

impl HeldRig {
    async fn new(releases: Vec<droppedneedle_library::matching::Release>) -> Self {
        use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
        use droppedneedle_kernel::test_support::ManualClock;

        let scratch = AcquireDb::scratch().expect("scratch db");
        let clock = Arc::new(ManualClock::at(1_800_000_000_000));
        let db = AcquireDb::new(scratch.db().clone(), clock.clone());
        db.add_user("u-ada", "Ada", "user").await.expect("user");
        let dir = scratch.path().parent().expect("scratch dir").to_path_buf();
        let config = Arc::new(
            ConfigStore::scratch(&dir, Crypto::from_key_bytes(&[7u8; 32]).expect("key"))
                .expect("config"),
        );
        let platform = crate::common::TestPlatform::on(db.db(), &dir)
            .clock(clock.clone())
            .settings(config)
            .build()
            .await;
        let (library, _) = crate::common::library::library_at(&platform);
        let music = dir.join("music");
        std::fs::create_dir_all(&music).expect("music root");
        library
            .scans
            .add_root(
                Some("music".to_owned()),
                music.to_string_lossy().into_owned(),
                droppedneedle_library::scan::EffectivePolicy::Automatic,
            )
            .expect("root adds");
        let landing = droppedneedle_acquire::landing::library::LibraryLanding::new(
            &library,
            crate::common::library::every_priority(Arc::new(LookupOnlyReleases(releases))),
        );
        let acquire = crate::common::bundles::acquire_on(&platform, &library, Arc::new(landing));
        let held_dir = acquire.held.folders().held.clone();
        Self {
            clock,
            db,
            acquire,
            music,
            held_dir,
            _platform: platform,
            _scratch: scratch,
        }
    }
}

#[tokio::test]
async fn held_files_the_library_could_not_take_are_retried_by_themselves() {
    use droppedneedle_kernel::clock::Clock as _;

    let rig = HeldRig::new(vec![held_release()]).await;
    let tracks = held_release().tracks;
    let (clock, db, acquire, music, held_dir) =
        (&rig.clock, &rig.db, &rig.acquire, &rig.music, &rig.held_dir);
    let uploaded = clock.now_ms() - MINUTE;
    held_copy(held_dir, "taken.flac", "flac_full_01.flac", "Mysterons", 1);
    held_copy(held_dir, "weak.flac", "flac_full_02.flac", "Sour Times", 2);
    held_copy(held_dir, "free.flac", "flac_full_02.flac", "Sour Times", 2);
    held_copy(
        held_dir,
        "claimed.flac",
        "flac_full_02.flac",
        "Sour Times",
        2,
    );
    let album = music.join("Portishead/Dummy");
    std::fs::create_dir_all(&album).expect("album folder");
    let taken = album.join("0101 Mysterons.flac");
    std::fs::write(&taken, b"someone else's file").expect("stray file");

    let waiting = seed_held(
        db,
        &format!("album:{HELD_GROUP}"),
        "held",
        vec![
            ("taken.flac", tracks[0].clone(), Reason::TargetOccupied),
            ("weak.flac", tracks[1].clone(), Reason::WeakMatch),
        ],
    )
    .await;
    let claimed = seed_held(
        db,
        "task:t-claimed",
        "placing",
        vec![("claimed.flac", tracks[1].clone(), Reason::TargetOccupied)],
    )
    .await;
    let fresh = seed_held(
        db,
        "task:t-fresh",
        "held",
        vec![("free.flac", tracks[1].clone(), Reason::TargetOccupied)],
    )
    .await;

    // Ada's library is why the upgrade behind the fresh hold ran; she did
    // not ask for the album. She did hand over the other one.
    db.write("test.owners", move |tx| {
        tx.execute_batch(&format!(
            "INSERT INTO download_tasks (id, user_id, release_group_mbid, artist_name, \
             album_title, status, origin, retry_count, created_at, updated_at) VALUES \
             ('t-fresh', 'u-ada', '{HELD_GROUP}', 'Portishead', 'Dummy', 'completed', \
              'upgrade', 0, 1, 1); \
             UPDATE acquire_held_files SET source_task_id = 't-fresh' WHERE entry_id = {fresh}; \
             UPDATE acquire_held_entries SET origin = 'upload', created_at = {uploaded} \
             WHERE id = {waiting};"
        ))?;
        Ok(())
    })
    .await
    .expect("owners");
    let holding = || -> Vec<(String, String)> {
        db.db()
            .rows("SELECT user_id, state FROM library_user_albums", [])
    };

    let start = clock.now_ms();
    acquire.held.tend().await;
    assert_eq!(
        held_file(db, "free.flac").0,
        "imported",
        "a fresh hold whose place is free goes in at the first pass"
    );
    assert!(holding().is_empty(), "an upgrade lands nobody");
    assert!(album.join("0102 Sour Times.flac").is_file());
    assert_eq!(retry_of(db, fresh), ("resolved".to_owned(), 0, None));
    assert_eq!(
        retry_of(db, waiting),
        ("held".to_owned(), 1, Some(start + 5 * MINUTE)),
        "a place still taken waits five minutes"
    );
    assert_eq!(
        held_file(db, "taken.flac"),
        ("held".to_owned(), "target_occupied".to_owned())
    );
    assert_eq!(
        std::fs::read(&taken).expect("stray file"),
        b"someone else's file",
        "the file in the way is never overwritten"
    );
    assert_eq!(
        held_file(db, "weak.flac"),
        ("held".to_owned(), "weak_match".to_owned()),
        "a file a person decides on is not retried"
    );
    assert!(held_dir.join("weak.flac").is_file());
    assert_eq!(
        retry_of(db, claimed),
        ("placing".to_owned(), 0, None),
        "an entry a person is acting on is skipped"
    );
    assert!(held_dir.join("claimed.flac").is_file());

    acquire.held.tend().await;
    assert_eq!(
        retry_of(db, waiting),
        ("held".to_owned(), 1, Some(start + 5 * MINUTE)),
        "nothing is retried before its time"
    );

    clock.advance(5 * MINUTE);
    acquire.held.tend().await;
    assert_eq!(
        retry_of(db, waiting),
        ("held".to_owned(), 2, Some(start + 20 * MINUTE)),
        "the next gap is fifteen minutes"
    );

    // She took the album out after she uploaded the file that waits.
    db.write("test.removed", move |tx| {
        tx.execute(
            "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
             SELECT 'u-ada', local_album_id, 'removed', ?1 FROM local_tracks \
             WHERE availability = 'indexed'",
            [uploaded + 1],
        )?;
        Ok(())
    })
    .await
    .expect("removed");
    std::fs::remove_file(&taken).expect("place freed");
    clock.advance(15 * MINUTE);
    acquire.held.tend().await;
    assert_eq!(held_file(db, "taken.flac").0, "imported");
    assert_eq!(
        holding(),
        [("u-ada".to_owned(), "removed".to_owned())],
        "the retried upload does not bring back what she removed since"
    );
    assert!(taken.is_file(), "the held file took its place");
    assert!(!held_dir.join("taken.flac").exists());
    assert_eq!(
        retry_of(db, waiting),
        ("held".to_owned(), 0, None),
        "with nothing left to retry the entry waits for its person"
    );
    assert_eq!(
        held_file(db, "weak.flac"),
        ("held".to_owned(), "weak_match".to_owned())
    );
}

/// A download a curator matched to another album, then held because its
/// place there was taken, is retried onto that album: never back onto the
/// album it was downloaded for, though the same recording is on both.
#[tokio::test]
async fn a_matched_download_is_retried_onto_its_match() {
    let dummy = held_release();
    let live = portishead(
        LIVE_RELEASE,
        LIVE_GROUP,
        "Roseland",
        &[(MYSTERONS, "Mysterons")],
    );
    let rig = HeldRig::new(vec![dummy.clone(), live.clone()]).await;
    let dummy_dir = rig.music.join("Portishead/Dummy");

    // The library holds its copy of Dummy, so Dummy has a chosen edition.
    held_copy(
        &rig.held_dir,
        "sour.flac",
        "flac_full_02.flac",
        "Sour Times",
        2,
    );
    seed_held(
        &rig.db,
        "task:t-sour",
        "held",
        vec![("sour.flac", dummy.tracks[1].clone(), Reason::TargetOccupied)],
    )
    .await;
    rig.acquire.held.tend().await;
    assert!(dummy_dir.join("0102 Sour Times.flac").is_file());

    held_copy(
        &rig.held_dir,
        "matched.flac",
        "flac_full_01.flac",
        "Mysterons",
        1,
    );
    let taken = rig.music.join("Portishead/Roseland/0101 Mysterons.flac");
    std::fs::create_dir_all(taken.parent().expect("album folder")).expect("album folder");
    std::fs::write(&taken, b"someone else's file").expect("stray file");
    seed_held_on(
        &rig.db,
        &format!("album:{HELD_GROUP}"),
        HELD_GROUP,
        LIVE_RELEASE,
        "held",
        vec![(
            "matched.flac",
            live.tracks[0].clone(),
            Reason::TargetOccupied,
        )],
    )
    .await;

    rig.acquire.held.tend().await;
    assert!(
        !dummy_dir.join("0101 Mysterons.flac").exists(),
        "never placed on the album the curator matched it away from"
    );
    assert_eq!(
        held_file(&rig.db, "matched.flac"),
        ("held".to_owned(), "target_occupied".to_owned())
    );

    std::fs::remove_file(&taken).expect("place freed");
    rig.clock.advance(5 * MINUTE);
    rig.acquire.held.tend().await;
    assert_eq!(held_file(&rig.db, "matched.flac").0, "imported");
    assert!(taken.is_file(), "placed on the album it was matched to");
    assert!(!dummy_dir.join("0101 Mysterons.flac").exists());
}

/// A curator matched a held download to another album whose edition
/// MusicBrainz no longer gives. The retry cannot tell which album that
/// was, so it never falls back onto the album the file was downloaded
/// for, though the same recording is on it: the file waits for a person.
#[tokio::test]
async fn a_match_that_no_longer_reads_waits_for_a_person() {
    let dummy = held_release();
    let live = portishead(
        LIVE_RELEASE,
        LIVE_GROUP,
        "Roseland",
        &[(MYSTERONS, "Mysterons")],
    );
    let rig = HeldRig::new(vec![dummy.clone()]).await;
    let dummy_dir = rig.music.join("Portishead/Dummy");
    held_copy(
        &rig.held_dir,
        "sour.flac",
        "flac_full_02.flac",
        "Sour Times",
        2,
    );
    seed_held(
        &rig.db,
        "task:t-sour",
        "held",
        vec![("sour.flac", dummy.tracks[1].clone(), Reason::TargetOccupied)],
    )
    .await;
    rig.acquire.held.tend().await;
    assert!(dummy_dir.join("0102 Sour Times.flac").is_file());

    held_copy(
        &rig.held_dir,
        "matched.flac",
        "flac_full_01.flac",
        "Mysterons",
        1,
    );
    seed_held_on(
        &rig.db,
        &format!("album:{HELD_GROUP}"),
        HELD_GROUP,
        LIVE_RELEASE,
        "held",
        vec![(
            "matched.flac",
            live.tracks[0].clone(),
            Reason::TargetOccupied,
        )],
    )
    .await;

    rig.acquire.held.tend().await;
    assert!(
        !dummy_dir.join("0101 Mysterons.flac").exists(),
        "never placed on the album the curator matched it away from"
    );
    assert_eq!(
        held_file(&rig.db, "matched.flac"),
        ("held".to_owned(), "target_occupied".to_owned())
    );
    assert!(rig.held_dir.join("matched.flac").is_file());
}

/// A file held because its place was taken, whose track the library has
/// meanwhile got on another copy of the album (it holds two copies, neither
/// of the file's edition), is never placed beside it by the retry: it waits
/// for a person, its held copy kept, and is not retried again.
#[tokio::test]
async fn a_retry_never_adds_a_second_copy_by_itself() {
    let dummy = held_release();
    let deluxe = portishead(
        DELUXE_RELEASE,
        HELD_GROUP,
        "Dummy Deluxe",
        &[(MYSTERONS, "Mysterons")],
    );
    let remaster = portishead(
        REMASTER_RELEASE,
        HELD_GROUP,
        "Dummy Remaster",
        &[(SOUR_TIMES, "Sour Times")],
    );
    let rig = HeldRig::new(vec![dummy.clone(), deluxe.clone(), remaster.clone()]).await;
    let taken = rig.music.join("Portishead/Dummy/0101 Mysterons.flac");
    std::fs::create_dir_all(taken.parent().expect("album folder")).expect("album folder");
    std::fs::write(&taken, b"someone else's file").expect("stray file");
    held_copy(
        &rig.held_dir,
        "taken.flac",
        "flac_full_01.flac",
        "Mysterons",
        1,
    );
    let entry = seed_held_on(
        &rig.db,
        "task:t-taken",
        "",
        HELD_RELEASE,
        "held",
        vec![(
            "taken.flac",
            dummy.tracks[0].clone(),
            Reason::TargetOccupied,
        )],
    )
    .await;
    rig.acquire.held.tend().await;
    assert_eq!(retry_of(&rig.db, entry).1, 1);

    // The library gets the track on its Deluxe copy, and another track on
    // a Remaster copy.
    held_copy(
        &rig.held_dir,
        "deluxe.flac",
        "flac_full_01.flac",
        "Mysterons",
        1,
    );
    held_copy(
        &rig.held_dir,
        "remaster.flac",
        "flac_full_02.flac",
        "Sour Times",
        1,
    );
    for (key, release, file, track) in [
        (
            "task:t-deluxe",
            DELUXE_RELEASE,
            "deluxe.flac",
            &deluxe.tracks[0],
        ),
        (
            "task:t-remaster",
            REMASTER_RELEASE,
            "remaster.flac",
            &remaster.tracks[0],
        ),
    ] {
        seed_held_on(
            &rig.db,
            key,
            "",
            release,
            "held",
            vec![(file, track.clone(), Reason::TargetOccupied)],
        )
        .await;
    }
    rig.acquire.held.tend().await;
    assert!(
        rig.music
            .join("Portishead/Dummy Deluxe/0101 Mysterons.flac")
            .is_file()
    );
    assert!(
        rig.music
            .join("Portishead/Dummy Remaster/0101 Sour Times.flac")
            .is_file()
    );

    std::fs::remove_file(&taken).expect("place freed");
    rig.clock.advance(5 * MINUTE);
    rig.acquire.held.tend().await;
    assert!(!taken.exists(), "no second copy");
    assert_eq!(
        held_file(&rig.db, "taken.flac"),
        ("held".to_owned(), "owned_elsewhere".to_owned()),
        "a person decides"
    );
    assert!(
        rig.held_dir.join("taken.flac").is_file(),
        "its copy is kept"
    );
    assert_eq!(
        retry_of(&rig.db, entry),
        ("held".to_owned(), 0, None),
        "no further retry"
    );
}

/// A file held because its place was taken, whose track has since got a
/// lower-quality copy on the same album, is never swapped in by the retry:
/// the library's copy stays, nothing goes to the recycle bin, and the file
/// waits for a person.
#[tokio::test]
async fn a_retry_never_replaces_a_library_copy_by_itself() {
    let dummy = held_release();
    let rig = HeldRig::new(vec![dummy.clone()]).await;
    let album = rig.music.join("Portishead/Dummy");
    held_copy(&rig.held_dir, "low.mp3", "mp3_full_01.mp3", "Mysterons", 1);
    seed_held(
        &rig.db,
        "task:t-low",
        "held",
        vec![("low.mp3", dummy.tracks[0].clone(), Reason::TargetOccupied)],
    )
    .await;
    rig.acquire.held.tend().await;
    let yours = album.join("0101 Mysterons.mp3");
    assert!(yours.is_file(), "the album has its lower-quality copy");

    held_copy(
        &rig.held_dir,
        "better.flac",
        "flac_full_01.flac",
        "Mysterons",
        1,
    );
    let entry = seed_held(
        &rig.db,
        "task:t-better",
        "held",
        vec![(
            "better.flac",
            dummy.tracks[0].clone(),
            Reason::TargetOccupied,
        )],
    )
    .await;
    rig.acquire.held.tend().await;
    assert!(yours.is_file(), "the library's copy stays");
    assert!(!album.join("0101 Mysterons.flac").exists());
    assert!(
        std::fs::read_dir(rig.music.join(".recycle"))
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true),
        "nothing went to the recycle bin"
    );
    assert_eq!(
        held_file(&rig.db, "better.flac"),
        ("held".to_owned(), "owned_on_album".to_owned()),
        "a person decides"
    );
    assert!(rig.held_dir.join("better.flac").is_file());
    assert_eq!(
        retry_of(&rig.db, entry),
        ("held".to_owned(), 0, None),
        "no further retry"
    );
}

/// A better copy held because the album it would replace a file on has a
/// match to check is never put in by the held list's retry, before or
/// after the album is checked: only a person's import replaces the old
/// copy, which then goes to the recycle bin.
#[tokio::test]
async fn a_better_copy_on_a_flagged_album_waits_for_a_persons_import() {
    let dummy = held_release();
    let rig = HeldRig::new(vec![dummy.clone()]).await;
    let album = rig.music.join("Portishead/Dummy");
    held_copy(&rig.held_dir, "low.mp3", "mp3_full_01.mp3", "Mysterons", 1);
    seed_held(
        &rig.db,
        "task:t-low",
        "held",
        vec![("low.mp3", dummy.tracks[0].clone(), Reason::TargetOccupied)],
    )
    .await;
    rig.acquire.held.tend().await;
    let yours = album.join("0101 Mysterons.mp3");
    assert!(yours.is_file(), "the album has its lower-quality copy");
    let flag = |sql: &'static str| {
        let db = rig.db.clone();
        async move {
            db.write("test.flag", move |tx| {
                tx.execute(sql, [])?;
                Ok(())
            })
            .await
            .expect("flag write");
        }
    };
    flag(
        "INSERT INTO library_album_match_state (local_album_id, state, reason_code, updated_at) \
         SELECT id, 'unconfirmed', 'WEAK_MATCH', 1 FROM local_albums WHERE title = 'Dummy'",
    )
    .await;

    held_copy(
        &rig.held_dir,
        "better.flac",
        "flac_full_01.flac",
        "Mysterons",
        1,
    );
    let entry = seed_held(
        &rig.db,
        "task:t-better",
        "held",
        vec![(
            "better.flac",
            dummy.tracks[0].clone(),
            Reason::AlbumNeedsCheck,
        )],
    )
    .await;
    rig.acquire.held.tend().await;
    assert!(
        yours.is_file(),
        "the library's copy stays while the flag does"
    );
    assert_eq!(
        held_file(&rig.db, "better.flac"),
        ("held".to_owned(), "album_needs_check".to_owned()),
    );

    // Checking the album is not a decision to replace: the copy still waits.
    flag("DELETE FROM library_album_match_state").await;
    rig.clock.advance(60 * MINUTE);
    rig.acquire.held.tend().await;
    assert!(yours.is_file(), "nothing replaces your copy by itself");
    assert_eq!(
        held_file(&rig.db, "better.flac"),
        ("held".to_owned(), "album_needs_check".to_owned()),
    );

    // A person's import replaces it, the better copy being better.
    let viewer = droppedneedle_acquire::downloads::queue_rows::Viewer {
        user_id: "u-ada".to_owned(),
        admin: false,
    };
    rig.acquire
        .held
        .import(&viewer, entry, None, "u-ada")
        .await
        .expect("the import runs");
    assert!(
        album.join("0101 Mysterons.flac").is_file(),
        "the better copy went in"
    );
    assert!(!yours.exists(), "yours went to the recycle bin");
    assert_eq!(held_file(&rig.db, "better.flac").0, "imported");
}

/// A pass that finds the database busy spends no try: the entry waits for
/// the next pass as it was, never left claimed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_database_spends_no_retry() {
    use droppedneedle_kernel::db::{DbConfig, DbError, Lane, LaneLimits, open_runtime};

    let dir = scratch_dir("held-retry-busy");
    let path = dir.join("app.db");
    crate::common::migrated_db(&path);
    let runtime = open_runtime(
        &DbConfig::new(
            &path,
            std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
        )
        .with_lane_limits(LaneLimits {
            foreground_wait: std::time::Duration::from_millis(200),
            watch_tick: std::time::Duration::from_millis(10),
            ..LaneLimits::default()
        }),
    )
    .await
    .expect("runtime opens");
    let db = AcquireDb::new(
        runtime.db().clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    db.add_user("u-ada", "Ada", "user").await.expect("user");
    let platform = crate::common::TestPlatform::on(runtime.db(), &dir)
        .build()
        .await;
    let (library, _) = crate::common::library::library_at(&platform);
    let acquire = crate::common::bundles::acquire_at(
        &platform,
        crate::common::auth::AuthRig::on(&platform).deps,
        &library,
        &crate::common::bundles::collections_at(&platform).stores,
    );
    let track = held_release().tracks[0].clone();
    let entry = seed_held(
        &db,
        "task:t-busy",
        "held",
        vec![("taken.flac", track, Reason::TargetOccupied)],
    )
    .await;

    let (entered, inside) = std::sync::mpsc::channel();
    let (let_go, release) = std::sync::mpsc::channel::<()>();
    let writer = {
        let db = runtime.db().clone();
        std::thread::spawn(move || {
            let _ = db.write_blocking(Lane::Foreground, "test.hold", |_| {
                let _ = entered.send(());
                let _ = release.recv();
                Ok::<_, DbError>(())
            });
        })
    };
    inside
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the writer is held");
    acquire.held.tend().await;
    drop(let_go);
    writer.join().expect("writer joins");
    assert_eq!(
        retry_of(&db, entry),
        ("held".to_owned(), 0, None),
        "a busy database spends no try"
    );

    drop((acquire, library, platform));
    runtime.shutdown().await;
}

/// One attempt on the Deezer source, journaled with its job name as its
/// handle.
fn deezer_attempt(
    store: &DownloadStore<'_>,
    id: &str,
    task_id: &str,
    job: &str,
    state: AttemptState,
) {
    store
        .insert_attempt(id, task_id, "deezer", 0, job, "{}", state, 1.0)
        .unwrap();
}

// The attempts holding a Deezer item are found by the item's prefix,
// whatever bitrate each asked for, and never another item's: `album_1_`
// does not find `album_12_`. An attempt holds the item against a caller
// when it belongs to another task and is still fetching or in use, or its
// task is landing and the attempt's own cleanup is not done; a settled
// task's attempt does not hold it.
#[test]
fn a_deezer_item_is_held_by_other_tasks_live_attempts() {
    use downloads::source_tag::SourceTag;
    let dir = scratch_dir("item-holders");
    let conn = scratch_store(&dir);
    let store = DownloadStore::new(&conn);
    for (task, status) in [
        ("mine", TaskStatus::Downloading),
        ("other", TaskStatus::Downloading),
        ("landing", TaskStatus::Processing),
        ("done", TaskStatus::Completed),
    ] {
        store.insert_task(&new_task(task), 1.0).unwrap();
        store.transition_task(task, status, 1.0, None).unwrap();
    }
    deezer_attempt(
        &store,
        "a1",
        "mine",
        "album_1_9:mine:0",
        AttemptState::Acquiring,
    );
    deezer_attempt(
        &store,
        "a2",
        "other",
        "album_1_9:other:0",
        AttemptState::InUse,
    );
    deezer_attempt(
        &store,
        "a3",
        "other",
        "album_1_3:other:1",
        AttemptState::Acquiring,
    );
    deezer_attempt(
        &store,
        "a4",
        "other",
        "album_12_9:other:2",
        AttemptState::Acquiring,
    );
    deezer_attempt(
        &store,
        "a5",
        "other",
        "track_1_9:other:3",
        AttemptState::Acquiring,
    );
    deezer_attempt(
        &store,
        "a6",
        "landing",
        "album_1_1:landing:0",
        AttemptState::Preserved,
    );
    deezer_attempt(
        &store,
        "a6c",
        "landing",
        "album_1_9:landing:1",
        AttemptState::Complete,
    );
    deezer_attempt(
        &store,
        "a6w",
        "landing",
        "album_1_9:landing:2",
        AttemptState::WorkspaceRemoved,
    );
    deezer_attempt(
        &store,
        "a7",
        "done",
        "album_1_9:done:0",
        AttemptState::CleanupPending,
    );
    deezer_attempt(
        &store,
        "a8",
        "gone",
        "album_1_9:gone:0",
        AttemptState::Acquiring,
    );
    store
        .insert_attempt(
            "a9",
            "other",
            "usenet",
            4,
            "album_1_9:other:4",
            "{}",
            AttemptState::Acquiring,
            1.0,
        )
        .unwrap();

    let held_by = |prefix: &str, caller: &str| {
        let mut jobs: Vec<String> = store
            .item_holders(&SourceTag::Deezer, prefix, caller)
            .unwrap()
            .into_iter()
            .map(|holder| holder.job_name)
            .collect();
        jobs.sort();
        jobs
    };
    assert_eq!(
        held_by("album_1_", "mine"),
        [
            "album_1_1:landing:0",
            "album_1_3:other:1",
            "album_1_9:gone:0",
            "album_1_9:other:0",
        ]
    );
    assert_eq!(
        held_by("album_1_", "other"),
        [
            "album_1_1:landing:0",
            "album_1_9:gone:0",
            "album_1_9:mine:0"
        ]
    );
    assert_eq!(held_by("album_12_", "mine"), ["album_12_9:other:2"]);
    assert_eq!(held_by("track_1_", "mine"), ["track_1_9:other:3"]);
    assert!(held_by("album_1_", "landing").contains(&"album_1_9:other:0".to_owned()));
    assert!(held_by("", "mine").is_empty());

    let holder: Vec<_> = store
        .item_holders(&SourceTag::Deezer, "album_1_", "mine")
        .unwrap()
        .into_iter()
        .filter(|holder| holder.task_id == "landing")
        .collect();
    assert_eq!(holder.len(), 1);
    assert_eq!(holder[0].task_id, "landing");
    assert_eq!(holder[0].state, AttemptState::Preserved);
    assert_eq!(holder[0].task_status, Some(TaskStatus::Processing));
}

// The landed paths an attempt stores read back as stored, by source and
// job name; an attempt that stores none, and one that does not exist,
// read as none.
#[test]
fn an_attempts_landed_paths_read_back_as_stored() {
    use downloads::source_tag::SourceTag;
    use std::path::PathBuf;
    let dir = scratch_dir("stored-paths");
    let conn = scratch_store(&dir);
    let store = DownloadStore::new(&conn);
    store.insert_task(&new_task("t1"), 1.0).unwrap();
    deezer_attempt(&store, "a1", "t1", "album_1_9:t1:0", AttemptState::InUse);
    let deezer = SourceTag::Deezer;

    assert_eq!(store.stored_paths(&deezer, "album_1_9:t1:0").unwrap(), None);
    assert_eq!(store.stored_paths(&deezer, "album_2_9:t1:0").unwrap(), None);

    let paths = vec![
        PathBuf::from("/downloads/deemix/Artist - Album/01 - One.flac"),
        PathBuf::from("/downloads/deemix/Artist - Album/02 - Two.flac"),
    ];
    assert!(
        store
            .store_paths(&deezer, "album_1_9:t1:0", &paths, 2.0)
            .unwrap()
    );
    assert_eq!(
        store.stored_paths(&deezer, "album_1_9:t1:0").unwrap(),
        Some(paths.clone())
    );
    assert_eq!(
        store
            .stored_paths(&SourceTag::Usenet, "album_1_9:t1:0")
            .unwrap(),
        None
    );
    assert!(
        !store
            .store_paths(&deezer, "album_2_9:t1:0", &paths, 2.0)
            .unwrap()
    );
}

// The in-attempt bitrate step points a live attempt at its new client job
// in one write at the revision the caller read: both the job name and the
// handle change and the revision moves. A stale revision, or an attempt
// that is no longer live, changes nothing and says so.
#[test]
fn a_live_attempts_handle_is_rewritten_only_at_its_revision() {
    let dir = scratch_dir("rewrite-handle");
    let conn = scratch_store(&dir);
    let store = DownloadStore::new(&conn);
    store.insert_task(&new_task("t1"), 1.0).unwrap();
    store
        .insert_attempt(
            "a1",
            "t1",
            "deezer",
            0,
            "album_1_9:t1:0",
            r#"{"job_name":"album_1_9:t1:0"}"#,
            AttemptState::Acquiring,
            1.0,
        )
        .unwrap();
    let read = store.get_attempt("a1").unwrap().unwrap();

    let rewritten = store
        .rewrite_handle(
            "a1",
            read.row_revision,
            "album_1_3:t1:0",
            r#"{"job_name":"album_1_3:t1:0"}"#,
            2.0,
        )
        .unwrap()
        .expect("the current revision rewrites");
    assert_eq!(rewritten.job_name, "album_1_3:t1:0");
    assert_eq!(rewritten.row_revision, read.row_revision + 1);
    assert_eq!(
        store.attempt_handle_json("a1").unwrap().as_deref(),
        Some(r#"{"job_name":"album_1_3:t1:0"}"#)
    );

    let stale = store
        .rewrite_handle(
            "a1",
            read.row_revision,
            "album_1_1:t1:0",
            r#"{"job_name":"album_1_1:t1:0"}"#,
            3.0,
        )
        .unwrap();
    assert!(stale.is_none(), "a stale revision rewrites nothing");
    let kept = store.get_attempt("a1").unwrap().unwrap();
    assert_eq!(kept.job_name, "album_1_3:t1:0");
    assert_eq!(kept.row_revision, rewritten.row_revision);
    assert_eq!(
        store.attempt_handle_json("a1").unwrap().as_deref(),
        Some(r#"{"job_name":"album_1_3:t1:0"}"#)
    );

    let settled = store
        .transition_attempt(
            "a1",
            kept.row_revision,
            AttemptState::Complete,
            4.0,
            None,
            None,
            true,
        )
        .unwrap()
        .unwrap();
    assert!(
        store
            .rewrite_handle(
                "a1",
                settled.row_revision,
                "album_1_1:t1:0",
                r#"{"job_name":"album_1_1:t1:0"}"#,
                5.0
            )
            .unwrap()
            .is_none(),
        "a settled attempt is not rewritten"
    );
}

/// A grab the indexer's daily cap refuses carries its wait into the
/// task's backoff: the task stays queued and tries again after that wait,
/// not after the flat enqueue backoff.
#[tokio::test]
async fn nzb_paced_retry_after_sets_task_backoff() {
    use axum::Router;
    use axum::http::{StatusCode, header};
    use axum::response::IntoResponse;
    use axum::routing::get;
    use droppedneedle_acquire::downloads::state::TaskStatus;
    use droppedneedle_kernel::db::Db;
    use droppedneedle_kernel::runtime_config::secret_sections::{
        DownloadClients, NewznabIndexer as ConfigIndexer, SabnzbdConnection,
    };
    use droppedneedle_kernel::test_support::ManualClock;
    use droppedneedle_testkit::usenet::{SabnzbdMock, serve_loopback};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const NOW: i64 = 1_700_000_000;
    const WAIT: u64 = 120;
    const NZB: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"><file subject="dummy"></file></nzb>"#;
    const CAPS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<caps><server appversion="1.0" version="0.1" title="Test" strapline="Test"/>
<limits max="100" default="100"/>
<searching><search available="yes" supportedParams="q"/><audio-search available="no" supportedParams=""/></searching>
<categories><category id="3000" name="Audio"><subcat id="3040" name="Lossless"/></category></categories></caps>"#;

    let clock = Arc::new(ManualClock::at(NOW * 1000));
    let db = AcquireDb::new(
        Db::scratch("paced-backoff").expect("scratch db"),
        clock.clone(),
    );
    db.add_user("u1", "U", "user").await.expect("user seeds");
    let dir = db.path().parent().expect("scratch dir").to_path_buf();
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    journal
        .run("test.seed", |store| {
            store.insert_task(&new_task("t-paced"), NOW as f64)
        })
        .await
        .expect("task inserts");
    let platform = crate::common::TestPlatform::on(db.db(), &dir)
        .clock(Arc::clone(&clock) as Arc<dyn droppedneedle_kernel::clock::Clock>)
        .build()
        .await;
    let settings = platform.settings.clone();

    // The search answer says the grab cap is spent, freeing in WAIT
    // seconds: the grab is refused before it is sent.
    let oldest = time::OffsetDateTime::from_unix_timestamp(NOW - 86_400 + WAIT as i64)
        .expect("stamp")
        .format(&time::format_description::well_known::Rfc2822)
        .expect("rfc2822");
    let body = Arc::new(Mutex::new(String::new()));
    let listed = Arc::clone(&body);
    let grabs = Arc::new(AtomicUsize::new(0));
    let sent = Arc::clone(&grabs);
    let router = Router::new()
        .route(
            "/api",
            get(
                move |axum::extract::Query(params): axum::extract::Query<
                    std::collections::HashMap<String, String>,
                >| {
                    let caps = params.get("t").is_some_and(|kind| kind == "caps");
                    let body = if caps {
                        CAPS.to_owned()
                    } else {
                        listed.lock().map(|body| body.clone()).unwrap_or_default()
                    };
                    async move {
                        let content_type = if caps {
                            "application/xml"
                        } else {
                            "application/rss+xml"
                        };
                        ([(header::CONTENT_TYPE, content_type)], body)
                    }
                },
            ),
        )
        .route(
            "/getnzb/paced.nzb",
            get(move || {
                sent.fetch_add(1, Ordering::SeqCst);
                async move {
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/x-nzb")],
                        NZB,
                    )
                        .into_response()
                }
            }),
        );
    let (indexer_base, _indexer_server) = serve_loopback(router).await.expect("feed serves");
    if let Ok(mut body) = body.lock() {
        *body = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/">
 <channel>
  <newznab:apilimits apiCurrent="1" apiMax="100" grabCurrent="1" grabMax="1" grabOldestTime="{oldest}"/>
  <item>
   <title>Portishead - Dummy (1994) [FLAC]</title>
   <guid>dummy-flac</guid>
   <enclosure url="{indexer_base}/getnzb/paced.nzb" length="314572800" type="application/x-nzb"/>
   <newznab:attr name="category" value="3040"/>
   <newznab:attr name="size" value="314572800"/>
   <newznab:attr name="files" value="12"/>
  </item>
 </channel>
</rss>"#
        );
    }

    let sab = SabnzbdMock::new();
    let (sab_base, _sab_server) = serve_loopback(sab.router()).await.expect("sab serves");
    std::fs::create_dir_all(dir.join("sab")).expect("mount");
    settings
        .save_secret_blocking(DownloadClients {
            sabnzbd: SabnzbdConnection {
                enabled: true,
                url: sab_base,
                api_key: "SABKEY".into(),
                downloads_mount: dir.join("sab").display().to_string(),
                ..Default::default()
            },
            ..Default::default()
        })
        .expect("download clients save");
    settings
        .save_indexer_blocking(ConfigIndexer {
            name: "Paced".to_owned(),
            url: format!("{indexer_base}/api"),
            api_key: "NZKEY".into(),
            categories: vec![3040],
            enabled: true,
            ..Default::default()
        })
        .expect("indexer saves");
    crate::common::acquire::review_off_in(&settings);

    let worker = crate::common::acquire::worker_with_newznab(
        &platform,
        journal.clone(),
        Arc::clone(&clock) as Arc<dyn droppedneedle_kernel::clock::Clock>,
        &settings,
        &dir,
    )
    .await;

    let status = || {
        let journal = journal.clone();
        async move {
            journal
                .read_task("t-paced")
                .await
                .expect("task reads")
                .expect("task exists")
                .status
        }
    };
    let attempts = || {
        let journal = journal.clone();
        async move {
            journal
                .read_attempts("t-paced")
                .await
                .expect("attempts read")
        }
    };

    worker.run_once(1).await;
    assert_eq!(status().await, TaskStatus::Queued, "the task stays queued");
    assert!(attempts().await.is_empty(), "no client job is journaled");
    assert_eq!(
        grabs.load(Ordering::SeqCst),
        0,
        "the capped grab is not sent"
    );

    clock.advance(119_000);
    worker.run_once(2).await;
    assert!(
        attempts().await.is_empty(),
        "the task waits the hundred twenty seconds the indexer named"
    );
    assert_eq!(grabs.load(Ordering::SeqCst), 0);

    clock.advance(2_000);
    worker.run_once(3).await;
    assert_eq!(
        status().await,
        TaskStatus::Downloading,
        "the task starts once the wait ends"
    );
    assert_eq!(attempts().await.len(), 1, "one client job is journaled");
    assert_eq!(grabs.load(Ordering::SeqCst), 1, "the grab is sent");
}

#[test]
fn watchdog_stalls_wedged_partial_download_at_stall_timeout() {
    let config = WatchdogConfig::default();
    let watchdog = Watchdog::new(config.clone());
    let sample = PollSample {
        elapsed_seconds: config.stall_timeout_seconds + 10.0,
        idle_seconds: config.stall_timeout_seconds + 1.0,
        has_active_transfer: false,
        downloaded_bytes: 1_048_576,
        all_terminal: false,
        all_succeeded: false,
        materialize_wait_seconds: 0.0,
    };
    assert_eq!(
        watchdog.evaluate(&sample),
        WatchdogOutcome::Stalled,
        "wedged partial download with downloaded_bytes > 0 must stall at 30m, not wait 2h"
    );
}

#[tokio::test]
async fn poll_memory_latches_ever_materialized_and_never_started_survives_cleanup_deferral() {
    use droppedneedle_acquire::downloads::SourceTag;
    use droppedneedle_acquire::downloads::sources::SourceHandle;
    use droppedneedle_kernel::runtime_config::secret_sections::SlskdConnection;
    use droppedneedle_testkit::slskd::{MOCK_API_KEY, MockSlskd};

    let mock = MockSlskd::start().await.expect("mock starts");
    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "brief", "user").await.expect("user");
    let dir = db.path().parent().expect("dir").to_path_buf();
    let slskd_dir = dir.join("slskd");
    let album_dir = slskd_dir.join("Album");
    std::fs::create_dir_all(&album_dir).expect("album dir");
    let on_disk = album_dir.join("01.flac");
    std::fs::write(&on_disk, b"keep-my-file").expect("file on disk");

    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_700_000_000_000,
    ));
    let db_clocked = AcquireDb::new(
        db.db().clone(),
        Arc::clone(&clock) as Arc<dyn droppedneedle_kernel::clock::Clock>,
    );
    let journal = Arc::new(Journal::new(db_clocked.clone(), quiet_ticks()));

    let remote = r"@@music\Album\01.flac".to_owned();
    let handle = SourceHandle {
        username: "peer-ghost".to_owned(),
        filenames: vec![remote.clone()],
        sizes: vec![999_999],
        job_name: "slskd-never-started".to_owned(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let handle_json = serde_json::to_string(&handle).expect("encode");

    // Seed a Downloading task whose slskd transfer never materialized.
    journal
        .run("test.seed", move |store| {
            store.insert_task(&new_task("t-ns"), 1_700_000_000.0)?;
            store.transition_task("t-ns", TaskStatus::Downloading, 1_700_000_000.0, None)?;
            store.insert_attempt(
                "t-ns-a0",
                "t-ns",
                "soulseek",
                0,
                "slskd-never-started",
                &handle_json,
                AttemptState::Acquiring,
                1_700_000_000.0,
            )
        })
        .await
        .expect("seed");

    let settings = droppedneedle_acquire::test_support::scratch_settings(&dir.join("settings"))
        .expect("settings");
    settings
        .save_secret_blocking(SlskdConnection {
            enabled: true,
            url: mock.base_url(),
            api_key: MOCK_API_KEY.into(),
            ..SlskdConnection::default()
        })
        .expect("slskd saves");
    crate::common::acquire::review_off_in(&settings);

    // Make slskd fail removals so the deferral case below exercises cleanup retry.
    mock.fail_removals(true);

    let (worker, _) = crate::common::acquire::worker_over(
        &db_clocked,
        journal.clone(),
        &settings,
        slskd_dir.clone(),
        Arc::new(crate::common::acquire::FixedAlbums::default()),
        None,
        droppedneedle_kernel::events::EventHub::new(),
    )
    .await;

    // Advance past the 90s materialize timeout with populated handle.sizes and no slskd transfers.
    clock.advance(95_000);
    worker.run_once(1).await;

    // 1. MaterializeTimeout must NOT quarantine peer-ghost in download_quarantine.
    let quarantine_rows: i64 = journal
        .db()
        .db()
        .one("SELECT COUNT(*) FROM download_quarantine", []);
    assert_eq!(
        quarantine_rows, 0,
        "NeverStarted / MaterializeTimeout must not poison download_quarantine"
    );
    // 2. The file on disk must NOT be deleted by NeverStarted cleanup!
    assert!(
        on_disk.is_file(),
        "NeverStarted cleanup must never call discard or delete files on disk"
    );

    // 3. Explicit deferral test: seed a second NeverStarted CleanupPending attempt whose abort
    // fails once, verify error_code stays 'never_started', then retry succeeds without deleting on_disk.
    let on_disk_2 = album_dir.join("02.flac");
    std::fs::write(&on_disk_2, b"keep-after-defer").expect("file 2 on disk");
    let remote2 = r"@@music\Album\02.flac".to_owned();
    mock.inject_transfer_progress(
        "peer-defer",
        &remote2,
        16,
        0,
        "Queued, Remotely",
        None,
        None,
    );
    let handle2 = SourceHandle {
        username: "peer-defer".to_owned(),
        filenames: vec![remote2.clone()],
        sizes: vec![16],
        job_name: "slskd-ns-defer".to_owned(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let handle2_json = serde_json::to_string(&handle2).expect("encode");
    journal
        .run("test.seed_defer", move |store| {
            store.insert_task(&new_task("t-ns-defer"), 1_700_000_000.0)?;
            store.transition_task("t-ns-defer", TaskStatus::Failed, 1_700_000_000.0, None)?;
            store.insert_attempt(
                "t-ns-defer-a0",
                "t-ns-defer",
                "soulseek",
                0,
                "slskd-ns-defer",
                &handle2_json,
                AttemptState::CleanupPending,
                1_700_000_000.0,
            )?;
            let moved = store.transition_attempt(
                "t-ns-defer-a0",
                1,
                AttemptState::CleanupPending,
                1_700_000_000.0,
                Some(AttemptDisposition::Discard),
                Some(Reason::NeverStarted.code()),
                true,
            )?;
            assert!(moved.is_some(), "seed transition must stamp never_started");
            Ok(())
        })
        .await
        .expect("seed defer");

    // Pass 1: fail_removals=true -> abort fails -> defers, preserving error_code = 'never_started'.
    worker.run_once(2).await;
    let deferred = journal.read_attempts("t-ns-defer").await.expect("attempts");
    assert_eq!(deferred[0].state, AttemptState::CleanupPending);
    assert_eq!(
        deferred[0].error_code.as_deref(),
        Some(Reason::NeverStarted.code()),
        "cleanup deferral must preserve never_started error_code"
    );
    assert!(on_disk_2.is_file(), "file stays during deferral");

    // Pass 2: removals succeed, make attempt due -> completes via abort without deleting on_disk_2!
    mock.fail_removals(false);
    db_clocked
        .write("test.due", |tx| {
            tx.execute(
                "UPDATE download_attempts SET next_retry_at = 0 WHERE id = 't-ns-defer-a0'",
                [],
            )?;
            Ok(())
        })
        .await
        .expect("due");
    worker.run_once(3).await;
    let done = journal.read_attempts("t-ns-defer").await.expect("attempts");
    assert_eq!(done[0].state, AttemptState::Complete);
    assert!(
        on_disk_2.is_file(),
        "retried NeverStarted cleanup must still use abort and never delete files on disk"
    );
}

#[tokio::test]
async fn transitions_clear_stale_errors_finalize_completed_progress_and_reset_on_failover() {
    use droppedneedle_acquire::downloads::SourceTag;
    use droppedneedle_acquire::downloads::queue_rows::ProgressColumns;
    use droppedneedle_acquire::downloads::sources::SourceHandle;
    use droppedneedle_kernel::runtime_config::secret_sections::SlskdConnection;
    use droppedneedle_testkit::slskd::{MOCK_API_KEY, MockSlskd};

    let dir = scratch_dir("state-hygiene");
    let conn = scratch_store(&dir);
    let store = DownloadStore::new(&conn);

    // 1. Downloading (outcome = None) clears stale outcome_code and error_message.
    store.insert_task(&new_task("t-comp"), 100.0).unwrap();
    store
        .transition_task(
            "t-comp",
            TaskStatus::Queued,
            101.0,
            Some(TaskOutcome::new(Reason::Stalled, "prior peer stalled")),
        )
        .unwrap();
    let stale = store.get_task("t-comp").unwrap().unwrap();
    assert_eq!(stale.outcome_code, Some(Reason::Stalled));
    assert_eq!(stale.error_message.as_deref(), Some("prior peer stalled"));

    store
        .transition_task("t-comp", TaskStatus::Downloading, 102.0, None)
        .unwrap();
    let live = store.get_task("t-comp").unwrap().unwrap();
    assert_eq!(
        live.outcome_code, None,
        "Downloading with no outcome must clear stale outcome_code"
    );
    assert_eq!(
        live.error_message, None,
        "Downloading with no outcome must clear stale error_message"
    );

    // 2. Completed clears stale error/outcome, finalizes 100% progress,
    // downloaded_bytes = total_size_bytes, files_failed = 0, and clears queue fields.
    store
        .transition_task(
            "t-comp",
            TaskStatus::Downloading,
            103.0,
            Some(TaskOutcome::new(
                Reason::QueueGaveWay,
                "queued at peer past wait",
            )),
        )
        .unwrap();
    store
        .record_progress(
            "t-comp",
            &ProgressColumns {
                downloaded_bytes: 700,
                total_bytes: Some(1_000),
                progress_percent: 70,
                files_total: 4,
                files_completed: 3,
                files_failed: 1,
                queue_position_start: Some(5),
                queue_position_end: Some(8),
                remote_queued: true,
            },
            104.0,
        )
        .unwrap();
    store
        .transition_task("t-comp", TaskStatus::Completed, 105.0, None)
        .unwrap();
    let done = store.get_task("t-comp").unwrap().unwrap();
    assert_eq!(done.status, TaskStatus::Completed);
    assert_eq!(done.outcome_code, None);
    assert_eq!(done.error_message, None);
    assert_eq!(done.progress_percent, 100);
    assert_eq!(done.downloaded_bytes, 1_000);
    let (files_failed, remote_queued, q_start, q_end): (i64, i64, Option<i64>, Option<i64>) = conn
        .query_row(
            "SELECT files_failed, remote_queued, queue_position_start, queue_position_end \
             FROM download_tasks WHERE id = 't-comp'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(files_failed, 0);
    assert_eq!(remote_queued, 0);
    assert_eq!(q_start, None);
    assert_eq!(q_end, None);

    // 3. complete_after_manual_import also finalizes 100% progress and clears queue/failed fields.
    store.insert_task(&new_task("t-manual"), 100.0).unwrap();
    store
        .transition_task("t-manual", TaskStatus::Downloading, 101.0, None)
        .unwrap();
    store
        .record_progress(
            "t-manual",
            &ProgressColumns {
                downloaded_bytes: 400,
                total_bytes: Some(1_000),
                progress_percent: 40,
                files_total: 2,
                files_completed: 1,
                files_failed: 1,
                queue_position_start: Some(2),
                queue_position_end: Some(3),
                remote_queued: true,
            },
            102.0,
        )
        .unwrap();
    store
        .transition_task(
            "t-manual",
            TaskStatus::Failed,
            103.0,
            Some(TaskOutcome::new(Reason::WeakMatch, "held")),
        )
        .unwrap();
    assert!(
        store
            .complete_after_manual_import("t-manual", 104.0)
            .unwrap()
    );
    let manual = store.get_task("t-manual").unwrap().unwrap();
    assert_eq!(manual.status, TaskStatus::Completed);
    assert_eq!(manual.progress_percent, 100);
    assert_eq!(manual.downloaded_bytes, 1_000);
    let (mf_failed, m_rq, m_qs, m_qe): (i64, i64, Option<i64>, Option<i64>) = conn
        .query_row(
            "SELECT files_failed, remote_queued, queue_position_start, queue_position_end \
             FROM download_tasks WHERE id = 't-manual'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!((mf_failed, m_rq, m_qs, m_qe), (0, 0, None, None));

    // 4. Worker fail_over and journal_enqueued zero all progress and queue counters.
    let mock = MockSlskd::start().await.expect("mock starts");
    mock.log_out(true); // prevent immediate re-enqueue after fail_over so we inspect Queued state
    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "brief", "user").await.expect("user");
    let work_dir = db.path().parent().expect("dir").to_path_buf();
    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_700_000_000_000,
    ));
    let db_clocked = AcquireDb::new(
        db.db().clone(),
        Arc::clone(&clock) as Arc<dyn droppedneedle_kernel::clock::Clock>,
    );
    let journal = Arc::new(Journal::new(db_clocked.clone(), quiet_ticks()));
    let remote = r"@@music\Album\01.flac".to_owned();
    mock.inject_transfer_progress(
        "peer-fail",
        &remote,
        1_000,
        0,
        "Completed, Errored",
        None,
        None,
    );
    let handle = SourceHandle {
        username: "peer-fail".to_owned(),
        filenames: vec![remote.clone()],
        sizes: vec![1_000],
        job_name: "slskd-failover-reset".to_owned(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let handle_json = serde_json::to_string(&handle).expect("encode");
    journal
        .run("test.seed_failover", move |store| {
            store.insert_task(&new_task("t-fo"), 1_700_000_000.0)?;
            store.transition_task("t-fo", TaskStatus::Downloading, 1_700_000_000.0, None)?;
            store.record_progress(
                "t-fo",
                &ProgressColumns {
                    downloaded_bytes: 500,
                    total_bytes: Some(1_000),
                    progress_percent: 50,
                    files_total: 2,
                    files_completed: 1,
                    files_failed: 1,
                    queue_position_start: Some(4),
                    queue_position_end: Some(9),
                    remote_queued: true,
                },
                1_700_000_000.0,
            )?;
            store.insert_attempt(
                "t-fo-a0",
                "t-fo",
                "soulseek",
                0,
                "slskd-failover-reset",
                &handle_json,
                AttemptState::Acquiring,
                1_700_000_000.0,
            )
        })
        .await
        .expect("seed failover");

    let settings =
        droppedneedle_acquire::test_support::scratch_settings(&work_dir.join("settings"))
            .expect("settings");
    settings
        .save_secret_blocking(SlskdConnection {
            enabled: true,
            url: mock.base_url(),
            api_key: MOCK_API_KEY.into(),
            ..SlskdConnection::default()
        })
        .expect("slskd saves");
    crate::common::acquire::review_off_in(&settings);
    let (worker, _) = crate::common::acquire::worker_over(
        &db_clocked,
        journal.clone(),
        &settings,
        work_dir.join("slskd"),
        Arc::new(crate::common::acquire::FixedAlbums::default()),
        None,
        droppedneedle_kernel::events::EventHub::new(),
    )
    .await;

    worker.run_once(1).await;
    let fo_cols = db
        .db()
        .read("test.read_fo", |c| {
            Ok::<_, droppedneedle_kernel::db::DbError>(c.query_row(
                "SELECT downloaded_bytes, total_size_bytes, progress_percent, \
                 files_total, files_completed, files_failed, \
                 queue_position_start, queue_position_end, remote_queued \
                 FROM download_tasks WHERE id = 't-fo'",
                [],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, Option<i64>>(6)?,
                        row.get::<_, Option<i64>>(7)?,
                        row.get::<_, i64>(8)?,
                    ))
                },
            )?)
        })
        .await
        .expect("read fo");
    assert_eq!(
        fo_cols,
        (0, None, 0, 0, 0, 0, None, None, 0),
        "fail_over must zero all progress and queue counters"
    );

    // Now test journal_enqueued zeroing stale progress columns on a fresh Queued task.
    mock.log_out(false);
    mock.queue_enqueued(true);
    mock.script_responses(vec![crate::common::acquire::soulseek_peer(1)]);
    db_clocked
        .write("test.seed_enq", |tx| {
            tx.execute(
                "INSERT INTO download_tasks \
                 (id, user_id, artist_name, album_title, release_group_mbid, origin, retry_count, \
                  status, downloaded_bytes, total_size_bytes, progress_percent, files_total, \
                  files_completed, files_failed, queue_position_start, queue_position_end, \
                  remote_queued, outcome_code, error_message, created_at, updated_at) \
                 VALUES ('t-enq', 'u1', 'artist', 'album', 'rg-enq', 'user', 0, 'queued', \
                  888, 999, 88, 3, 2, 1, 7, 10, 1, 'stalled', 'stale err', 1700000000000, 1700000000000)",
                [],
            )?;
            Ok(())
        })
        .await
        .expect("seed enq");
    worker.run_once(2).await;
    let enq_task = journal.read_task("t-enq").await.unwrap().unwrap();
    assert_eq!(enq_task.status, TaskStatus::Downloading);
    assert_eq!(enq_task.outcome_code, None);
    assert_eq!(enq_task.error_message, None);
    assert_eq!(enq_task.downloaded_bytes, 0);
    assert_eq!(enq_task.progress_percent, 0);
    let (e_failed, e_qs, e_qe, e_total): (i64, Option<i64>, Option<i64>, Option<i64>) = db
        .db()
        .read("test.read_enq", |c| {
            Ok::<_, droppedneedle_kernel::db::DbError>(c.query_row(
                "SELECT files_failed, queue_position_start, queue_position_end, total_size_bytes \
                 FROM download_tasks WHERE id = 't-enq'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?)
        })
        .await
        .expect("read enq");
    assert_eq!(e_failed, 0);
    assert_eq!(e_qs, None);
    assert_eq!(e_qe, None);
    assert_ne!(
        e_total,
        Some(999),
        "journal_enqueued must clear stale total_size_bytes from prior attempt"
    );
}

#[tokio::test]
async fn auto_retry_reimports_allowlisted_preserved_fault_before_spawning_successor() {
    use droppedneedle_acquire::downloads::SourceTag;
    use droppedneedle_acquire::downloads::sources::SourceHandle;
    use droppedneedle_acquire::landing::library::LibraryLanding;
    use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
    use droppedneedle_library::identify::sources::ReleaseSource;
    use droppedneedle_library::scan::EffectivePolicy;

    const GROUP_LOCAL: &str = "7d0b7a1e-0000-4000-8000-000000000001";
    const REL_LOCAL: &str = "7d0b7a1e-0000-4000-8000-000000000002";

    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "brief", "user").await.expect("user");
    let dir = db.path().parent().expect("scratch dir").to_path_buf();
    let config = Arc::new(
        ConfigStore::scratch(&dir, Crypto::from_key_bytes(&[9u8; 32]).expect("key"))
            .expect("config"),
    );
    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_700_000_000_000,
    ));
    let platform = crate::common::TestPlatform::on(db.db(), &dir)
        .clock(Arc::clone(&clock) as Arc<dyn droppedneedle_kernel::clock::Clock>)
        .settings(config)
        .build()
        .await;
    crate::common::acquire::save_policy(&platform.settings, |policy| {
        policy.search_review = "off".to_owned();
        policy.auto_retry_max_attempts = 3;
        policy.auto_retry_base_interval_minutes = 1;
    });
    let (library, _) = crate::common::library::library_at(&platform);
    let music = dir.join("music");
    std::fs::create_dir_all(&music).expect("music root");
    library
        .scans
        .add_root(
            Some("music".to_owned()),
            music.to_string_lossy().into_owned(),
            EffectivePolicy::Automatic,
        )
        .expect("root adds");

    let downloads = dir.join("downloads");
    let good = vec![
        crate::acquire_landing::land_file(
            &downloads.join("good"),
            "01 - Mysterons.flac",
            "flac_full_01.flac",
            "Mysterons",
            1,
        ),
        crate::acquire_landing::land_file(
            &downloads.join("good"),
            "02 - Sour Times.flac",
            "flac_full_02.flac",
            "Sour Times",
            2,
        ),
    ];
    let lengths: Vec<Option<u64>> = good
        .iter()
        .map(|path| crate::acquire_landing::length_ms(path))
        .collect();
    let releases: Arc<dyn ReleaseSource> = Arc::new(crate::acquire_landing::Releases(vec![
        crate::acquire_landing::release(
            REL_LOCAL,
            GROUP_LOCAL,
            &["Mysterons", "Sour Times"],
            &lengths,
        ),
    ]));
    let (acquire, fixed) = crate::common::bundles::acquire_serving(
        &platform,
        &library,
        Arc::new(LibraryLanding::new(
            &library,
            crate::common::library::every_priority(releases),
        )),
    );
    fixed.serve(&downloads, &good);

    let handle_json = serde_json::to_string(&SourceHandle {
        job_name: "fixed-job-local".to_owned(),
        filenames: good
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
        ..SourceHandle::new(SourceTag::plugin("fixed"))
    })
    .expect("encode handle");

    // Case A: Allowlisted LocalFault with Preserved attempt -> reimports from disk without spawning successor.
    acquire
        .journal
        .run("test.seed_local_fault", {
            let handle_json = handle_json.clone();
            move |store| {
                store.insert_task(
                    &NewTask {
                        id: "t-local-fault".to_owned(),
                        user_id: "u1".to_owned(),
                        artist_name: "Portishead".to_owned(),
                        album_title: "Dummy".to_owned(),
                        release_group_mbid: GROUP_LOCAL.to_owned(),
                        origin: "user".to_owned(),
                        retry_count: 0,
                    },
                    10.0,
                )?;
                store.insert_attempt(
                    "t-local-fault-a0",
                    "t-local-fault",
                    "plugin:fixed",
                    0,
                    "fixed-job-local",
                    &handle_json,
                    AttemptState::Preserved,
                    10.0,
                )?;
                store.transition_task(
                    "t-local-fault",
                    TaskStatus::Failed,
                    10.0,
                    Some(TaskOutcome::new(
                        Reason::LocalFault,
                        "disk temporarily full",
                    )),
                )
            }
        })
        .await
        .expect("seed local fault");

    acquire.worker.run_once(1).await;
    acquire.worker.wait_for_landings().await;

    let local_after = acquire
        .journal
        .read_task("t-local-fault")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        local_after.status,
        TaskStatus::Completed,
        "allowlisted LocalFault with Preserved attempt must auto-reimport and complete"
    );
    assert_eq!(
        local_after.retry_count, 1,
        "auto-reimport must bump retry_count"
    );
    let local_group_count: i64 = db.db().one(
        "SELECT COUNT(*) FROM download_tasks WHERE release_group_mbid = ?1",
        [GROUP_LOCAL],
    );
    assert_eq!(
        local_group_count, 1,
        "auto-reimport must not spawn a successor task"
    );

    // Case B: FilesMissing tries auto-reimport once on retry_count == 0, then spawns successor on retry_count == 1.
    let missing_path = downloads.join("missing/01.flac");
    fixed.serve(&downloads, std::slice::from_ref(&missing_path));
    let missing_handle = serde_json::to_string(&SourceHandle {
        job_name: "fixed-job-missing".to_owned(),
        filenames: vec![missing_path.to_string_lossy().into_owned()],
        ..SourceHandle::new(SourceTag::plugin("fixed"))
    })
    .expect("encode missing handle");
    acquire
        .journal
        .run("test.seed_missing", move |store| {
            store.insert_task(
                &NewTask {
                    id: "t-files-missing".to_owned(),
                    user_id: "u1".to_owned(),
                    artist_name: "Artist".to_owned(),
                    album_title: "Missing".to_owned(),
                    release_group_mbid: "rg-files-missing".to_owned(),
                    origin: "user".to_owned(),
                    retry_count: 0,
                },
                10.0,
            )?;
            store.insert_attempt(
                "t-files-missing-a0",
                "t-files-missing",
                "plugin:fixed",
                0,
                "fixed-job-missing",
                &missing_handle,
                AttemptState::Preserved,
                10.0,
            )?;
            store.transition_task(
                "t-files-missing",
                TaskStatus::Failed,
                10.0,
                Some(TaskOutcome::new(Reason::FilesMissing, "mount vanished")),
            )
        })
        .await
        .expect("seed missing");

    // Pass 1: retry_count == 0 -> tries reimport, fails again with FilesMissing, bumps retry_count to 1, no successor.
    acquire.worker.run_once(2).await;
    acquire.worker.wait_for_landings().await;
    let missing_after_1 = acquire
        .journal
        .read_task("t-files-missing")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(missing_after_1.status, TaskStatus::Failed);
    assert_eq!(
        missing_after_1.retry_count, 1,
        "FilesMissing on retry_count == 0 must try auto-reimport once"
    );
    let missing_count_1: i64 = db.db().one(
        "SELECT COUNT(*) FROM download_tasks WHERE release_group_mbid = 'rg-files-missing'",
        [],
    );
    assert_eq!(
        missing_count_1, 1,
        "first FilesMissing retry must reimport rather than spawn successor"
    );

    // Pass 2: advance past the retry interval; retry_count == 1 -> skips reimport and spawns a fresh successor!
    clock.advance(60 * 60 * 1_000);
    acquire.worker.run_once(3).await;
    acquire.worker.wait_for_landings().await;
    let missing_count_2: i64 = db.db().one(
        "SELECT COUNT(*) FROM download_tasks WHERE release_group_mbid = 'rg-files-missing'",
        [],
    );
    assert_eq!(
        missing_count_2, 2,
        "second FilesMissing retry (retry_count == 1) must spawn a fresh successor"
    );

    // Case C: Non-allowlisted reasons (NeverStarted, SizeMismatch, ClientDropped, NoSource, None)
    // skip reimport and spawn a fresh successor immediately.
    fixed.serve(&downloads, &good);
    let non_allowlisted: [(&str, &str, Option<Reason>); 5] = [
        ("t-skip-ns", "rg-skip-ns", Some(Reason::NeverStarted)),
        ("t-skip-sm", "rg-skip-sm", Some(Reason::SizeMismatch)),
        ("t-skip-cd", "rg-skip-cd", Some(Reason::ClientDropped)),
        ("t-skip-nosrc", "rg-skip-nosrc", Some(Reason::NoSource)),
        ("t-skip-none", "rg-skip-none", None),
    ];
    acquire
        .journal
        .run("test.seed_non_allowlisted", {
            let handle_json = handle_json.clone();
            move |store| {
                for (id, rg, reason) in non_allowlisted {
                    store.insert_task(
                        &NewTask {
                            id: id.to_owned(),
                            user_id: "u1".to_owned(),
                            artist_name: "Artist".to_owned(),
                            album_title: "Album".to_owned(),
                            release_group_mbid: rg.to_owned(),
                            origin: "user".to_owned(),
                            retry_count: 0,
                        },
                        10.0,
                    )?;
                    store.insert_attempt(
                        &format!("{id}-a0"),
                        id,
                        "plugin:fixed",
                        0,
                        &format!("fixed-job-{id}"),
                        &handle_json,
                        AttemptState::Preserved,
                        10.0,
                    )?;
                    let outcome = reason.map(|r| TaskOutcome::new(r, "non-reimportable failure"));
                    store.transition_task(id, TaskStatus::Failed, 10.0, outcome)?;
                }
                Ok(())
            }
        })
        .await
        .expect("seed non-allowlisted");

    acquire.worker.run_once(4).await;
    acquire.worker.wait_for_landings().await;

    for (id, rg, reason) in non_allowlisted {
        let orig = acquire.journal.read_task(id).await.unwrap().unwrap();
        assert_eq!(
            orig.status,
            TaskStatus::Failed,
            "non-allowlisted {reason:?} must not auto-reimport original task"
        );
        assert_eq!(
            orig.retry_count, 0,
            "non-allowlisted {reason:?} must not bump original task retry_count"
        );
        let count: i64 = db.db().one(
            "SELECT COUNT(*) FROM download_tasks WHERE release_group_mbid = ?1",
            [rg],
        );
        assert_eq!(
            count, 2,
            "non-allowlisted {reason:?} must spawn a fresh successor immediately"
        );
    }
}

#[tokio::test]
async fn unavailable_or_unsuitable_sources_get_one_retry_then_stop() {
    use droppedneedle_acquire::landing::library::LibraryLanding;
    use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
    use droppedneedle_library::identify::sources::ReleaseSource;
    use droppedneedle_library::scan::EffectivePolicy;

    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "brief", "user").await.expect("user");
    let dir = db.path().parent().expect("scratch dir").to_path_buf();
    let config = Arc::new(
        ConfigStore::scratch(&dir, Crypto::from_key_bytes(&[9u8; 32]).expect("key"))
            .expect("config"),
    );
    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_700_000_000_000,
    ));
    let platform = crate::common::TestPlatform::on(db.db(), &dir)
        .clock(Arc::clone(&clock) as Arc<dyn droppedneedle_kernel::clock::Clock>)
        .settings(config)
        .build()
        .await;
    crate::common::acquire::save_policy(&platform.settings, |policy| {
        policy.search_review = "off".to_owned();
        policy.auto_retry_max_attempts = 6;
        policy.auto_retry_base_interval_minutes = 1;
    });
    let (library, _) = crate::common::library::library_at(&platform);
    let music = dir.join("music");
    std::fs::create_dir_all(&music).expect("music root");
    library
        .scans
        .add_root(
            Some("music".to_owned()),
            music.to_string_lossy().into_owned(),
            EffectivePolicy::Automatic,
        )
        .expect("root adds");

    let releases: Arc<dyn ReleaseSource> = Arc::new(crate::acquire_landing::Releases(Vec::new()));
    let (acquire, _fixed) = crate::common::bundles::acquire_serving(
        &platform,
        &library,
        Arc::new(LibraryLanding::new(
            &library,
            crate::common::library::every_priority(releases),
        )),
    );

    // One automatic retry for unavailable or unsuitable sources, then the
    // Wanted watch is the only follow-up; transient outcomes keep the full
    // ladder whatever their generation.
    let cases: [(&str, &str, i64, Option<Reason>, usize); 7] = [
        ("t-ns-0", "rg-ns-0", 0, Some(Reason::NoSource), 2),
        ("t-ns-1", "rg-ns-1", 1, Some(Reason::NoSource), 1),
        ("t-na-1", "rg-na-1", 1, Some(Reason::NothingAllowed), 1),
        ("t-wm-1", "rg-wm-1", 1, Some(Reason::WeakMatch), 1),
        ("t-df-1", "rg-df-1", 1, Some(Reason::DownloadFailed), 2),
        ("t-sf-2", "rg-sf-2", 2, Some(Reason::SourceFailed), 2),
        ("t-ns-5", "rg-ns-5", 5, Some(Reason::NoSource), 1),
    ];
    acquire
        .journal
        .run("test.seed_source_class", move |store| {
            for (id, rg, retry_count, reason, _) in cases {
                store.insert_task(
                    &NewTask {
                        id: id.to_owned(),
                        user_id: "u1".to_owned(),
                        artist_name: "Artist".to_owned(),
                        album_title: id.to_owned(),
                        release_group_mbid: rg.to_owned(),
                        origin: if retry_count == 0 { "user" } else { "retry" }.to_owned(),
                        retry_count,
                    },
                    10.0,
                )?;
                let outcome = reason.map(|r| TaskOutcome::new(r, "source class check"));
                store.transition_task(id, TaskStatus::Failed, 10.0, outcome)?;
            }
            Ok(())
        })
        .await
        .expect("seed source classes");

    acquire.worker.run_once(1).await;
    acquire.worker.wait_for_landings().await;

    for (id, rg, retry_count, reason, want) in cases {
        let orig = acquire.journal.read_task(id).await.unwrap().unwrap();
        assert_eq!(
            orig.status,
            TaskStatus::Failed,
            "seeded {reason:?} at generation {retry_count} must stay failed"
        );
        let count: i64 = db.db().one(
            "SELECT COUNT(*) FROM download_tasks WHERE release_group_mbid = ?1",
            [rg],
        );
        assert_eq!(
            count, want as i64,
            "{reason:?} at generation {retry_count} must leave {want} task(s)"
        );
    }
}

#[tokio::test]
async fn cancelled_task_during_enqueue_skips_client_and_emits_no_warn() {
    use droppedneedle_acquire::slskd::{ReqwestSlskdHttp, SlskdClient};
    use droppedneedle_kernel::http_client::HttpClientFactory;
    use droppedneedle_kernel::runtime_config::secret_sections::SlskdConnection;
    use droppedneedle_testkit::slskd::{MOCK_API_KEY, MockSlskd};
    use tracing::instrument::WithSubscriber as _;

    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(vec![crate::common::acquire::soulseek_peer(1)]);
    mock.queue_enqueued(true);
    mock.set_handler_delay_ms(300);

    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "brief", "user").await.expect("user");
    let dir = db.path().parent().expect("dir").to_path_buf();
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let settings = droppedneedle_acquire::test_support::scratch_settings(&dir.join("settings"))
        .expect("settings");
    settings
        .save_secret_blocking(SlskdConnection {
            enabled: true,
            url: mock.base_url(),
            api_key: MOCK_API_KEY.into(),
            ..SlskdConnection::default()
        })
        .expect("slskd saves");
    crate::common::acquire::review_off_in(&settings);
    let (worker, _) = crate::common::acquire::worker_over(
        &db,
        journal.clone(),
        &settings,
        dir.join("slskd"),
        Arc::new(crate::common::acquire::FixedAlbums::default()),
        None,
        droppedneedle_kernel::events::EventHub::new(),
    )
    .await;

    let http = HttpClientFactory::new().expect("http");
    let slskd_client = SlskdClient::new(ReqwestSlskdHttp::new(
        http.same_host_redirects().clone(),
        &mock.base_url(),
        MOCK_API_KEY,
    ));

    // Race A: Cancel during the slow slskd search, BEFORE SlskdSource::enqueue_pick posts to slskd.
    journal
        .run("test.seed_race_a", |store| {
            store.insert_task(&new_task("t-cancel-search"), 1_000.0)
        })
        .await
        .expect("seed race A");

    let (dispatch_a, warn_buf_a) = crate::common::logs::warnings();
    let run_a = {
        let worker = worker.clone();
        async move { worker.run_once(1).await }.with_subscriber(dispatch_a)
    };
    let cancel_a = async {
        // `max_in_flight` bumps before MockSlskd's search handler delay, whereas
        // `search_texts` is recorded only after the sleep finishes.
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while mock.max_in_flight() == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("Race A search entered mock handler within 10s");
        journal
            .run("test.cancel_a", |store| {
                store.cancel_task("t-cancel-search", 1_001.0)
            })
            .await
            .expect("cancel A");
    };
    tokio::join!(run_a, cancel_a);

    let task_a = journal.read_task("t-cancel-search").await.unwrap().unwrap();
    assert_eq!(task_a.status, TaskStatus::Cancelled);
    assert!(
        journal
            .read_attempts("t-cancel-search")
            .await
            .unwrap()
            .is_empty(),
        "cancelled-during-search task must have no attempts"
    );
    let transfers_a = slskd_client
        .get_downloads("peer-1")
        .await
        .expect("get downloads");
    assert!(
        transfers_a.is_empty(),
        "pre-enqueue cancel check must skip posting to slskd: {transfers_a:?}"
    );
    // MockSlskd only inserts a peer bucket in `transfers` when POST /transfers/downloads/{peer}
    // is called; an empty list from GET /api/v0/transfers/downloads proves enqueue was never sent.
    let all_a_bytes = http
        .no_redirect()
        .get(format!("{}/api/v0/transfers/downloads", mock.base_url()))
        .header("X-API-Key", MOCK_API_KEY)
        .send()
        .await
        .expect("all_transfers A")
        .bytes()
        .await
        .expect("bytes A");
    let all_a: serde_json::Value = serde_json::from_slice(&all_a_bytes).expect("json A");
    assert_eq!(
        all_a,
        serde_json::json!([]),
        "pre-enqueue cancel must skip posting to slskd altogether: {all_a}"
    );
    let warns_a = String::from_utf8(warn_buf_a.lock().unwrap().clone()).unwrap();
    let worker_warns_a: Vec<&str> = warns_a
        .lines()
        .filter(|line| line.contains("droppedneedle_acquire::downloads::"))
        .collect();
    assert!(
        worker_warns_a.is_empty(),
        "cancelling during search must emit zero download-worker WARN logs, got:\n{}",
        worker_warns_a.join("\n")
    );

    // Race B: Cancel AFTER SlskdSource::enqueue_pick posts to slskd (while enqueue HTTP handler
    // is in flight), so journal_enqueued sees Journaled::AlreadyTerminal, aborts cleanly, and
    // emits zero WARN logs.
    mock.reset();
    mock.script_responses(vec![crate::common::acquire::soulseek_peer(1)]);
    mock.queue_enqueued(true);
    mock.set_handler_delay_ms(350);

    journal
        .run("test.seed_race_b", |store| {
            store.insert_task(
                &NewTask {
                    album_title: "album-b".to_owned(),
                    release_group_mbid: "rg-cancel-journal".to_owned(),
                    ..new_task("t-cancel-journal")
                },
                1_000.0,
            )
        })
        .await
        .expect("seed race B");

    let (dispatch_b, warn_buf_b) = crate::common::logs::warnings();
    let run_b = {
        let worker = worker.clone();
        async move { worker.run_once(2).await }.with_subscriber(dispatch_b)
    };
    let cancel_b = async {
        // Wait for the search to be deleted, then briefly for POST /transfers/downloads/peer-1
        // to pass the pre-enqueue check and enter MockSlskd's 350ms delayed enqueue handler.
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while mock.deleted_searches() == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("Race B search completed and deleted within 10s");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        journal
            .run("test.cancel_b", |store| {
                store.cancel_task("t-cancel-journal", 1_001.0)
            })
            .await
            .expect("cancel B");
    };
    tokio::join!(run_b, cancel_b);

    let task_b = journal
        .read_task("t-cancel-journal")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(task_b.status, TaskStatus::Cancelled);
    assert!(
        journal
            .read_attempts("t-cancel-journal")
            .await
            .unwrap()
            .is_empty(),
        "cancelled-before-journal task must have no attempts"
    );
    let transfers_b = slskd_client
        .get_downloads("peer-1")
        .await
        .expect("get downloads");
    assert!(
        transfers_b.is_empty(),
        "journal_enqueued AlreadyTerminal must abort the untracked slskd job: {transfers_b:?}"
    );
    // Verify POST /transfers/downloads/peer-1 really did run before abort (so Race B exercised
    // Journaled::AlreadyTerminal rather than the pre-enqueue check).
    let all_b_bytes = http
        .no_redirect()
        .get(format!("{}/api/v0/transfers/downloads", mock.base_url()))
        .header("X-API-Key", MOCK_API_KEY)
        .send()
        .await
        .expect("all_transfers B")
        .bytes()
        .await
        .expect("bytes B");
    let all_b: serde_json::Value = serde_json::from_slice(&all_b_bytes).expect("json B");
    assert_eq!(
        all_b.as_array().map(Vec::len),
        Some(1),
        "Race B must have reached slskd enqueue and then aborted via Journaled::AlreadyTerminal: {all_b}"
    );
    let warns_b = String::from_utf8(warn_buf_b.lock().unwrap().clone()).unwrap();
    let worker_warns_b: Vec<&str> = warns_b
        .lines()
        .filter(|line| line.contains("droppedneedle_acquire::downloads::"))
        .collect();
    assert!(
        worker_warns_b.is_empty(),
        "Journaled::AlreadyTerminal must emit zero download-worker WARN logs, got:\n{}",
        worker_warns_b.join("\n")
    );
}

#[tokio::test]
async fn away_source_keeps_trying_while_refused_source_waits_six_hours() {
    use crate::common::{TestPlatform, acquire, library, plugin_fakes};
    use droppedneedle_kernel::runtime_config::secret_sections::SlskdConnection;
    use droppedneedle_kernel::{db::Db, test_support::ManualClock};
    use droppedneedle_plugins::{
        host::PluginHost, protocol::methods, runtime::CallError, wiring::tick_store,
    };
    use droppedneedle_testkit::slskd::{MOCK_API_KEY, MockSlskd};
    use serde_json::json;

    const NOW: i64 = 1_700_000_000;
    const STEP_MS: i64 = 15 * 60 * 1000;
    let clock = Arc::new(ManualClock::at(NOW * 1000));
    let db = AcquireDb::new(Db::scratch("away-source-waits").unwrap(), clock.clone());
    db.add_user("u1", "brief", "user").await.unwrap();
    let dir = db.path().parent().unwrap().to_path_buf();
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let platform = TestPlatform::on(db.db(), &dir)
        .clock(clock.clone())
        .build()
        .await;
    let settings = platform.settings.clone();

    let folder = platform.config.plugins_dir().join("other");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("plugin.toml"),
        "[plugin]\nname=\"other\"\nversion=\"1.0.0\"\napi_version=2\nentrypoint=\"plugin:Other\"\n\
         capabilities=[\"download_client\",\"indexer\"]\n[[capability]]\nid=\"download_client\"\n\
         source=\"other\"\ndisplay_name=\"Other\"\n[[capability]]\nid=\"indexer\"\n",
    )
    .unwrap();
    let conn = Arc::new(plugin_fakes::FakeConnection::new());
    conn.answer(methods::SEARCH_ALBUM, Ok(json!([])));
    let plugins = PluginHost::new(
        platform.config.plugins_dir(),
        settings.clone(),
        Arc::new(plugin_fakes::SingleLauncher(conn.clone())),
        tick_store(&platform),
        library::library_at(&platform).0.core,
    );
    plugins.load_all();
    plugins
        .update_settings("other", true, Default::default())
        .unwrap();

    let mock = MockSlskd::start().await.unwrap();
    mock.refuse_while(Some("Disconnected"));
    settings
        .save_secret_blocking(SlskdConnection {
            enabled: true,
            url: mock.base_url(),
            api_key: MOCK_API_KEY.into(),
            ..Default::default()
        })
        .unwrap();
    acquire::review_off_in(&settings);
    let (worker, _) = acquire::worker_over(
        &db,
        journal.clone(),
        &settings,
        dir.join("slskd"),
        Arc::new(acquire::FixedAlbums::default()),
        Some(plugins),
        platform.events.clone(),
    )
    .await;
    let searches = || conn.calls_to(methods::SEARCH_ALBUM).len();

    // 1. Over 7 hours (29 passes, 15m apart): slskd tried every time, plugin only at 0h and 6h.
    journal
        .run("test.seed", |s| {
            s.insert_task(&new_task("t-away"), NOW as f64)
        })
        .await
        .unwrap();
    for pass in 0u64..=28 {
        if pass > 0 {
            clock.advance(STEP_MS);
        }
        worker.work_once(pass + 1).await;
    }
    let waiting = journal.read_task("t-away").await.unwrap().unwrap();
    assert_eq!(waiting.status, TaskStatus::Queued);
    assert_eq!((mock.statuses().requests(), searches()), (29, 2));

    // 2. Saving download policy re-asks the refused plugin at the next try; slskd returning starts it.
    acquire::save_policy(&settings, |p| p.ignored_terms = vec!["promo".into()]);
    clock.advance(STEP_MS);
    worker.work_once(30).await;
    assert_eq!(searches(), 3);
    mock.refuse_while(None);
    mock.script_responses(vec![acquire::soulseek_peer(1)]);
    mock.queue_enqueued(true);
    clock.advance(STEP_MS);
    worker.work_once(31).await;
    let started = journal.read_task("t-away").await.unwrap().unwrap();
    assert_eq!((started.status, searches()), (TaskStatus::Downloading, 3));

    // 3. A search that failed is asked again at the next try. When the away source returns with
    // nothing, a remembered refusal keeps its precedence.
    conn.answer(methods::SEARCH_ALBUM, Err(CallError::Timeout));
    mock.refuse_while(Some("Disconnected"));
    let second = NewTask {
        release_group_mbid: "rg-2".into(),
        ..new_task("t-prec")
    };
    journal
        .run("test.seed", move |s| s.insert_task(&second, NOW as f64))
        .await
        .unwrap();
    worker.work_once(32).await;
    conn.answer(
        methods::SEARCH_ALBUM,
        Ok(json!([{"title": "artist - album promo", "size_bytes": 1, "score": 1.0, "payload": "p1"}])),
    );
    clock.advance(STEP_MS);
    worker.work_once(33).await;
    assert_eq!(searches(), 5);
    mock.refuse_while(None);
    mock.script_responses(vec![]);
    clock.advance(STEP_MS);
    worker.work_once(34).await;
    let settled = journal.read_task("t-prec").await.unwrap().unwrap();
    assert_eq!(
        (settled.status, settled.outcome_code),
        (TaskStatus::Failed, Some(Reason::NothingAllowed))
    );
    assert_eq!(searches(), 5);
}

#[tokio::test]
async fn cancelled_slskd_task_keeps_succeeded_ended_at_for_discard_and_cleans_numbered_copy() {
    use droppedneedle_acquire::downloads::{AttemptState, SourceHandle, SourceTag};
    use droppedneedle_acquire::slskd::{ReqwestSlskdHttp, SlskdClient};
    use droppedneedle_kernel::http_client::HttpClientFactory;
    use droppedneedle_kernel::runtime_config::secret_sections::SlskdConnection;
    use droppedneedle_testkit::slskd::{MOCK_API_KEY, MockSlskd};

    const DOTNET_EPOCH_TICKS: i64 = 621_355_968_000_000_000;
    // 2026-06-15T12:00:00.000Z
    const T_ENQ_MS: i64 = 1_781_524_800_000;
    // 2026-06-15T11:59:00.000Z (60s before enqueue)
    const T_STALE_MS: i64 = T_ENQ_MS - 60_000;
    const T_STALE_ISO: &str = "2026-06-15T11:59:00.000Z";
    // 2026-06-15T12:00:10.000Z (10s after enqueue)
    const T_DONE_MS: i64 = T_ENQ_MS + 10_000;
    const T_DONE_ISO: &str = "2026-06-15T12:00:10.000Z";
    let ticks = |ms: i64| DOTNET_EPOCH_TICKS + ms * 10_000;

    let mock = MockSlskd::start().await.expect("mock starts");
    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "brief", "user").await.expect("user");
    let dir = db.path().parent().expect("dir").to_path_buf();
    let mount = dir.join("slskd");
    let album = mount.join("Dummy (1994)");
    std::fs::create_dir_all(&album).expect("album dir");

    let remote_1 = r"@@music\Dummy (1994)\01 Mysterons.flac".to_owned();
    let remote_2 = r"@@music\Dummy (1994)\02 Sour Times.flac".to_owned();
    let track1_plain = album.join("01 Mysterons.flac");
    let track1_own = album.join(format!("01 Mysterons_{}.flac", ticks(T_DONE_MS)));
    let track2_plain = album.join("02 Sour Times.flac");
    let track2_stale = album.join(format!("02 Sour Times_{}.flac", ticks(T_STALE_MS)));
    std::fs::write(&track1_plain, b"flac-data").expect("t1 plain");
    std::fs::write(&track1_own, b"flac-data").expect("t1 own");
    std::fs::write(&track2_plain, b"flac-data").expect("t2 plain");
    std::fs::write(&track2_stale, b"flac-data").expect("t2 stale");

    // Track 1 finished after enqueue; Track 2 has an older pre-enqueue Completed, Succeeded
    // transfer from another download plus this attempt's InProgress transfer.
    mock.inject_transfer_ended(
        "peer-1",
        &remote_1,
        9,
        9,
        "Completed, Succeeded",
        None,
        None,
        Some(T_DONE_ISO),
    );
    mock.inject_transfer_ended(
        "peer-1",
        &remote_2,
        9,
        9,
        "Completed, Succeeded",
        None,
        None,
        Some(T_STALE_ISO),
    );
    mock.inject_transfer_ended(
        "peer-1",
        &remote_2,
        9,
        3,
        "InProgress",
        None,
        Some(T_DONE_ISO),
        None,
    );

    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let settings = droppedneedle_acquire::test_support::scratch_settings(&dir.join("settings"))
        .expect("settings");
    settings
        .save_secret_blocking(SlskdConnection {
            enabled: true,
            url: mock.base_url(),
            api_key: MOCK_API_KEY.into(),
            ..SlskdConnection::default()
        })
        .expect("slskd saves");
    crate::common::acquire::review_off_in(&settings);
    let (worker, _) = crate::common::acquire::worker_over(
        &db,
        journal.clone(),
        &settings,
        mount,
        Arc::new(crate::common::acquire::FixedAlbums::default()),
        None,
        droppedneedle_kernel::events::EventHub::new(),
    )
    .await;

    let handle = SourceHandle {
        username: "peer-1".to_owned(),
        filenames: vec![remote_1.clone(), remote_2.clone()],
        sizes: vec![9, 9],
        enqueued_at_ms: Some(T_ENQ_MS),
        job_name: "slskd-cancel-numbered".to_owned(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let handle_json = serde_json::to_string(&handle).expect("encode handle");
    journal
        .run("test.seed_cancel", move |store| {
            store.insert_task(&new_task("t-cancel-numbered"), 1_000.0)?;
            store.insert_attempt(
                "a-cancel-numbered",
                "t-cancel-numbered",
                "soulseek",
                0,
                "slskd-cancel-numbered",
                &handle_json,
                AttemptState::InUse,
                1_000.0,
            )?;
            store.cancel_task("t-cancel-numbered", 1_001.0)?;
            Ok(())
        })
        .await
        .expect("seed and cancel");

    worker.run_once(1).await;

    let attempts = journal
        .read_attempts("t-cancel-numbered")
        .await
        .expect("reads attempts");
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].state, AttemptState::Complete);

    assert!(
        !track1_own.exists(),
        "cancelled attempt's succeeded numbered copy must be removed during discard"
    );
    assert!(
        track1_plain.is_file(),
        "pre-existing plain track 1 must stay"
    );
    assert!(
        track2_stale.is_file(),
        "stale pre-enqueue completed transfer's numbered copy must stay after active transfer is aborted"
    );
    assert!(
        track2_plain.is_file(),
        "stale pre-enqueue completed transfer's plain file must stay"
    );

    let http = HttpClientFactory::new().expect("http");
    let slskd_client = SlskdClient::new(ReqwestSlskdHttp::new(
        http.same_host_redirects().clone(),
        &mock.base_url(),
        MOCK_API_KEY,
    ));
    let remaining = slskd_client
        .get_downloads("peer-1")
        .await
        .expect("get downloads");
    assert!(
        remaining.is_empty(),
        "discard must clear all matched slskd transfer records after file cleanup: {remaining:?}"
    );
}
