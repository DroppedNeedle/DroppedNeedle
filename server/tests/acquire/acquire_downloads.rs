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

    assert_eq!(
        policy.next_retry_at(0, now, "failed", None, DispatchOrigin::User),
        Some(now + 900.0)
    );
    assert_eq!(
        policy.next_retry_at(6, now, "failed", None, DispatchOrigin::User),
        None
    );
    assert_eq!(
        policy.next_retry_at(0, now, "completed", None, DispatchOrigin::User),
        None
    );
    for capped in [
        Reason::NoSource,
        Reason::NothingAllowed,
        Reason::TrackNotFound,
        Reason::AlbumReleasesExhausted,
    ] {
        assert_eq!(
            policy.effective_max_attempts(Some(capped), DispatchOrigin::User),
            1,
            "{capped}"
        );
        assert_eq!(
            policy.next_retry_at(0, now, "failed", Some(capped), DispatchOrigin::User),
            Some(now + 900.0),
            "{capped} retries once"
        );
        assert_eq!(
            policy.next_retry_at(1, now, "failed", Some(capped), DispatchOrigin::User),
            None,
            "{capped} stops at 1"
        );
    }
    assert_eq!(
        policy.effective_max_attempts(Some(Reason::DownloadFailed), DispatchOrigin::Wanted),
        1
    );
    assert_eq!(
        policy.effective_max_attempts(Some(Reason::DownloadFailed), DispatchOrigin::Upgrade),
        0
    );
    for transient in [
        Reason::SourceUnanswered,
        Reason::DownloadFailed,
        Reason::WeakMatch,
    ] {
        assert_eq!(
            policy.effective_max_attempts(Some(transient), DispatchOrigin::User),
            6,
            "{transient}"
        );
        assert!(
            policy
                .next_retry_at(1, now, "failed", Some(transient), DispatchOrigin::User)
                .is_some(),
            "{transient} continues past 1"
        );
    }
    let disabled = RetryPolicy {
        enabled: false,
        ..RetryPolicy::default()
    };
    assert_eq!(
        disabled.effective_max_attempts(Some(Reason::DownloadFailed), DispatchOrigin::User),
        0
    );
    let zero_max = RetryPolicy {
        max_attempts: 0,
        ..RetryPolicy::default()
    };
    assert_eq!(
        zero_max.effective_max_attempts(Some(Reason::NoSource), DispatchOrigin::Wanted),
        0
    );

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
    let mut held_entries = Vec::new();
    for (group, task) in [("rg-held", "first"), ("rg-up", "up")] {
        let (entry, _) = held
            .hold(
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
        held_entries.push(entry);
    }
    let (held_entry, up_entry) = (held_entries[0], held_entries[1]);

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

    // A single waits on a held copy of its recording, whatever album either
    // download names.
    for (id, group, recording) in [
        ("song", "rg-single", "rec-1"),
        ("song-again", "rg-best-of", "rec-1"),
        ("other-song", "rg-single", "rec-2"),
    ] {
        let mut task = new_task(id);
        task.release_group_mbid = group.to_owned();
        store.insert_track_task(&task, recording, now).unwrap();
        store
            .transition_task(id, TaskStatus::Failed, now, None)
            .unwrap();
    }
    let (song_entry, _) = held
        .hold(
            &NewEntry {
                user_id: Some("u1".to_owned()),
                origin: EntryOrigin::Download,
                key: GroupKey::Album("rg-single".to_owned()),
                release_group_mbid: Some("rg-single".to_owned()),
                recording_mbid: Some("rec-1".to_owned()),
                drop_item_id: None,
                artist_name: None,
                album_title: None,
            },
            &[NewFile {
                source_task_id: Some("song".to_owned()),
                ..NewFile::new(
                    HeldRoot::Held,
                    "song.flac",
                    Reason::AlbumVersionOnly,
                    "soulseek",
                )
            }],
            1,
        )
        .unwrap();
    assert_eq!(
        held.album_version_files("u1", "rec-1", "").unwrap().len(),
        1
    );
    for (recording, not) in [("rec-1", "song"), ("rec-2", ""), ("", "")] {
        let files = held.album_version_files("u1", recording, not).unwrap();
        assert!(files.is_empty(), "{recording:?} {not:?}: {files:?}");
    }

    // The list answers as the single reads do, across its statement chunks.
    let mut ids: Vec<String> = (0..500).map(|n| format!("unknown-{n}")).collect();
    ids.extend(
        [
            "again",
            "elsewhere",
            "live",
            "up",
            "asked",
            "song",
            "song-again",
            "other-song",
        ]
        .map(str::to_owned),
    );
    let holding = held.asks_holding(&ids).unwrap();
    assert_eq!(
        holding,
        ["again", "up", "song", "song-again"]
            .map(str::to_owned)
            .into_iter()
            .collect()
    );
    let entries = held.asks_holding_entries(&ids).unwrap();
    let mut entry_keys: Vec<String> = entries.keys().cloned().collect();
    entry_keys.sort();
    let mut expected_keys: Vec<String> = holding.into_iter().collect();
    expected_keys.sort();
    assert_eq!(entry_keys, expected_keys);
    let expect = |task: &str, entry_id: i64| {
        assert_eq!(
            entries.get(task),
            Some(&droppedneedle_acquire::held::store::HeldEntryRef {
                entry_id,
                owner_user_id: Some("u1".to_owned()),
            }),
            "{task}"
        );
    };
    expect("again", held_entry);
    expect("up", up_entry);
    expect("song", song_entry);
    expect("song-again", song_entry);

    // A newer open entry blocking the same task wins.
    let (newer_entry, _) = held
        .hold(
            &NewEntry {
                user_id: Some("u1".to_owned()),
                origin: EntryOrigin::Download,
                key: GroupKey::Task("newer".to_owned()),
                release_group_mbid: None,
                recording_mbid: None,
                drop_item_id: None,
                artist_name: None,
                album_title: None,
            },
            &[NewFile {
                source_task_id: Some("again".to_owned()),
                ..NewFile::new(
                    HeldRoot::Held,
                    "newer.flac",
                    Reason::TargetOccupied,
                    "soulseek",
                )
            }],
            5,
        )
        .unwrap();
    let entries = held.asks_holding_entries(&ids).unwrap();
    assert_eq!(
        entries.get("again"),
        Some(&droppedneedle_acquire::held::store::HeldEntryRef {
            entry_id: newer_entry,
            owner_user_id: Some("u1".to_owned()),
        })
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

    assert!(matches!(
        store.begin_reimport("kept", "kept-a0", now).unwrap(),
        ReimportStart::Begun { .. }
    ));
    let row = store.get_task("kept").unwrap().unwrap();
    assert_eq!(row.status, TaskStatus::Processing);
    assert!(row.error_message.is_none());
    assert!(row.completed_at.is_none());
    assert!(
        matches!(
            store.begin_reimport("kept", "kept-a0", now).unwrap(),
            ReimportStart::NotReimportable
        ),
        "already running"
    );
    assert!(matches!(
        store.begin_reimport("live", "live-a0", now).unwrap(),
        ReimportStart::NotReimportable
    ));
    assert!(matches!(
        store.begin_reimport("missing", "missing-a0", now).unwrap(),
        ReimportStart::NotReimportable
    ));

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
    assert!(matches!(
        store
            .begin_reimport("reimported", "reimported-a0", now)
            .unwrap(),
        ReimportStart::Begun { .. }
    ));
    conn.execute(
        "UPDATE download_attempts SET completed_at = 1.0, updated_at = 1.0 \
         WHERE task_id = 'reimported'",
        [],
    )
    .unwrap();
    // A reimport takes back files cleanup has not leased yet.
    assert!(matches!(
        store.begin_reimport("taken", "taken-a0", now).unwrap(),
        ReimportStart::Begun { .. }
    ));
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
        assert!(
            matches!(
                store
                    .begin_reimport(task, &format!("{task}-a0"), now)
                    .unwrap(),
                ReimportStart::FilesGone
            ),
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
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::test_support::save_tags;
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
async fn cancelled_task_during_enqueue_skips_client_and_emits_no_warn() {
    use droppedneedle_acquire::slskd::{ReqwestSlskdHttp, SlskdClient};
    use droppedneedle_kernel::http_client::HttpClientFactory;
    use droppedneedle_kernel::runtime_config::secret_sections::SlskdConnection;
    use droppedneedle_testkit::slskd::{MOCK_API_KEY, MockSlskd};
    use tracing::instrument::WithSubscriber as _;

    let mock = MockSlskd::start().await.expect("mock starts");
    mock.script_responses(vec![crate::common::acquire::soulseek_peer(1)]);
    mock.queue_enqueued(true);
    let search_gate = mock.hold_next_search();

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
        tokio::time::timeout(crate::common::PATIENCE, search_gate.wait_entered())
            .await
            .expect("Race A search entered mock handler");
        journal
            .run("test.cancel_a", |store| {
                store.cancel_task("t-cancel-search", 1_001.0)
            })
            .await
            .expect("cancel A");
        search_gate.release();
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
    #[allow(clippy::disallowed_methods)] // Loopback mock inspection reads small JSON transfer list.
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
    let enqueue_gate = mock.hold_next_enqueue();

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
        // Wait deterministically until POST /transfers/downloads/peer-1 has
        // entered MockSlskd's enqueue handler (past the pre-enqueue cancel check).
        tokio::time::timeout(crate::common::PATIENCE, enqueue_gate.wait_entered())
            .await
            .expect("Race B enqueue entered mock handler");
        journal
            .run("test.cancel_b", |store| {
                store.cancel_task("t-cancel-journal", 1_001.0)
            })
            .await
            .expect("cancel B");
        enqueue_gate.release();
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
    #[allow(clippy::disallowed_methods)] // Loopback mock inspection reads small JSON transfer list.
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

/// Covers three acquisition invariants:
/// 1. Legacy 0x1F Soulseek quarantine identities match v3 candidates.
/// 2. Deferred Soulseek cleanup skips a shared (peer, folder) while another
///    attempt is active/preserved (even when materialized_paths_json is set)
///    without bumping cleanup_failures, and cleans once the sibling settles.
/// 3. A reimport whose caller disconnects stays tracked in landings and drains
///    before wait_for_landings returns.
#[tokio::test]
async fn deferred_cleanup_skips_folder_shared_by_active_sibling_and_reimport_drains_on_shutdown() {
    use axum::Router;
    use axum::routing::get;
    use droppedneedle_acquire::downloads::quarantine::Blocklist;
    use droppedneedle_acquire::downloads::{AttemptState, SourceHandle, SourceTag};
    use droppedneedle_kernel::runtime_config::secret_sections::SlskdConnection;
    use droppedneedle_testkit::slskd::{MOCK_API_KEY, MockSlskd};
    use std::time::Duration;
    use tokio::net::TcpListener;
    use tokio::sync::Notify;

    // 1. Legacy 0x1F Soulseek quarantine identity matches v3 candidate.
    let blocklist = Blocklist::for_source(
        &SourceTag::Soulseek,
        vec![(
            "soulseek".to_owned(),
            "alice\u{1f}Music\\Album\\01.flac".to_owned(),
        )],
    );
    assert!(
        blocklist.blocks_file("alice", "Music\\Album\\01.flac"),
        "legacy 0x1F Soulseek quarantine row must block matching candidate"
    );

    // 2. Cross-task Soulseek shared-folder cleanup guard (sanitised leaf alias
    // + materialized_paths_json populated).
    let mock = MockSlskd::start().await.expect("mock starts");
    let db = AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "brief", "user").await.expect("user");
    let dir = db.path().parent().expect("dir").to_path_buf();
    let mount = dir.join("slskd");
    let album_dir = mount.join("Album_ 1");
    std::fs::create_dir_all(&album_dir).expect("album dir");
    let file_1 = album_dir.join("01.flac");
    std::fs::write(&file_1, b"flac-track-1").expect("write track 1");

    let remote_1 = r"@@music\Artist\Album: 1\01.flac".to_owned();
    let remote_2 = r"@@music\Artist\Album_ 1\02.flac".to_owned();
    mock.inject_transfer(
        "peer-shared",
        &remote_1,
        12,
        "Completed, Succeeded",
        None,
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
        mount.clone(),
        Arc::new(crate::common::acquire::FixedAlbums::default()),
        None,
        droppedneedle_kernel::events::EventHub::new(),
    )
    .await;

    let handle_1 = SourceHandle {
        username: "peer-shared".to_owned(),
        filenames: vec![remote_1.clone()],
        sizes: vec![12],
        job_name: "slskd-job-1".to_owned(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let handle_2 = SourceHandle {
        username: "peer-shared".to_owned(),
        filenames: vec![remote_2.clone()],
        sizes: vec![12],
        job_name: "slskd-job-2".to_owned(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let h1_json = serde_json::to_string(&handle_1).expect("encode h1");
    let h2_json = serde_json::to_string(&handle_2).expect("encode h2");
    let mat_paths =
        serde_json::to_string(&vec![file_1.to_string_lossy().into_owned()]).expect("encode paths");

    journal
        .run("test.seed_shared_cleanup", move |store| {
            store.insert_task(&new_task("t-clean-1"), 1_000.0)?;
            store.transition_task("t-clean-1", TaskStatus::Failed, 1_000.0, Some(mount_gone()))?;
            store.insert_attempt(
                "a-clean-1",
                "t-clean-1",
                "soulseek",
                0,
                "slskd-job-1",
                &h1_json,
                AttemptState::CleanupPending,
                1_000.0,
            )?;
            store.insert_task(&new_task("t-live-2"), 1_000.0)?;
            store.transition_task("t-live-2", TaskStatus::Failed, 1_000.0, Some(mount_gone()))?;
            store.insert_attempt(
                "a-live-2",
                "t-live-2",
                "soulseek",
                0,
                "slskd-job-2",
                &h2_json,
                AttemptState::Preserved,
                1_000.0,
            )?;
            Ok(())
        })
        .await
        .expect("seed shared cleanup");
    db.write("test.set_materialized", move |tx| {
        tx.execute(
            "UPDATE download_attempts SET materialized_paths_json = ?1, next_retry_at = 0 WHERE id = 'a-clean-1'",
            [&mat_paths],
        )?;
        Ok(())
    })
    .await
    .expect("set materialized paths");

    worker.work_once(1).await;

    assert!(
        file_1.is_file(),
        "deferred cleanup must not unlink a folder shared by an active/preserved sibling"
    );
    let a1 = journal.read_attempts("t-clean-1").await.unwrap();
    assert_eq!(a1[0].state, AttemptState::CleanupPending);
    assert_eq!(
        a1[0].cleanup_failures, 0,
        "postponing for a live sibling must not bump cleanup_failures"
    );

    // Once sibling settles to Complete, cleanup runs and removes the file.
    db.write("test.settle_sibling", |tx| {
        tx.execute(
            "UPDATE download_attempts SET state = 'complete' WHERE id = 'a-live-2'",
            [],
        )?;
        tx.execute(
            "UPDATE download_attempts SET next_retry_at = 0 WHERE id = 'a-clean-1'",
            [],
        )?;
        Ok(())
    })
    .await
    .expect("settle sibling");

    worker.work_once(2).await;

    let a1 = journal.read_attempts("t-clean-1").await.unwrap();
    assert_eq!(a1[0].state, AttemptState::Complete);
    assert!(
        !file_1.exists(),
        "once sibling settles, postponed cleanup removes the file"
    );

    // 2b. Cross-peer defense-in-depth inside SlskdSource::discard_records:
    // different usernames bypass cleanup.rs's same-peer defer, reaching
    // discard_records with materialized_paths_json populated. The shared file
    // referenced by peer-beta's preserved handle must stay on disk while a
    // non-overlapping solo file in the same discard is removed.
    let xpeer_dir = mount.join("CrossPeer_ 1");
    std::fs::create_dir_all(&xpeer_dir).expect("xpeer dir");
    let xpeer_shared = xpeer_dir.join("01.flac");
    let xpeer_solo = xpeer_dir.join("02-solo.flac");
    std::fs::write(&xpeer_shared, b"cross-peer-shared").expect("write xpeer shared");
    std::fs::write(&xpeer_solo, b"solo-delete-me").expect("write xpeer solo");

    let xpeer_remote_shared = r"@@music\Artist\CrossPeer: 1\01.flac".to_owned();
    let xpeer_remote_solo = r"@@music\Artist\CrossPeer: 1\02-solo.flac".to_owned();
    let xpeer_remote_sib = r"@@music\Other\CrossPeer_ 1\01.flac".to_owned();
    let xpeer_handle_clean = SourceHandle {
        username: "peer-alpha".to_owned(),
        filenames: vec![xpeer_remote_shared.clone(), xpeer_remote_solo.clone()],
        sizes: vec![17, 14],
        job_name: "slskd-xpeer-clean".to_owned(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let xpeer_handle_live = SourceHandle {
        username: "peer-beta".to_owned(),
        filenames: vec![xpeer_remote_sib],
        sizes: vec![17],
        job_name: "slskd-xpeer-live".to_owned(),
        ..SourceHandle::new(SourceTag::Soulseek)
    };
    let xh1_json = serde_json::to_string(&xpeer_handle_clean).expect("encode xh1");
    let xh2_json = serde_json::to_string(&xpeer_handle_live).expect("encode xh2");
    let xpeer_mat_paths = serde_json::to_string(&vec![
        xpeer_shared.to_string_lossy().into_owned(),
        xpeer_solo.to_string_lossy().into_owned(),
    ])
    .expect("encode xpeer paths");

    journal
        .run("test.seed_xpeer_cleanup", move |store| {
            store.insert_task(&new_task("t-xpeer-clean"), 1_000.0)?;
            store.transition_task(
                "t-xpeer-clean",
                TaskStatus::Failed,
                1_000.0,
                Some(mount_gone()),
            )?;
            store.insert_attempt(
                "a-xpeer-clean",
                "t-xpeer-clean",
                "soulseek",
                0,
                "slskd-xpeer-clean",
                &xh1_json,
                AttemptState::CleanupPending,
                1_000.0,
            )?;
            store.insert_task(&new_task("t-xpeer-live"), 1_000.0)?;
            store.transition_task(
                "t-xpeer-live",
                TaskStatus::Failed,
                1_000.0,
                Some(mount_gone()),
            )?;
            store.insert_attempt(
                "a-xpeer-live",
                "t-xpeer-live",
                "soulseek",
                0,
                "slskd-xpeer-live",
                &xh2_json,
                AttemptState::Preserved,
                1_000.0,
            )?;
            Ok(())
        })
        .await
        .expect("seed xpeer cleanup");
    db.write("test.set_xpeer_materialized", move |tx| {
        tx.execute(
            "UPDATE download_attempts SET materialized_paths_json = ?1, next_retry_at = 0 WHERE id = 'a-xpeer-clean'",
            [&xpeer_mat_paths],
        )?;
        Ok(())
    })
    .await
    .expect("set xpeer materialized paths");

    worker.work_once(3).await;

    let a_xpeer = journal.read_attempts("t-xpeer-clean").await.unwrap();
    assert_eq!(
        a_xpeer[0].state,
        AttemptState::Complete,
        "different peers reach SlskdSource::discard_records directly"
    );
    assert!(
        xpeer_shared.is_file(),
        "discard_records must protect cross-peer sibling file even with materialized_paths_json populated"
    );
    assert!(
        !xpeer_solo.exists(),
        "non-overlapping file in materialized_paths_json must still be removed"
    );

    // 3. Cancellation-safe reimport tracked in landings and drained on shutdown.
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let started_h = Arc::clone(&started);
    let release_h = Arc::clone(&release);
    let released_h = Arc::clone(&released);
    let gated_router = Router::new().route(
        "/api",
        get(move || {
            let started = Arc::clone(&started_h);
            let release = Arc::clone(&release_h);
            let released = Arc::clone(&released_h);
            async move {
                started.notify_one();
                while !released.load(std::sync::atomic::Ordering::Acquire) {
                    let notified = release.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    if released.load(std::sync::atomic::Ordering::Acquire) {
                        break;
                    }
                    notified.await;
                }
                axum::Json(serde_json::json!({
                    "history": { "slots": [] },
                    "queue": { "slots": [] }
                }))
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let gated_port = listener.local_addr().expect("addr").port();
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, gated_router).await;
    });

    crate::common::acquire::save_sabnzbd(
        &settings,
        &format!("http://127.0.0.1:{gated_port}"),
        &mount,
    );

    let reimport_handle = SourceHandle {
        job_name: "usenet-reimport-1".to_owned(),
        nzo_id: "SABnzbd_nzo_reimport".to_owned(),
        ..SourceHandle::new(SourceTag::Usenet)
    };
    let rh_json = serde_json::to_string(&reimport_handle).expect("encode rh");
    journal
        .run("test.seed_reimport", move |store| {
            store.insert_task(&new_task("t-reimport"), 1_000.0)?;
            store.transition_task(
                "t-reimport",
                TaskStatus::Failed,
                1_000.0,
                Some(mount_gone()),
            )?;
            store.insert_attempt(
                "a-reimport",
                "t-reimport",
                "usenet",
                0,
                "usenet-reimport-1",
                &rh_json,
                AttemptState::Preserved,
                1_000.0,
            )?;
            Ok(())
        })
        .await
        .expect("seed reimport");

    let worker_call = Arc::clone(&worker);
    let caller = tokio::spawn(async move { worker_call.reimport("t-reimport").await });
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("reimport reaches source.landed");

    // Simulate HTTP client disconnect by aborting the caller task.
    caller.abort();
    let _ = caller.await;

    // wait_for_landings must block while the detached reimport is still in flight.
    use futures_util::FutureExt as _;
    let wait = worker.wait_for_landings();
    tokio::pin!(wait);
    assert!(
        wait.as_mut().now_or_never().is_none(),
        "wait_for_landings must wait for in-flight reimport even after caller disconnected"
    );
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert!(
        wait.as_mut().now_or_never().is_none(),
        "wait_for_landings must remain pending across yields while detached reimport is active"
    );

    released.store(true, std::sync::atomic::Ordering::Release);
    release.notify_waiters();
    tokio::time::timeout(Duration::from_secs(5), &mut wait)
        .await
        .expect("reimport drains cleanly on shutdown");

    let settled = journal.read_task("t-reimport").await.unwrap().unwrap();
    assert_ne!(
        settled.status,
        TaskStatus::Processing,
        "detached reimport must finish settling before wait_for_landings returns"
    );

    // Post-close reimport rejects immediately with Busy (HTTP 503) without mutating DB state.
    worker.close_landings();
    let post_close = worker.reimport("t-reimport").await;
    assert!(
        matches!(
            post_close,
            Err(droppedneedle_acquire::downloads::worker::ReimportError::Busy(_))
        ),
        "reimport after close_landings must return Busy: {post_close:?}"
    );
    server_task.abort();

    // 4. Verify ACTIVE_SLSKD_HANDLES* queries stay pinned on
    // idx_download_attempts_cleanup BOTH without sqlite_stat1 AND after
    // ANALYZE over skewed historical complete rows (never falling back to
    // idx_download_attempts_job or full SCAN download_attempts).
    let plan_dir = scratch_dir("slskd-plan");
    let plan_conn = scratch_store(&plan_dir);
    let assert_cleanup_plan = |phase: &str| {
        for (label, query) in [
            (
                "active_slskd_handles",
                "EXPLAIN QUERY PLAN SELECT handle_json, materialized_paths_json \
                 FROM download_attempts \
                 INDEXED BY idx_download_attempts_cleanup \
                 WHERE +source = 'soulseek' AND state IN ('acquiring', 'in_use', 'preserved') \
                 AND handle_json != '' AND ('' = '' OR job_name != '')",
            ),
            (
                "active_slskd_handles_except_attempt",
                "EXPLAIN QUERY PLAN SELECT handle_json FROM download_attempts \
                 INDEXED BY idx_download_attempts_cleanup \
                 WHERE +source = 'soulseek' AND state IN ('acquiring', 'in_use', 'preserved') \
                 AND handle_json != '' AND id != 'a1'",
            ),
        ] {
            let mut stmt = plan_conn.prepare(query).expect("prepare eqp");
            let details: Vec<String> = stmt
                .query_map([], |row| row.get::<_, String>(3))
                .expect("eqp")
                .collect::<Result<_, _>>()
                .expect("eqp collect");
            assert!(
                details
                    .iter()
                    .any(|line| line.contains("idx_download_attempts_cleanup")),
                "{phase}/{label}: expected idx_download_attempts_cleanup, got {details:?}"
            );
            assert!(
                !details
                    .iter()
                    .any(|line| line.contains("idx_download_attempts_job")),
                "{phase}/{label}: must not scan idx_download_attempts_job: {details:?}"
            );
            assert!(
                !details
                    .iter()
                    .any(|line| line.contains("SCAN download_attempts")),
                "{phase}/{label}: must not full-scan download_attempts: {details:?}"
            );
        }
    };
    assert_cleanup_plan("no-stat1");

    // Seed skewed data: 1,000 complete rows + a few acquiring/preserved rows,
    // then run ANALYZE so sqlite_stat1 is populated.
    plan_conn.execute_batch("BEGIN IMMEDIATE;").expect("begin");
    {
        let store = DownloadStore::new(&plan_conn);
        store
            .insert_task(&new_task("t-plan-parent"), 1_000.0)
            .expect("insert parent task");
        for idx in 0..1_000_i64 {
            let id = format!("a-complete-{idx}");
            let job = format!("job-complete-{idx}");
            store
                .insert_attempt(
                    &id,
                    "t-plan-parent",
                    "soulseek",
                    idx,
                    &job,
                    r#"{"source":"soulseek","username":"p","filenames":["a.flac"]}"#,
                    AttemptState::Complete,
                    1_000.0,
                )
                .expect("insert complete attempt");
        }
        for (idx, state) in [
            (2_000, AttemptState::Acquiring),
            (2_001, AttemptState::Acquiring),
            (2_002, AttemptState::Preserved),
            (2_003, AttemptState::Preserved),
        ] {
            let id = format!("a-active-{idx}");
            let job = format!("job-active-{idx}");
            store
                .insert_attempt(
                    &id,
                    "t-plan-parent",
                    "soulseek",
                    idx,
                    &job,
                    r#"{"source":"soulseek","username":"p","filenames":["b.flac"]}"#,
                    state,
                    1_000.0,
                )
                .expect("insert active attempt");
        }
    }
    plan_conn
        .execute_batch("COMMIT; ANALYZE;")
        .expect("commit and analyze");
    let stat_rows: i64 = plan_conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_stat1 WHERE tbl = 'download_attempts'",
            [],
            |row| row.get(0),
        )
        .expect("stat1 count");
    assert!(stat_rows > 0, "ANALYZE must populate sqlite_stat1");
    assert_cleanup_plan("skewed-analyze");

    // 5. End-to-end HeldService `run_to_end` / `HeldActionGuard` shutdown drain:
    // start a real HTTP held action (`POST /api/v3/held/{entry_id}/recheck`),
    // park it inside a gated LandingLibrary::fingerprints call, abort the HTTP
    // client caller mid-flight, start Supervisor::shutdown, prove shutdown
    // closes new held actions (503) AND stays pending while the detached
    // run_to_end task still holds its HeldActionGuard, then release the gate
    // and assert shutdown finishes cleanly with the entry released back to Held.
    struct GatedFingerprintsLanding {
        inner: Arc<droppedneedle_acquire::landing::library::LibraryLanding>,
        started: Arc<Notify>,
        release: Arc<Notify>,
        released: Arc<std::sync::atomic::AtomicBool>,
    }

    impl droppedneedle_acquire::landing::ports::LandingLibrary for GatedFingerprintsLanding {
        fn search<'a>(
            &'a self,
            title: &'a str,
            artist: &'a str,
            priority: droppedneedle_providers::RequestPriority,
        ) -> futures_util::future::BoxFuture<
            'a,
            Result<
                Vec<droppedneedle_library::identify::sources::ReleaseHit>,
                droppedneedle_library::identify::sources::SourceError,
            >,
        > {
            self.inner.search(title, artist, priority)
        }

        fn release<'a>(
            &'a self,
            mbid: &'a str,
            priority: droppedneedle_providers::RequestPriority,
        ) -> futures_util::future::BoxFuture<
            'a,
            Result<
                Option<droppedneedle_library::matching::Release>,
                droppedneedle_library::identify::sources::SourceError,
            >,
        > {
            self.inner.release(mbid, priority)
        }

        fn canonical_recording<'a>(
            &'a self,
            mbid: &'a str,
            priority: droppedneedle_providers::RequestPriority,
        ) -> futures_util::future::BoxFuture<
            'a,
            Result<Option<String>, droppedneedle_library::identify::sources::SourceError>,
        > {
            self.inner.canonical_recording(mbid, priority)
        }

        fn chosen_edition<'a>(
            &'a self,
            release_group_mbid: &'a str,
        ) -> futures_util::future::BoxFuture<
            'a,
            Result<Option<String>, droppedneedle_kernel::db::DbError>,
        > {
            self.inner.chosen_edition(release_group_mbid)
        }

        fn owned<'a>(
            &'a self,
            release_group_mbid: &'a str,
            album: Option<&'a str>,
        ) -> futures_util::future::BoxFuture<'a, droppedneedle_acquire::landing::ports::OwnedTracks>
        {
            self.inner.owned(release_group_mbid, album)
        }

        fn held_tier<'a>(
            &'a self,
            release_group_mbid: &'a str,
            album: Option<&'a str>,
        ) -> futures_util::future::BoxFuture<'a, Option<String>> {
            self.inner.held_tier(release_group_mbid, album)
        }

        fn owned_copies<'a>(
            &'a self,
            release_group_mbid: &'a str,
            album: Option<&'a str>,
            release_mbid: &'a str,
            release_track_mbid: &'a str,
            recording_mbid: &'a str,
        ) -> futures_util::future::BoxFuture<
            'a,
            Result<
                Vec<droppedneedle_acquire::landing::ports::OwnedCopy>,
                droppedneedle_kernel::db::DbError,
            >,
        > {
            self.inner.owned_copies(
                release_group_mbid,
                album,
                release_mbid,
                release_track_mbid,
                recording_mbid,
            )
        }

        fn version_row<'a>(
            &'a self,
            track_id: &'a str,
            planned: &'a droppedneedle_acquire::downloads::plan::PlannedAlbum,
            release: &'a droppedneedle_library::matching::Release,
        ) -> futures_util::future::BoxFuture<
            'a,
            Result<
                Option<droppedneedle_acquire::landing::ports::VersionRow>,
                droppedneedle_kernel::db::DbError,
            >,
        > {
            self.inner.version_row(track_id, planned, release)
        }

        fn fingerprints(
            &self,
            _files: Vec<(String, std::path::PathBuf)>,
            _priority: droppedneedle_providers::RequestPriority,
        ) -> futures_util::future::BoxFuture<'_, droppedneedle_library::identify::sources::HeardFiles>
        {
            let started = Arc::clone(&self.started);
            let release = Arc::clone(&self.release);
            let released = Arc::clone(&self.released);
            Box::pin(async move {
                started.notify_one();
                while !released.load(std::sync::atomic::Ordering::Acquire) {
                    let notified = release.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    if released.load(std::sync::atomic::Ordering::Acquire) {
                        break;
                    }
                    notified.await;
                }
                Ok(std::collections::HashMap::new())
            })
        }

        fn library_dirs(&self) -> Vec<std::path::PathBuf> {
            self.inner.library_dirs()
        }

        fn import(
            &self,
            request: droppedneedle_acquire::landing::ports::ImportRequest,
        ) -> futures_util::future::BoxFuture<
            '_,
            Result<
                droppedneedle_acquire::landing::ports::ImportReceipt,
                droppedneedle_acquire::landing::ports::ImportFailure,
            >,
        > {
            self.inner.import(request)
        }

        fn publish_settled<'a>(
            &'a self,
            task_id: &'a str,
        ) -> futures_util::future::BoxFuture<'a, Result<bool, String>> {
            self.inner.publish_settled(task_id)
        }

        fn placed_sources<'a>(
            &'a self,
            staging: &'a str,
        ) -> futures_util::future::BoxFuture<
            'a,
            Result<
                Option<std::collections::HashSet<String>>,
                droppedneedle_acquire::landing::ports::JournalReadError,
            >,
        > {
            self.inner.placed_sources(staging)
        }
    }

    let held_dir = scratch_dir("held-drain");
    let held_db = AcquireDb::scratch().expect("held scratch db");
    held_db
        .add_user("u1", "brief", "admin")
        .await
        .expect("held user");
    let held_platform = crate::common::TestPlatform::on(held_db.db(), &held_dir)
        .build()
        .await;
    let (held_library, _) = crate::common::library::library_at(&held_platform);
    let held_started = Arc::new(Notify::new());
    let held_release = Arc::new(Notify::new());
    let held_released = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let gated_landing: Arc<dyn droppedneedle_acquire::landing::ports::LandingLibrary> =
        Arc::new(GatedFingerprintsLanding {
            inner: Arc::new(
                droppedneedle_acquire::landing::library::LibraryLanding::new(
                    &held_library,
                    held_library.imports.releases.clone(),
                ),
            ),
            started: Arc::clone(&held_started),
            release: Arc::clone(&held_release),
            released: Arc::clone(&held_released),
        });
    let acquire = crate::common::bundles::acquire_on(&held_platform, &held_library, gated_landing);
    std::fs::create_dir_all(&acquire.held.folders().held).expect("held folder");
    std::fs::write(
        acquire.held.folders().held.join("recheck-track.flac"),
        b"held-recheck-audio",
    )
    .expect("write held file");
    let entry_id: i64 = held_db
        .write("test.seed_held_drain", |tx| {
            use droppedneedle_acquire::held::store::{
                EntryOrigin, GroupKey, HeldRoot, HeldRows, NewEntry, NewFile,
            };
            let entry = NewEntry {
                user_id: Some("u1".to_owned()),
                origin: EntryOrigin::Download,
                key: GroupKey::Task("t-held-drain".to_owned()),
                release_group_mbid: None,
                recording_mbid: None,
                drop_item_id: None,
                artist_name: Some("Artist".to_owned()),
                album_title: Some("Album".to_owned()),
            };
            let file = NewFile::new(
                HeldRoot::Held,
                "recheck-track.flac",
                droppedneedle_acquire::reason::Reason::FingerprintMismatch,
                "soulseek",
            );
            let (id, _) = HeldRows::new(tx).hold(&entry, &[file], 1_000_000)?;
            Ok(id)
        })
        .await
        .expect("seed held entry");

    let supervisor = droppedneedle_kernel::jobs::Supervisor::new(
        held_platform.clock.clone(),
        droppedneedle_kernel::jobs::CancellationToken::new(),
    );
    acquire
        .spawn_loops(&supervisor)
        .expect("spawn acquire loops");

    let held_router = crate::common::auth::with_test_principal(
        droppedneedle_acquire::held::http::routes()
            .with_state(acquire.held.clone())
            .into_router(),
        crate::common::auth::test_principal(
            "u1",
            droppedneedle_auth::users::roles::Role::Admin,
            "s1",
            droppedneedle_auth::users::roles::SessionKind::Standard,
        ),
    );
    use tower::ServiceExt as _;
    let recheck_router = held_router.clone();
    let held_caller = tokio::spawn(async move {
        recheck_router
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri(format!("/api/v3/held/{entry_id}/recheck"))
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(r#"{"file_ids":null}"#))
                    .expect("req"),
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), held_started.notified())
        .await
        .expect("POST /api/v3/held/{id}/recheck enters gated fingerprints inside run_to_end");

    // Simulate HTTP client disconnect while the detached run_to_end task still
    // owns its HeldActionGuard.
    held_caller.abort();
    let _ = held_caller.await;

    let shutdown = supervisor.shutdown(Duration::from_secs(5));
    tokio::pin!(shutdown);
    let mut saw_503 = false;
    for _ in 0..64 {
        assert!(
            shutdown.as_mut().now_or_never().is_none(),
            "supervisor shutdown must wait while detached run_to_end held action is in flight"
        );
        let probe = held_router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri(format!("/api/v3/held/{entry_id}/discard"))
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(r#"{"file_ids":null}"#))
                    .expect("req"),
            )
            .await
            .expect("resp");
        if probe.status() == axum::http::StatusCode::SERVICE_UNAVAILABLE {
            saw_503 = true;
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(
        saw_503,
        "HELD_ACTIONS_JOB must close held actions with 503 during shutdown"
    );
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    assert!(
        shutdown.as_mut().now_or_never().is_none(),
        "supervisor shutdown must stay pending after close_actions while run_to_end guard is alive"
    );

    held_released.store(true, std::sync::atomic::Ordering::Release);
    held_release.notify_waiters();
    tokio::time::timeout(Duration::from_secs(5), &mut shutdown)
        .await
        .expect("supervisor shutdown finishes once detached run_to_end held action completes");

    let entry = held_db
        .db()
        .read("test.check_held_state", move |conn| {
            Ok::<_, droppedneedle_kernel::db::DbError>(
                droppedneedle_acquire::held::store::HeldRows::new(conn).entry(entry_id)?,
            )
        })
        .await
        .expect("read held entry state")
        .expect("held entry still exists");
    assert_eq!(
        entry.state,
        droppedneedle_acquire::held::store::EntryState::Held,
        "detached run_to_end held action must release entry back to held before shutdown returns"
    );
}

/// Deleting a quarantine entry or clearing quarantine must also clear matching
/// `download_import_decisions` rejection rows so `album_rejected_copies` and
/// `album_wrong_album_copies` allow retrying the copy, while never deleting
/// `download_tasks` rows or unrelated album decisions.
#[test]
fn quarantine_delete_clears_rejected_copy_decision() {
    use downloads::landing_rows::{ImportDecisionRow, ImportOutcome};
    use downloads::source_tag::SourceTag;
    use downloads::sources::SourceHandle;

    let dir = scratch_dir("quarantine-clears-decision");
    let conn = scratch_store(&dir);
    let store = DownloadStore::new(&conn);
    let now = 1_700_000_000.0;
    let ttl = 7.0 * 24.0 * 3600.0;

    // Seed three album tasks: target rg-q1, unrelated rg-keep, and uppercase RG-UPPER.
    store
        .insert_task(
            &NewTask {
                release_group_mbid: "rg-q1".to_owned(),
                ..new_task("t-q1")
            },
            now,
        )
        .unwrap();
    store
        .insert_task(
            &NewTask {
                release_group_mbid: "rg-keep".to_owned(),
                ..new_task("t-keep")
            },
            now,
        )
        .unwrap();
    store
        .insert_task(
            &NewTask {
                release_group_mbid: "RG-UPPER".to_owned(),
                ..new_task("t-upper")
            },
            now,
        )
        .unwrap();

    let mut slsk_handle = SourceHandle::new(SourceTag::Soulseek);
    slsk_handle.username = "PeerOne".to_owned();
    slsk_handle.filenames = vec![r"music\Album\01.flac".to_owned()];

    let mut usenet_handle = SourceHandle::new(SourceTag::Usenet);
    usenet_handle.release_identity = "usenet-rel-1".to_owned();

    let mut keep_handle = SourceHandle::new(SourceTag::Usenet);
    keep_handle.release_identity = "usenet-keep".to_owned();

    let mut upper_handle = SourceHandle::new(SourceTag::Usenet);
    upper_handle.release_identity = "usenet-upper".to_owned();

    let slsk_json = serde_json::to_string(&slsk_handle).unwrap();
    let usenet_json = serde_json::to_string(&usenet_handle).unwrap();
    let keep_json = serde_json::to_string(&keep_handle).unwrap();
    let upper_json = serde_json::to_string(&upper_handle).unwrap();

    store
        .insert_attempt(
            "a-slsk-wt",
            "t-q1",
            "soulseek",
            0,
            "job-slsk-wt",
            &slsk_json,
            AttemptState::Complete,
            now,
        )
        .unwrap();
    store
        .record_import_decision(&ImportDecisionRow {
            task_id: "t-q1".to_owned(),
            attempt_id: Some("a-slsk-wt".to_owned()),
            outcome: ImportOutcome::Rejected,
            reason_code: Some(Reason::WrongTrack),
            detail: Some("wrong track".to_owned()),
            files_total: 1,
            checks_json: "[]".to_owned(),
            missing_positions: "[]".to_owned(),
            decided_at: now,
            ..ImportDecisionRow::default()
        })
        .unwrap();

    store
        .insert_attempt(
            "a-slsk-wa",
            "t-q1",
            "soulseek",
            1,
            "job-slsk-wa",
            &slsk_json,
            AttemptState::Complete,
            now,
        )
        .unwrap();
    store
        .record_import_decision(&ImportDecisionRow {
            task_id: "t-q1".to_owned(),
            attempt_id: Some("a-slsk-wa".to_owned()),
            outcome: ImportOutcome::Rejected,
            reason_code: Some(Reason::WrongAlbum),
            detail: Some("wrong album".to_owned()),
            files_total: 1,
            checks_json: "[]".to_owned(),
            missing_positions: "[]".to_owned(),
            decided_at: now,
            ..ImportDecisionRow::default()
        })
        .unwrap();

    store
        .insert_attempt(
            "a-usenet",
            "t-q1",
            "usenet",
            2,
            "job-usenet",
            &usenet_json,
            AttemptState::Complete,
            now,
        )
        .unwrap();
    store
        .record_import_decision(&ImportDecisionRow {
            task_id: "t-q1".to_owned(),
            attempt_id: Some("a-usenet".to_owned()),
            outcome: ImportOutcome::Rejected,
            reason_code: Some(Reason::NotAnUpgrade),
            detail: Some("not better".to_owned()),
            files_total: 1,
            checks_json: "[]".to_owned(),
            missing_positions: "[]".to_owned(),
            decided_at: now,
            ..ImportDecisionRow::default()
        })
        .unwrap();

    store
        .insert_attempt(
            "a-keep",
            "t-keep",
            "usenet",
            0,
            "job-keep",
            &keep_json,
            AttemptState::Complete,
            now,
        )
        .unwrap();
    store
        .record_import_decision(&ImportDecisionRow {
            task_id: "t-keep".to_owned(),
            attempt_id: Some("a-keep".to_owned()),
            outcome: ImportOutcome::Rejected,
            reason_code: Some(Reason::WrongTrack),
            detail: Some("keep wrong track".to_owned()),
            files_total: 1,
            checks_json: "[]".to_owned(),
            missing_positions: "[]".to_owned(),
            decided_at: now,
            ..ImportDecisionRow::default()
        })
        .unwrap();

    store
        .insert_attempt(
            "a-upper",
            "t-upper",
            "usenet",
            0,
            "job-upper",
            &upper_json,
            AttemptState::Complete,
            now,
        )
        .unwrap();
    store
        .record_import_decision(&ImportDecisionRow {
            task_id: "t-upper".to_owned(),
            attempt_id: Some("a-upper".to_owned()),
            outcome: ImportOutcome::Rejected,
            reason_code: Some(Reason::WrongTrack),
            detail: Some("upper wrong track".to_owned()),
            files_total: 1,
            checks_json: "[]".to_owned(),
            missing_positions: "[]".to_owned(),
            decided_at: now,
            ..ImportDecisionRow::default()
        })
        .unwrap();

    // Record quarantine rows matching each rejected copy, passing a raw legacy
    // 0x1F / backslash / mixed-case Soulseek identity directly so the
    // canonicalization path is exercised end-to-end.
    let raw_legacy_slsk = "PeerOne\u{1f}music\\Album\\01.flac";
    let slsk_identity = canonical_soulseek_identity(r"PeerOne/music\Album\01.flac");
    store
        .record_quarantine(
            "soulseek",
            raw_legacy_slsk,
            QuarantineReason::VerifyFailed.as_str(),
            None,
            Some("rg-q1"),
            now,
            ttl,
        )
        .unwrap();
    store
        .record_quarantine(
            "usenet",
            "usenet-rel-1",
            QuarantineReason::VerifyFailed.as_str(),
            None,
            Some("rg-q1"),
            now,
            ttl,
        )
        .unwrap();
    store
        .record_quarantine(
            "usenet",
            "usenet-keep",
            QuarantineReason::VerifyFailed.as_str(),
            None,
            Some("rg-keep"),
            now,
            ttl,
        )
        .unwrap();
    // Quarantine stores lowercase release_group_mbid while download_tasks holds
    // uppercase RG-UPPER.
    store
        .record_quarantine(
            "usenet",
            "usenet-upper",
            QuarantineReason::VerifyFailed.as_str(),
            None,
            Some("rg-upper"),
            now,
            ttl,
        )
        .unwrap();

    let slsk_q_id: i64 = conn
        .query_row(
            "SELECT id FROM download_quarantine WHERE source = 'soulseek' AND release_group_mbid = 'rg-q1'",
            [],
            |row| row.get(0),
        )
        .unwrap();

    // Deleting the Soulseek quarantine entry clears its rejected decisions on rg-q1.
    assert!(store.delete_quarantine(slsk_q_id).unwrap());
    let after_del = store.album_rejected_copies("rg-q1", true).unwrap();
    assert!(
        after_del
            .reason("soulseek", std::slice::from_ref(&slsk_identity))
            .is_none(),
        "deleting quarantine must clear matching wrong_track rejection decision"
    );
    assert!(
        store.album_wrong_album_copies("rg-q1").unwrap().is_empty(),
        "deleting quarantine must clear matching wrong_album rejection decision"
    );
    // Unrelated copies stay rejected; download_tasks rows are never deleted.
    assert_eq!(
        after_del.reason("usenet", &["usenet-rel-1".to_owned()]),
        Some(Reason::NotAnUpgrade),
        "other source on same album stays intact"
    );
    assert_eq!(
        store
            .album_rejected_copies("rg-keep", true)
            .unwrap()
            .reason("usenet", &["usenet-keep".to_owned()]),
        Some(Reason::WrongTrack),
        "unrelated album stays intact"
    );
    assert!(store.get_task("t-q1").unwrap().is_some());

    // Clearing all quarantine clears the remaining matching rejected decisions,
    // including uppercase release_group_mbid tasks matched by lowercase quarantine.
    let cleared = store.clear_quarantine().unwrap();
    assert_eq!(cleared, 3);
    assert!(
        store
            .album_rejected_copies("rg-q1", true)
            .unwrap()
            .reason("usenet", &["usenet-rel-1".to_owned()])
            .is_none(),
        "clear_quarantine must clear matching not_an_upgrade decision"
    );
    assert!(
        store
            .album_rejected_copies("rg-keep", true)
            .unwrap()
            .reason("usenet", &["usenet-keep".to_owned()])
            .is_none(),
        "clear_quarantine must clear remaining album decisions"
    );
    assert!(
        store
            .album_rejected_copies("RG-UPPER", true)
            .unwrap()
            .reason("usenet", &["usenet-upper".to_owned()])
            .is_none(),
        "clear_quarantine must clear rejected decision on uppercase release_group_mbid task"
    );
    // download_tasks rows must NEVER be deleted.
    assert!(store.get_task("t-q1").unwrap().is_some());
    assert!(store.get_task("t-keep").unwrap().is_some());
    assert!(store.get_task("t-upper").unwrap().is_some());

    // Verify EXPLAIN QUERY PLAN for the rejected-decision lookup and delete
    // under realistic table skew (thousands of track tasks with empty
    // release_group_mbid plus album tasks and import decisions), both with
    // and without sqlite_stat1.
    let eqp = |conn: &Connection, sql: &str| -> Vec<String> {
        conn.prepare(sql)
            .unwrap()
            .query_map([], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    let check_plans = |conn: &Connection, label: &str| {
        let select_plan = eqp(
            conn,
            "EXPLAIN QUERY PLAN \
             SELECT d.id, a.handle_json \
             FROM download_tasks t \
             CROSS JOIN download_import_decisions d ON d.task_id = t.id \
             CROSS JOIN download_attempts a ON a.id = d.attempt_id \
             WHERE t.release_group_mbid IN ('rg-q1', 'rg-q1', 'RG-Q1') \
               AND d.outcome = 'rejected' \
               AND d.reason_code IN ('wrong_track', 'not_an_upgrade', 'wrong_album') \
               AND a.handle_json != ''",
        );
        assert!(
            select_plan.iter().all(|line| !line.starts_with("SCAN ")),
            "rejected-decision select must have zero table scans ({label}): {select_plan:?}"
        );
        assert!(
            select_plan
                .iter()
                .any(|line| line.contains("SEARCH t USING INDEX idx_download_tasks_rgmbid")),
            "expected idx_download_tasks_rgmbid on t ({label}): {select_plan:?}"
        );
        assert!(
            select_plan.iter().any(
                |line| line.contains("SEARCH d USING INDEX idx_download_import_decisions_task")
            ),
            "expected idx_download_import_decisions_task on d ({label}): {select_plan:?}"
        );
        assert!(
            select_plan
                .iter()
                .any(|line| line
                    .contains("SEARCH a USING INDEX sqlite_autoindex_download_attempts_1")),
            "expected PK index search on a ({label}): {select_plan:?}"
        );
        let delete_plan = eqp(
            conn,
            "EXPLAIN QUERY PLAN DELETE FROM download_import_decisions WHERE id = 1",
        );
        assert!(
            delete_plan.iter().all(|line| !line.starts_with("SCAN ")),
            "rejected-decision delete must use PK ({label}): {delete_plan:?}"
        );
    };
    conn.execute_batch("BEGIN;").unwrap();
    for i in 0..2_000 {
        store
            .insert_task(
                &NewTask {
                    id: format!("t-track-{i}"),
                    release_group_mbid: String::new(),
                    ..new_task("t-track")
                },
                now,
            )
            .unwrap();
    }
    conn.execute(
        "UPDATE download_tasks SET download_type = 'track' WHERE id LIKE 't-track-%'",
        [],
    )
    .unwrap();
    for i in 0..64 {
        let task_id = format!("t-pad-{i}");
        store
            .insert_task(
                &NewTask {
                    id: task_id.clone(),
                    release_group_mbid: format!("rg-pad-{i}"),
                    ..new_task("t-pad")
                },
                now,
            )
            .unwrap();
        for j in 0..3 {
            let attempt_id = format!("a-pad-{i}-{j}");
            store
                .insert_attempt(
                    &attempt_id,
                    &task_id,
                    "usenet",
                    j,
                    &format!("job-pad-{i}-{j}"),
                    &usenet_json,
                    AttemptState::Complete,
                    now,
                )
                .unwrap();
            store
                .record_import_decision(&ImportDecisionRow {
                    task_id: task_id.clone(),
                    attempt_id: Some(attempt_id),
                    outcome: ImportOutcome::Rejected,
                    reason_code: Some(Reason::WrongTrack),
                    detail: Some("skew pad".to_owned()),
                    files_total: 1,
                    checks_json: "[]".to_owned(),
                    missing_positions: "[]".to_owned(),
                    decided_at: now,
                    ..ImportDecisionRow::default()
                })
                .unwrap();
        }
    }
    conn.execute_batch("COMMIT; ANALYZE;").unwrap();
    check_plans(&conn, "with sqlite_stat1");
    conn.execute_batch("DELETE FROM sqlite_stat1; ANALYZE sqlite_schema;")
        .unwrap();
    check_plans(&conn, "without sqlite_stat1");
}

#[tokio::test]
async fn download_task_response_omits_final_path() {
    use crate::common::acquire::{FixedAlbums, worker_over};
    use crate::common::auth::{test_principal, with_test_principal};
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use droppedneedle_acquire::test_support::{downloads_router, scratch_settings};
    use droppedneedle_auth::Role;
    use droppedneedle_auth::session::store::SessionKind;
    use tower::ServiceExt as _;

    let db = AcquireDb::scratch().unwrap();
    db.add_user("u-ada", "Ada", "user").await.unwrap();
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    journal
        .run("test.seed_final_path", |store| {
            store.insert_task(
                &NewTask {
                    id: "t-v2-migrated".to_owned(),
                    user_id: "u-ada".to_owned(),
                    artist_name: "Artist".to_owned(),
                    album_title: "Album".to_owned(),
                    release_group_mbid: "rg-v2".to_owned(),
                    origin: "user".to_owned(),
                    retry_count: 0,
                },
                1000.0,
            )?;
            Ok(())
        })
        .await
        .unwrap();
    db.db()
        .write(
            droppedneedle_kernel::db::Lane::Foreground,
            "test.set_final_path",
            |tx| {
                tx.execute(
                    "UPDATE download_tasks SET final_path = '/srv/secret/v2/artist/album/01.flac' \
                     WHERE id = 't-v2-migrated'",
                    [],
                )?;
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            },
        )
        .await
        .unwrap();

    let dir = db.path().parent().unwrap();
    let settings = scratch_settings(&dir.join("settings")).unwrap();
    let (worker, _) = worker_over(
        &db,
        journal,
        &settings,
        dir.join("slskd"),
        Arc::new(FixedAlbums::default()),
        None,
        droppedneedle_kernel::events::EventHub::new(),
    )
    .await;
    let router = downloads_router(worker).unwrap();
    let principal = test_principal("u-ada", Role::User, "sess-ada", SessionKind::Standard);
    let response = with_test_principal(router, principal)
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v3/downloads/tasks")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(
        !text.contains("/srv/secret/v2"),
        "GET /api/v3/downloads/tasks leaked final_path: {text}"
    );
    let body: serde_json::Value = serde_json::from_str(&text).unwrap();
    let item = body["items"][0].as_object().unwrap();
    assert!(
        !item.contains_key("final_path"),
        "DownloadTaskResponse must omit final_path: {body}"
    );
}

/// A scratch acquisition bundle over a real library for Audio Health routes.
struct HealthRig {
    acquire: droppedneedle_acquire::AcquireSetup,
    _platform: droppedneedle_kernel::platform::Platform,
    _scratch: AcquireDb,
    _fixed: Option<crate::common::acquire::FixedPlugin>,
}

async fn health_rig(with_source: bool) -> HealthRig {
    let scratch = AcquireDb::scratch().expect("scratch db");
    scratch
        .add_user("u-ada", "Ada", "admin")
        .await
        .expect("user");
    let dir = scratch.path().parent().expect("scratch dir").to_path_buf();
    let platform = crate::common::TestPlatform::on(scratch.db(), &dir)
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
    let landing = Arc::new(
        droppedneedle_acquire::landing::library::LibraryLanding::new(
            &library,
            crate::common::library::every_priority(Arc::new(
                crate::common::library::LookupOnlyReleases(Vec::new()),
            )),
        ),
    );
    let (acquire, fixed) = if with_source {
        let (acquire, fixed) =
            crate::common::bundles::acquire_serving(&platform, &library, landing);
        (acquire, Some(fixed))
    } else {
        (
            crate::common::bundles::acquire_on(&platform, &library, landing),
            None,
        )
    };
    HealthRig {
        acquire,
        _platform: platform,
        _scratch: scratch,
        _fixed: fixed,
    }
}

fn health_plan_json(album_id: &str, release: &str, track_id: &str) -> String {
    serde_json::json!({
        "release_mbid": release,
        "album_wanted": [{"disc": 1, "track": 1}],
        "planned_album": {
            "album_id": album_id,
            "release_mbid": release,
            "replace": [],
        },
        "health_replace": {
            "targets": [{
                "local_track_id": track_id,
                "disc": 1,
                "track": 1,
            }],
        },
    })
    .to_string()
}

async fn seed_health_library(rig: &HealthRig) {
    rig.acquire
        .db
        .write("test.seed_health", |tx| {
            tx.execute_batch(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
                 VALUES ('ar1', 'Artist', 'artist', 'group', 1, 1); \
                 INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id, album_artist_name, album_artist_name_folded, grouping_source, created_at, updated_at) VALUES \
                   ('al1', 'r1', 'k1', 'Album One', 'album one', 'ar1', 'Artist', 'artist', 'automatic', 1, 1), \
                   ('al_unmatched', 'r1', 'k2', 'Unmatched', 'unmatched', 'ar1', 'Artist', 'artist', 'automatic', 1, 1), \
                   ('al_custom', 'r1', 'k3', 'Custom', 'custom', 'ar1', 'Artist', 'artist', 'automatic', 1, 1), \
                   ('al_unfitted', 'r1', 'k4', 'Unfitted', 'unfitted', 'ar1', 'Artist', 'artist', 'automatic', 1, 1), \
                   ('al_unplaced', 'r1', 'k5', 'Unplaced', 'unplaced', 'ar1', 'Artist', 'artist', 'automatic', 1, 1), \
                   ('al_active', 'r1', 'k6', 'Active Album', 'active album', 'ar1', 'Artist', 'artist', 'automatic', 1, 1), \
                   ('al_rec', 'r1', 'k7', 'Active Track', 'active track', 'ar1', 'Artist', 'artist', 'automatic', 1, 1), \
                   ('al_review', 'r1', 'k8', 'Review', 'review', 'ar1', 'Artist', 'artist', 'automatic', 1, 1), \
                   ('al_download', 'r1', 'k9', 'Download', 'download', 'ar1', 'Artist', 'artist', 'automatic', 1, 1), \
                   ('al_import', 'r1', 'k10', 'Import', 'import', 'ar1', 'Artist', 'artist', 'automatic', 1, 1), \
                   ('al_succ', 'r1', 'k11', 'Successor', 'successor', 'ar1', 'Artist', 'artist', 'automatic', 1, 1); \
                 INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title, album_title_folded, file_format, ingest_source, imported_at, membership_source, disc_number, track_number) VALUES \
                   ('t1', 'al1', 'r1', '/m/1.flac', '1.flac', 'h1', 1000, 1, 'rev1', 'One', 'one', 'Album One', 'album one', 'flac', 'scan', 1, 'automatic', 1, 1), \
                   ('t2', 'al1', 'r1', '/m/2.flac', '2.flac', 'h2', 1000, 1, 'rev2', 'Two', 'two', 'Album One', 'album one', 'flac', 'scan', 1, 'automatic', 1, 2), \
                   ('t_no_identity', 'al1', 'r1', '/m/no.flac', 'no.flac', 'h13', 1000, 1, 'rev13', 'No Identity', 'no identity', 'Album One', 'album one', 'flac', 'scan', 1, 'automatic', 1, 1), \
                   ('t_unmatched', 'al_unmatched', 'r1', '/m/u.flac', 'u.flac', 'h3', 1000, 1, 'rev3', 'Unmatched', 'unmatched', 'Unmatched', 'unmatched', 'flac', 'scan', 1, 'automatic', 1, 1), \
                   ('t_custom', 'al_custom', 'r1', '/m/c.flac', 'c.flac', 'h4', 1000, 1, 'rev4', 'Custom', 'custom', 'Custom', 'custom', 'flac', 'scan', 1, 'automatic', 1, 1), \
                   ('t_unfitted', 'al_unfitted', 'r1', '/m/f.flac', 'f.flac', 'h5', 1000, 1, 'rev5', 'Unfitted', 'unfitted', 'Unfitted', 'unfitted', 'flac', 'scan', 1, 'automatic', 1, 1), \
                   ('t_unplaced', 'al_unplaced', 'r1', '/m/p.flac', 'p.flac', 'h6', 1000, 1, 'rev6', 'Unplaced', 'unplaced', 'Unplaced', 'unplaced', 'flac', 'scan', 1, 'automatic', 0, 0), \
                   ('t_active', 'al_active', 'r1', '/m/a.flac', 'a.flac', 'h7', 1000, 1, 'rev7', 'Active', 'active', 'Active Album', 'active album', 'flac', 'scan', 1, 'automatic', 1, 1), \
                   ('t_rec_active', 'al_rec', 'r1', '/m/r.flac', 'r.flac', 'h8', 1000, 1, 'rev8', 'Recording', 'recording', 'Active Track', 'active track', 'flac', 'scan', 1, 'automatic', 1, 1), \
                   ('t_review', 'al_review', 'r1', '/m/v.flac', 'v.flac', 'h9', 1000, 1, 'rev9', 'Review', 'review', 'Review', 'review', 'flac', 'scan', 1, 'automatic', 1, 1), \
                   ('t_download', 'al_download', 'r1', '/m/d.flac', 'd.flac', 'h10', 1000, 1, 'rev10', 'Download', 'download', 'Download', 'download', 'flac', 'scan', 1, 'automatic', 1, 1), \
                   ('t_import', 'al_import', 'r1', '/m/i.flac', 'i.flac', 'h11', 1000, 1, 'rev11', 'Import', 'import', 'Import', 'import', 'flac', 'scan', 1, 'automatic', 1, 1), \
                   ('t_succ', 'al_succ', 'r1', '/m/s.flac', 's.flac', 'h12', 1000, 1, 'rev12', 'Successor', 'successor', 'Successor', 'successor', 'flac', 'scan', 1, 'automatic', 1, 1); \
                 INSERT INTO local_album_external_identities (local_album_id, provider, release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
                   ('al1', 'musicbrainz', 'rg-1', 'rel-1', 'manual', 1), \
                   ('al_custom', 'musicbrainz', 'rg-custom', 'rel-custom', 'manual', 1), \
                   ('al_unfitted', 'musicbrainz', 'rg-unfitted', 'rel-unfitted', 'manual', 1), \
                   ('al_unplaced', 'musicbrainz', 'rg-unplaced', 'rel-unplaced', 'automatic', 1), \
                   ('al_active', 'musicbrainz', 'rg-active', 'rel-active', 'manual', 1), \
                   ('al_rec', 'musicbrainz', 'rg-rec', 'rel-rec', 'manual', 1), \
                   ('al_review', 'musicbrainz', 'rg-review', 'rel-review', 'manual', 1), \
                   ('al_download', 'musicbrainz', 'rg-download', 'rel-download', 'manual', 1), \
                   ('al_import', 'musicbrainz', 'rg-import', 'rel-import', 'manual', 1), \
                   ('al_succ', 'musicbrainz', 'rg-succ', 'rel-succ', 'manual', 1); \
                 INSERT INTO library_album_match_state (local_album_id, state, reason_code, updated_at) VALUES \
                   ('al_unfitted', 'unmatched', 'CHOSEN_EDITION_FITS_NO_FILE', 1); \
                 INSERT INTO library_custom_edition_manifests (id, local_album_id, version, release_group_mbid, album_title, album_artist_name, source_album_revision, input_revision, content_hash, sealed_by_user_id, sealed_at) VALUES \
                   ('man1', 'al_custom', 1, 'rg-custom', 'Custom', 'Artist', 1, 'in', 'hash', 'u-ada', 1); \
                 INSERT INTO library_custom_edition_active (local_album_id, manifest_id, activated_at) VALUES ('al_custom', 'man1', 1); \
                 INSERT INTO local_track_external_identities (local_track_id, provider, recording_mbid, release_mbid, release_track_mbid, medium_position, release_track_position, decision_source, selected_at) VALUES \
                   ('t1', 'musicbrainz', 'rec-1', 'rel-1', 'rt-1', 1, 1, 'manual', 1), \
                   ('t2', 'musicbrainz', 'rec-2', 'rel-1', 'rt-2', 1, 2, 'manual', 1), \
                   ('t_unmatched', 'musicbrainz', 'rec-u', NULL, NULL, NULL, NULL, 'automatic', 1), \
                   ('t_custom', 'musicbrainz', 'rec-c', 'rel-custom', 'rt-c', 1, 1, 'manual', 1), \
                   ('t_unfitted', 'musicbrainz', 'rec-f', 'rel-unfitted', 'rt-f', 1, 1, 'manual', 1), \
                   ('t_active', 'musicbrainz', 'rec-active', 'rel-active', 'rt-active', 1, 1, 'manual', 1), \
                   ('t_rec_active', 'musicbrainz', 'rec-active', 'rel-rec', 'rt-rec', 1, 1, 'manual', 1), \
                   ('t_review', 'musicbrainz', 'rec-review', 'rel-review', 'rt-review', 1, 1, 'manual', 1), \
                   ('t_download', 'musicbrainz', 'rec-download', 'rel-download', 'rt-download', 1, 1, 'manual', 1), \
                   ('t_import', 'musicbrainz', 'rec-import', 'rel-import', 'rt-import', 1, 1, 'manual', 1), \
                   ('t_succ', 'musicbrainz', 'rec-succ', 'rel-succ', 'rt-succ', 1, 1, 'manual', 1);",
            )?;
            let insert_task = |id: &str,
                               download_type: &str,
                               group: &str,
                               recording: Option<&str>,
                               status: &str,
                               plan: &str,
                               job: Option<&str>,
                               candidate: Option<i64>| {
                tx.execute(
                    "INSERT INTO download_tasks (id, user_id, download_type, release_group_mbid, \
                     recording_mbid, artist_name, album_title, status, origin, created_at, \
                     updated_at, plan_json, search_job_id, candidate_index) \
                     VALUES (?1, 'u-ada', ?2, ?3, ?4, 'Artist', 'Album', ?5, 'edition', 1, 1, \
                     ?6, ?7, ?8)",
                    rusqlite::params![id, download_type, group, recording, status, plan, job, candidate],
                )?;
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            };
            insert_task("t-active-album", "album", "rg-active", None, "queued", "{}", None, None)?;
            insert_task("t-active-track", "track", "", Some("rec-active"), "queued", "{}", None, None)?;
            insert_task(
                "t-stage-review",
                "album",
                "rg-review",
                None,
                "queued",
                &health_plan_json("al_review", "rel-review", "t_review"),
                Some("job-1"),
                None,
            )?;
            insert_task(
                "t-stage-download",
                "album",
                "rg-download",
                None,
                "downloading",
                &health_plan_json("al_download", "rel-download", "t_download"),
                None,
                None,
            )?;
            insert_task(
                "t-stage-import",
                "album",
                "rg-import",
                None,
                "processing",
                &health_plan_json("al_import", "rel-import", "t_import"),
                None,
                None,
            )?;
            Ok(())
        })
        .await
        .expect("seed health library");
}

async fn health_call(
    rig: &HealthRig,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
) -> (axum::http::StatusCode, serde_json::Value) {
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt as _;
    let router = droppedneedle_acquire::downloads::health_replace_routes()
        .with_state(rig.acquire.health_replace_service())
        .into_router();
    let principal = crate::common::auth::test_principal(
        "u-ada",
        droppedneedle_auth::Role::Admin,
        "sess-health",
        droppedneedle_auth::session::store::SessionKind::Standard,
    );
    let mut builder = Request::builder().method(method).uri(uri);
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    let request = builder
        .body(body.map_or_else(Body::empty, |value| Body::from(value.to_string())))
        .expect("request builds");
    let response = crate::common::auth::with_test_principal(router, principal)
        .oneshot(request)
        .await
        .expect("router answers");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("body reads");
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json)
}

/// Targeted Audio Health replacement: dispatch dedupe, album grouping,
/// surgical cancel, successor carry-over and pin-drop clearing.
#[tokio::test]
async fn audio_health_replace_dispatch_dedupe_grouping_and_surgical_cancel() {
    use axum::http::StatusCode;
    use droppedneedle_acquire::downloads::TaskPlan;

    let rig = health_rig(true).await;
    seed_health_library(&rig).await;

    let (status, overlay) = health_call(
        &rig,
        "GET",
        "/api/v3/library/management/audio-health/replacements",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{overlay}");
    assert_eq!(overlay["download_source_available"], true);
    assert_eq!(
        overlay["by_album"]["al_active"]["task_id"],
        "t-active-album"
    );
    assert_eq!(overlay["by_album"]["al_active"]["is_health_replace"], false);
    assert_eq!(overlay["by_track"]["t_review"]["stage"], "awaiting_review");
    assert_eq!(overlay["by_track"]["t_review"]["grouped_track_count"], 1);
    assert_eq!(overlay["by_track"]["t_review"]["is_health_replace"], true);
    assert_eq!(overlay["by_track"]["t_download"]["stage"], "downloading");
    assert_eq!(overlay["by_track"]["t_import"]["stage"], "importing");

    // Validation: 0 and >100 unique ids are 400, 100 is accepted.
    let (status, body) = health_call(
        &rig,
        "POST",
        "/api/v3/library/management/audio-health/replace",
        Some(serde_json::json!({"track_ids": []})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let exactly_max: Vec<String> = (0..100).map(|index| format!("missing-{index}")).collect();
    let (status, body) = health_call(
        &rig,
        "POST",
        "/api/v3/library/management/audio-health/replace",
        Some(serde_json::json!({"track_ids": exactly_max})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["skipped"]["not_found"], 100);
    let too_many: Vec<String> = (0..101).map(|index| format!("x-{index}")).collect();
    let (status, body) = health_call(
        &rig,
        "POST",
        "/api/v3/library/management/audio-health/replace",
        Some(serde_json::json!({"track_ids": too_many})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // Replaceability blocks and unknown ids are counted, not started.
    let (status, body) = health_call(
        &rig,
        "POST",
        "/api/v3/library/management/audio-health/replace",
        Some(serde_json::json!({
            "track_ids": ["t_unmatched", "t_custom", "t_unfitted", "t_unplaced", "t_no_identity", "missing"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["skipped"]["unmatched_album"], 1);
    assert_eq!(body["skipped"]["missing_edition"], 1);
    assert_eq!(body["skipped"]["unplaced_track"], 3);
    assert_eq!(body["skipped"]["not_found"], 1);
    assert_eq!(body["started"], serde_json::json!([]));

    // Already-active album and track tasks dedupe by group and recording.
    let (status, body) = health_call(
        &rig,
        "POST",
        "/api/v3/library/management/audio-health/replace",
        Some(serde_json::json!({"track_ids": ["t_active", "t_rec_active"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["skipped"]["already_active"], 2);
    assert_eq!(
        body["active_task_ids_by_track"]["t_active"],
        "t-active-album"
    );
    assert_eq!(
        body["active_task_ids_by_track"]["t_rec_active"],
        "t-active-track"
    );
    assert_eq!(body["started"], serde_json::json!([]));

    // Grouped album search with duplicate ids deduped in order.
    let (status, body) = health_call(
        &rig,
        "POST",
        "/api/v3/library/management/audio-health/replace",
        Some(serde_json::json!({"track_ids": ["t1", "t2", "t1"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let started = body["started"].as_array().expect("started");
    assert_eq!(started.len(), 1, "{body}");
    assert_eq!(started[0]["album_id"], "al1");
    assert_eq!(started[0]["track_ids"], serde_json::json!(["t1", "t2"]));
    assert_eq!(started[0]["status"], "queued");
    let task_id = started[0]["task_id"].as_str().expect("task id").to_owned();
    let plan = rig
        .acquire
        .journal
        .read("test.health_plan", {
            let id = task_id.clone();
            move |store| store.task_plan(&id)
        })
        .await
        .expect("plan reads");
    assert!(plan.is_health_replace());
    let health = plan.health_replace.expect("health plan");
    assert_eq!(health.targets.len(), 2);
    assert_eq!(health.targets[0].local_track_id, "t1");
    assert_eq!(health.targets[1].local_track_id, "t2");
    assert_eq!(plan.album_wanted.len(), 2);
    assert_eq!(
        plan.planned_album
            .as_ref()
            .map(|album| album.album_id.as_str()),
        Some("al1")
    );
    let row = rig
        .acquire
        .journal
        .read_task(&task_id)
        .await
        .expect("task read")
        .expect("task exists");
    assert_eq!(row.download_type, "album");
    assert_eq!(row.origin, DispatchOrigin::Edition);
    assert_eq!(row.release_group_mbid, "rg-1");
    assert_eq!(row.status, TaskStatus::Queued);

    // Overlay reflects the grouped task.
    let (status, overlay) = health_call(
        &rig,
        "GET",
        "/api/v3/library/management/audio-health/replacements",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{overlay}");
    assert_eq!(overlay["by_track"]["t1"]["task_id"], task_id);
    assert_eq!(overlay["by_track"]["t1"]["grouped_track_count"], 2);
    assert_eq!(overlay["by_track"]["t1"]["stage"], "queued");

    // Surgical cancel narrows the plan and bumps the activity revision.
    let rev_before: i64 = rig.acquire.db.db().one(
        "SELECT revision FROM download_activity_global_revision WHERE singleton = 1",
        [],
    );
    let (status, body) = health_call(
        &rig,
        "DELETE",
        "/api/v3/library/management/audio-health/replacements/t1",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["action"], "narrowed");
    assert_eq!(body["task_id"], task_id);
    assert_eq!(body["remaining_tracks"], 1);
    let rev_after: i64 = rig.acquire.db.db().one(
        "SELECT revision FROM download_activity_global_revision WHERE singleton = 1",
        [],
    );
    assert!(rev_after > rev_before, "narrowing bumps global revision");
    let plan = rig
        .acquire
        .journal
        .read("test.health_plan_narrow", {
            let id = task_id.clone();
            move |store| store.task_plan(&id)
        })
        .await
        .expect("plan reads");
    let health = plan.health_replace.expect("health plan");
    assert_eq!(health.targets.len(), 1);
    assert_eq!(health.targets[0].local_track_id, "t2");
    assert_eq!(
        plan.album_wanted,
        vec![droppedneedle_acquire::downloads::TrackPosition { disc: 1, track: 2 }]
    );

    // Cancelling the last target cancels the task; a repeat is 404.
    let (status, body) = health_call(
        &rig,
        "DELETE",
        "/api/v3/library/management/audio-health/replacements/t2",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["action"], "cancelled");
    assert_eq!(body["task_id"], task_id);
    assert_eq!(body["remaining_tracks"], 0);
    assert_eq!(
        rig.acquire
            .journal
            .read_task(&task_id)
            .await
            .expect("task read")
            .expect("task exists")
            .status,
        TaskStatus::Cancelled
    );
    let (status, _) = health_call(
        &rig,
        "DELETE",
        "/api/v3/library/management/audio-health/replacements/t2",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Processing replacements refuse cancellation with 409.
    let (status, body) = health_call(
        &rig,
        "DELETE",
        "/api/v3/library/management/audio-health/replacements/t_import",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    // TaskPlan::for_successor carries health_replace; drop_edition_pin clears it.
    let plan_json = health_plan_json("al_succ", "rel-succ", "t_succ");
    let plan: TaskPlan = serde_json::from_str(&plan_json).expect("successor plan");
    rig.acquire
        .journal
        .run("test.seed_successor_source", move |store| {
            store.insert_task(
                &NewTask {
                    id: "t-succ-source".to_owned(),
                    user_id: "u-ada".to_owned(),
                    artist_name: "Artist".to_owned(),
                    album_title: "Album".to_owned(),
                    release_group_mbid: "rg-succ".to_owned(),
                    origin: "edition".to_owned(),
                    retry_count: 0,
                },
                1.0,
            )?;
            store.transition_task("t-succ-source", TaskStatus::Failed, 1.0, None)?;
            store.set_task_plan("t-succ-source", &plan, 1.0)
        })
        .await
        .expect("source task");
    let source = rig
        .acquire
        .journal
        .read_task("t-succ-source")
        .await
        .expect("read source")
        .expect("source exists");
    let keep = NewTask {
        id: "t-succ-keep".to_owned(),
        user_id: "u-ada".to_owned(),
        artist_name: "Artist".to_owned(),
        album_title: "Album".to_owned(),
        release_group_mbid: "rg-succ".to_owned(),
        origin: "retry".to_owned(),
        retry_count: 1,
    };
    let drop = NewTask {
        id: "t-succ-drop".to_owned(),
        ..keep.clone()
    };
    rig.acquire
        .journal
        .run("test.spawn_successors", move |store| {
            store.spawn_successor(&source, &keep, 2.0, false)?;
            store.spawn_successor(&source, &drop, 2.0, true)
        })
        .await
        .expect("successors spawn");
    let keep_plan = rig
        .acquire
        .journal
        .read("test.keep_plan", |store| store.task_plan("t-succ-keep"))
        .await
        .expect("keep plan");
    assert_eq!(
        keep_plan
            .health_replace
            .as_ref()
            .map(|health| health.targets.len()),
        Some(1)
    );
    let drop_plan = rig
        .acquire
        .journal
        .read("test.drop_plan", |store| store.task_plan("t-succ-drop"))
        .await
        .expect("drop plan");
    assert_eq!(drop_plan.health_replace, None);
    assert_eq!(drop_plan.planned_album, None);
    assert!(drop_plan.album_wanted.is_empty());

    // No configured source is 409 with the explicit source message.
    let nosrc = health_rig(false).await;
    seed_health_library(&nosrc).await;
    let (status, body) = health_call(
        &nosrc,
        "POST",
        "/api/v3/library/management/audio-health/replace",
        Some(serde_json::json!({"track_ids": ["t1"]})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("No download source is configured")),
        "{body}"
    );
}
