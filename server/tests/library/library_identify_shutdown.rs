//! The identify drain yields to shutdown promptly.
//!
//! Briefs (small seeded drains, no provider waits):
//!
//! - `identify_tick_drains_all_unless_signalled`: a shutdown already
//!   signalled attempts nothing; with no signal every job drains.
//! - `identify_tick_abandons_drain_after_mid_attempt_shutdown`: a
//!   shutdown landing mid-drain stops after the running attempt; the
//!   rest stay queued and untouched.
//! - `identify_tick_abandons_in_flight_gate_wait_on_shutdown`: a
//!   shutdown landing while an attempt waits yields at once instead
//!   of waiting out the gate.

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use droppedneedle_kernel::jobs::CancellationToken;
use droppedneedle_library::identify::models::{
    IdentifyKind, JobState, LocalAlbumFacts, RecallResult,
};
use droppedneedle_library::identify::providers::{IdentifyProviders, RecallOutcome};
use droppedneedle_library::wiring::LibrarySetup;
use tokio::sync::oneshot;

use crate::common::library::TestSql as _;
use crate::common::library::library_asking;
use crate::common::{ScratchDir, config_store, migrated_db};

/// Empty recall, no side effects: every attempt lands NoCandidate.
struct EmptyRecall;

impl IdentifyProviders for EmptyRecall {
    fn recall_candidates(
        &self,
        _facts: &LocalAlbumFacts,
        _named_group: Option<&str>,
        _priority: droppedneedle_providers::RequestPriority,
    ) -> Pin<Box<dyn Future<Output = RecallOutcome> + Send + '_>> {
        Box::pin(async move {
            RecallOutcome {
                result: RecallResult::default(),
                scored: Default::default(),
            }
        })
    }
}

/// Signals shutdown once, on the first recall: a deterministic
/// SIGTERM landing mid-drain.
struct SignalOnFirstRecall {
    shutdown_tx: CancellationToken,
    signalled: AtomicBool,
}

impl SignalOnFirstRecall {
    fn new(shutdown_tx: CancellationToken) -> Self {
        Self {
            shutdown_tx,
            signalled: AtomicBool::new(false),
        }
    }
}

impl IdentifyProviders for SignalOnFirstRecall {
    fn recall_candidates(
        &self,
        _facts: &LocalAlbumFacts,
        _named_group: Option<&str>,
        _priority: droppedneedle_providers::RequestPriority,
    ) -> Pin<Box<dyn Future<Output = RecallOutcome> + Send + '_>> {
        if !self.signalled.swap(true, Ordering::SeqCst) {
            self.shutdown_tx.cancel();
        }
        Box::pin(async move {
            RecallOutcome {
                result: RecallResult::default(),
                scored: Default::default(),
            }
        })
    }
}

/// Blocks inside recall until dropped: a stuck gate wait. Rendezvous
/// on `entered` before signalling shutdown so the test never races.
struct GateWait {
    entered: std::sync::Mutex<Option<oneshot::Sender<()>>>,
}

impl GateWait {
    fn new(entered: oneshot::Sender<()>) -> Self {
        Self {
            entered: std::sync::Mutex::new(Some(entered)),
        }
    }
}

impl IdentifyProviders for GateWait {
    fn recall_candidates(
        &self,
        _facts: &LocalAlbumFacts,
        _named_group: Option<&str>,
        _priority: droppedneedle_providers::RequestPriority,
    ) -> Pin<Box<dyn Future<Output = RecallOutcome> + Send + '_>> {
        if let Ok(mut slot) = self.entered.lock()
            && let Some(entered) = slot.take()
        {
            let _ = entered.send(());
        }
        Box::pin(async move {
            std::future::pending::<()>().await;
            RecallOutcome::default()
        })
    }
}

/// Library bundle over scripted providers, on its own scratch database.
struct Lib {
    library: LibrarySetup,
    _scratch: ScratchDir,
}

impl Lib {
    async fn open(providers: Arc<dyn IdentifyProviders>) -> Self {
        let scratch = ScratchDir::new("identify-shutdown");
        migrated_db(&scratch.join("app.db"));
        let db = droppedneedle_kernel::db::Db::open_for_tests(&scratch.join("app.db"))
            .expect("database opens");
        let platform = crate::common::TestPlatform::on(&db, &scratch)
            .settings(config_store(&scratch))
            .build()
            .await;
        let library = library_asking(&platform, providers);
        Self {
            library,
            _scratch: scratch,
        }
    }
}

