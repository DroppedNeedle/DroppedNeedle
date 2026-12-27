//! The steps a publish and its recovery share.
//!
//! Publishing and recovery run one set of steps: [`Run::advance`] reads
//! what a bundle's journal rows and the files on disk show, once, decides
//! the next step for the bundle and each row ([`decide`], which reads
//! nothing), and acts on it. A publish stages its files and then calls it
//! from `Staged`; recovery calls it from wherever a crash left the bundle.
//! The same rows and the same files give the same steps from either.
//!
//! Only an unexpected error (a file operation, the store) is handled by
//! the caller: a publish unwinds and reports it, since its caller was told
//! the write failed; recovery leaves the bundle for its next pass. A
//! refusal (a file in the way, no safe way to place) unwinds from both.

mod cleanup;
mod decide;
mod execute;
mod gather;

pub(super) use execute::exact_dir_entries;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use droppedneedle_kernel::db::Db;
use droppedneedle_kernel::jobs::queue::JobQueue;

use super::PublishError;
use super::journal::{FileJournal, JournalStore};
use super::paths::{self, FileStat, Sandbox};
use super::place::Seams;
use super::planner::PlanBundle;
use super::publisher::{CrashPoint, StagedTrackMeta, long_read};

/// Where a commit's imported files say they came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AdoptionFrom {
    /// The plan item's own adoption: the publish has it in hand.
    Plan,
    /// The provenance the import wrote beside its staged copies, with the
    /// policy the plan recorded: what recovery reads.
    Provenance,
}

/// Test hooks a publish passes. Recovery passes none, and production
/// never arms a crash point.
#[derive(Default)]
pub(super) struct Hooks<'a> {
    pub crash: Option<CrashPoint>,
    pub before_place: Option<&'a dyn Fn(&Path)>,
    pub before_set_aside: Option<&'a dyn Fn(&Path)>,
    /// Past this instant, or once the flag is set, an added file is not
    /// placed.
    pub add_budget: Option<&'a (Instant, Arc<AtomicBool>)>,
}

/// Everything one run of the steps needs. A publish fills it from its own
/// state; recovery from what it can read.
pub(super) struct Run<'a> {
    pub db: &'a Db,
    pub sandbox: &'a Sandbox,
    pub jobs: &'a JobQueue,
    pub seams: Seams,
    /// Seams for a replaced file's move into its bin.
    pub bin_seams: Seams,
    /// Unix milliseconds, read by the caller.
    pub now_ms: i64,
    /// Wall time, for stamps read as each step runs.
    pub clock: &'a dyn droppedneedle_kernel::clock::Clock,
    pub adoption: AdoptionFrom,
    /// Whether the plan's identities of the files a removal takes away
    /// are trusted before they move: a publish read them itself, recovery
    /// cannot know what happened since.
    pub known_removals: bool,
    /// Each put-back temp's identity as this publish wrote it.
    pub temps: &'a BTreeMap<String, FileStat>,
    /// Hashes this publish worked out; empty in recovery.
    pub known: &'a paths::Known,
    /// Parsed tags/header cached by `prepare` for tag-edited tracks; empty in recovery.
    pub staged_meta: &'a BTreeMap<String, StagedTrackMeta>,
    /// Live post-cleanup folder digest channel to the folder watcher.
    pub watcher_sync: &'a crate::scan::watcher::WatcherSync,
    /// Cross-area port keeping playback events aligned on import continuation.
    pub track_retargeter: &'a dyn crate::corrections::continuation::TrackRetargeter,
    pub hooks: Hooks<'a>,
}

/// A row the steps refused to finish: why, as recovery reports it, and
/// the error a publish returns.
#[derive(Debug)]
pub(super) struct Refused {
    pub reason: String,
    pub error: PublishError,
}

/// How a run ended.
#[derive(Debug)]
pub(super) enum Advanced {
    /// Every row was already settled.
    Noop,
    /// Every row was settled, but folders the bundle made wait for their
    /// library folder.
    FoldersWait,
    /// A root the bundle names is not usable now; nothing moved.
    Waiting(String),
    /// The evidence was ambiguous; every live row needs attention.
    Attention(String),
    /// Unwound before its commit, with the refusal that caused it, if any,
    /// and why a file was kept under a hidden name, if one was.
    Unwound {
        refused: Option<Refused>,
        kept: Option<String>,
    },
    /// Its catalog commit was refused, nothing committed, and the bundle
    /// unwound.
    CommitRefused(PublishError),
    /// Committed in this run; `pending` when some cleanup stays pending.
    /// `rescan_roots` lists roots whose watcher digest was not patched.
    Committed {
        pending: bool,
        rescan_roots: BTreeSet<String>,
    },
    /// Found committed, verified, and cleaned up. `rescan_roots` lists roots
    /// whose watcher digest was not patched.
    CleanupFinished { rescan_roots: BTreeSet<String> },
    /// Found committed and verified, but some cleanup rows remain pending.
    CleanupPending,
}

impl Run<'_> {
    fn rows(&self, bundle_id: &str) -> Result<Vec<FileJournal>, PublishError> {
        long_read(self.db, "publish.bundle_journals", |conn| {
            JournalStore::new(conn).bundle(bundle_id)
        })
    }

    /// The device of a root's folder, when it can be read.
    fn root_dev(&self, root: &str) -> Option<u64> {
        use std::os::unix::fs::MetadataExt as _;
        let dir = self.sandbox.removal_root_dir(root).ok()?;
        std::fs::metadata(dir).ok().map(|meta| meta.dev())
    }

    fn crash(&self, point: CrashPoint) -> Result<(), PublishError> {
        if self.hooks.crash == Some(point) {
            return Err(PublishError::InjectedCrash(point));
        }
        Ok(())
    }
}

/// The identity the plan read for the file a removal row takes away.
fn removal_stat(plan: Option<&PlanBundle>, journal: &FileJournal) -> Option<FileStat> {
    plan.and_then(|plan| plan.removal.as_ref())
        .and_then(|removal| super::remove::file_of(removal, journal))
        .map(|file| file.stat)
}