/// Seed `count` catalog albums, each with one due job.
fn seed_jobs(library: &LibrarySetup, count: usize) {
    library
        .scan_store
        .db()
        .run_sql(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
             updated_at) VALUES ('artist', 'Artist', 'artist', 'unknown', 0, 0);",
        )
        .expect("artist seeds");
    for n in 0..count {
        let album = format!("album-{n}");
        library
            .scan_store
            .db()
            .run_sql(&format!(
                "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                 album_artist_id, grouping_source, created_at, updated_at) \
                 VALUES ('{album}', 'r', '{album}', 'Album {n}', 'album {n}', 'artist', \
                 'automatic', 0, 0); \
                 INSERT INTO local_tracks (id, local_album_id, root_id, file_path, \
                 relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, \
                 tag_revision, title, title_folded, artist_name, album_title, \
                 album_title_folded, disc_number, track_number, duration_seconds, \
                 duration_measured, file_format, ingest_source, imported_at, \
                 membership_source) \
                 VALUES ('track-{n}', '{album}', 'r', '/music/{album}/01.flac', \
                 '{album}/01.flac', 'hash-{n}', 1, 1, 'stat-1', 'tag-1', 'Track {n}', \
                 'track {n}', 'Artist', 'Album {n}', 'album {n}', 1, 1, 200.0, 1, 'flac', \
                 'scan', 0, 'automatic');"
            ))
            .expect("album seeds");
        library
            .identify
            .enqueue_album(
                &format!("job-{n}"),
                &album,
                IdentifyKind::Automatic,
                "rev-1",
                None,
                0,
                droppedneedle_kernel::db::Lane::Background,
            )
            .unwrap();
    }
}

fn job_state(library: &LibrarySetup, job_id: &str) -> JobState {
    library
        .identify_store
        .job(job_id)
        .unwrap()
        .unwrap_or_else(|| panic!("{job_id} present"))
        .state
}

/// A tick under a shutdown already signalled attempts nothing and leaves
/// every job queued; the same jobs then drain in full with no signal.
#[tokio::test]
async fn identify_tick_drains_all_unless_signalled() {
    let shutdown_rx = CancellationToken::new();
    let lib = Lib::open(Arc::new(EmptyRecall)).await;
    seed_jobs(&lib.library, 3);
    shutdown_rx.cancel();
    let attempted = lib
        .library
        .identification
        .identify_tick_with_shutdown(&shutdown_rx)
        .await;
    assert_eq!(attempted, 0, "pre-signalled shutdown attempts nothing");
    for n in 0..3 {
        assert_eq!(
            job_state(&lib.library, &format!("job-{n}")),
            JobState::Queued
        );
    }
    let attempted = lib.library.identification.identify_tick().await;
    assert_eq!(attempted, 3, "no signal keeps the full drain");
}

#[tokio::test]
async fn identify_tick_abandons_drain_after_mid_attempt_shutdown() {
    let shutdown_rx = CancellationToken::new();
    let lib = Lib::open(Arc::new(SignalOnFirstRecall::new(shutdown_rx.clone()))).await;
    seed_jobs(&lib.library, 5);
    let attempted = lib
        .library
        .identification
        .identify_tick_with_shutdown(&shutdown_rx)
        .await;
    assert_eq!(
        attempted, 1,
        "drain stops after the attempt running at shutdown"
    );
    assert_eq!(job_state(&lib.library, "job-0"), JobState::Succeeded);
    for n in 1..5 {
        let job = lib
            .library
            .identify_store
            .job(&format!("job-{n}"))
            .unwrap()
            .unwrap_or_else(|| panic!("job-{n} present"));
        assert_eq!(job.state, JobState::Queued);
        assert_eq!(job.attempts, 0, "unclaimed jobs stay untouched");
    }
}

#[tokio::test]
async fn identify_tick_abandons_in_flight_gate_wait_on_shutdown() {
    let (entered_tx, entered_rx) = oneshot::channel();
    let shutdown_tx = CancellationToken::new();
    let shutdown_rx = shutdown_tx.clone();
    let lib = Lib::open(Arc::new(GateWait::new(entered_tx))).await;
    seed_jobs(&lib.library, 3);
    let library = lib.library.clone();
    let tick = tokio::spawn(async move {
        library
            .identification
            .identify_tick_with_shutdown(&shutdown_rx)
            .await
    });
    entered_rx.await.expect("recall entered its gate wait");
    let start = std::time::Instant::now();
    shutdown_tx.cancel();
    let attempted = tokio::time::timeout(Duration::from_secs(5), tick)
        .await
        .expect("tick yields instead of waiting out the gate")
        .expect("tick joins");
    let elapsed = start.elapsed();
    println!("shutdown yield after gate-wait abandon: {elapsed:?}");
    assert_eq!(attempted, 0, "abandoned attempt is not counted");
    assert!(
        elapsed < Duration::from_secs(1),
        "yielded promptly, took {elapsed:?}"
    );
    // The claimed job keeps its Running row in memory; a restart
    // clears it, same as any mid-drain crash today.
    assert_eq!(job_state(&lib.library, "job-0"), JobState::Running);
    for n in 1..3 {
        assert_eq!(
            job_state(&lib.library, &format!("job-{n}")),
            JobState::Queued
        );
    }
}
