//! One-walk, bounded-queue discovery.
//!
//! Library inventory scanner. A
//! blocking producer walks each scope and streams file stats through a
//! bounded channel; the async consumer dedups, classifies, and persists
//! inventory in batches. Skip-and-report runs through everything: one bad
//! path records a failure row and the walk continues.
//!
//! Purity: the walk only lists directories and stats files. Nothing here
//! opens a file for writing, creates files, or mutates the tree.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use tokio::sync::mpsc;
use unicode_normalization::UnicodeNormalization;

use super::fs::is_management_artifact;
use super::models::{
    EffectivePolicy, Event, FailureCode, Phase, RunState, ScanFailureRecord, ScanInventoryItem,
    ScanRun, ScanScope, ScopeDiscoveryState, Verdict,
};
use super::pool::{BlockingPool, RootIoError, RootWait};
use super::revision::{exact_stat_revision, mtime_ns_from_metadata};
use super::roots::{LibraryRoot, PolicyResolver, yielded_by_resolved};
use super::seams::Checkpoint;
use super::sqlite_store::SqliteScanStore;
use super::stop::RunStop;
use super::store::{ClassifyInput, ScanStoreError};

/// Bounded discovery queue.
pub const INVENTORY_QUEUE_SIZE: usize = 256;
/// Inventory rows persisted per batch.
pub const INVENTORY_BATCH_SIZE: usize = 256;
/// Default walk deadline.
pub const DEFAULT_WALK_DEADLINE_SECS: f64 = 30.0;
/// Cap on cross-root canonicalization when computing folder overlaps so one
/// unresponsive sibling root never delays a healthy root's walk.
const OVERLAP_RESOLVE_DEADLINE: Duration = Duration::from_secs(2);

/// A file the scan reads: its extension, in any case, is one a tag reader
/// takes (`crate::tags::format_for_extension`, the one list).
pub fn is_audio_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_lowercase)
        // A `.mp4` beside songs is usually a music video; only the import takes one.
        .is_some_and(|ext| ext != "mp4" && crate::tags::format_for_extension(&ext).is_some())
}

/// POSIX text for a path that is always bindable as stored TEXT: names that
/// are not valid UTF-8 are
/// losslessly percent-encoded from their raw bytes instead.
pub fn text_safe_posix(path: &Path) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        // The root is put back once below, not joined as a part.
        let parts: Vec<String> = path
            .components()
            .filter(|component| *component != std::path::Component::RootDir)
            .map(|component| {
                let bytes = component.as_os_str().as_bytes();
                match std::str::from_utf8(bytes) {
                    Ok(text) => text.to_owned(),
                    Err(_) => percent_encode_bytes(bytes),
                }
            })
            .collect();
        if parts.is_empty() {
            return String::new();
        }
        let mut joined = parts.join("/");
        if path.is_absolute() {
            joined.insert(0, '/');
        }
        joined
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().replace('\\', "/")
    }
}

fn percent_encode_bytes(bytes: &[u8]) -> String {
    use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_encode};
    const UNRESERVED: &AsciiSet = &NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'~');
    percent_encode(bytes, UNRESERVED).to_string()
}

/// Relativize for failure and heartbeat paths.
pub fn relativize(path: &Path, root: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(relative) => text_safe_posix(relative),
        Err(_) => text_safe_posix(path),
    }
}

/// NFC-normalized inventory key for one in-root path. macOS writes NFD bytes,
/// so an NFC<->NFD rename of an
/// unchanged file must classify as a move (same key) instead of a
/// delete+new pair. Only the key is normalized; display strings keep their
/// on-disk form, and case-only variants are unaffected.
pub fn inventory_key(path: &Path, root: &Path) -> String {
    let posix = match path.strip_prefix(root) {
        Ok(relative) => text_safe_posix(relative),
        Err(_) => text_safe_posix(path),
    };
    if posix.is_ascii() {
        return posix;
    }
    posix.nfc().collect()
}

/// Class-name-plus-errno detail, never the message or filesystem paths.
fn walk_failure_detail(error: &std::io::Error) -> String {
    match error.raw_os_error() {
        Some(errno) => format!("IoError (errno={}) while walking.", errno_name(errno)),
        None => "IoError while walking.".to_owned(),
    }
}

fn errno_name(errno: i32) -> &'static str {
    match errno {
        1 => "EPERM",
        2 => "ENOENT",
        5 => "EIO",
        13 => "EACCES",
        20 => "ENOTDIR",
        21 => "EISDIR",
        22 => "EINVAL",
        23 => "ENFILE",
        24 => "EMFILE",
        28 => "ENOSPC",
        30 => "EROFS",
        36 => "ENAMETOOLONG",
        40 => "ELOOP",
        _ => "EUNKNOWN",
    }
}

fn walk_error_code(error: &std::io::Error) -> FailureCode {
    match error.raw_os_error() {
        Some(1) => FailureCode::WalkEperm,
        Some(2) => FailureCode::WalkEnoent,
        Some(5) => FailureCode::WalkEio,
        Some(13) => FailureCode::WalkEacces,
        Some(20) => FailureCode::WalkEnotdir,
        Some(21) => FailureCode::WalkEisdir,
        Some(22) => FailureCode::WalkEinval,
        Some(23) => FailureCode::WalkEnfile,
        Some(24) => FailureCode::WalkEmfile,
        Some(28) => FailureCode::WalkEnospc,
        Some(30) => FailureCode::WalkErofs,
        Some(36) => FailureCode::WalkEnametoolong,
        Some(40) => FailureCode::WalkEloop,
        Some(_) => FailureCode::WalkEunknown,
        None => FailureCode::WalkError,
    }
}

/// Thread-safe liveness signal written by the walk producer: `WALK_TIMEOUT`
/// fires only when no progress tick arrived for the whole deadline.
#[derive(Debug)]
struct WalkHeartbeat {
    ticks: AtomicU64,
    last_directory: Mutex<String>,
}

impl WalkHeartbeat {
    fn new() -> Self {
        Self {
            ticks: AtomicU64::new(0),
            last_directory: Mutex::new(String::new()),
        }
    }

    fn touch(&self, directory: &str) {
        self.ticks.fetch_add(1, Ordering::Relaxed);
        if !directory.is_empty() {
            let mut last = self
                .last_directory
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if last.as_str() != directory {
                last.clear();
                last.push_str(directory);
            }
        }
    }

    fn ticks(&self) -> u64 {
        self.ticks.load(Ordering::Relaxed)
    }

    fn last_directory(&self) -> String {
        self.last_directory
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

#[derive(Debug, Clone)]
struct DiscoveredFile {
    resolved: PathBuf,
    size_bytes: u64,
    mtime_ns: i64,
    mtime_secs: f64,
    revision: String,
}

#[derive(Debug, Clone)]
struct WalkErrorInfo {
    path: PathBuf,
    code: FailureCode,
    detail: String,
}

#[derive(Debug, Clone)]
enum WalkMessage {
    File(DiscoveredFile),
    Skips(Vec<(String, FailureCode)>),
    WalkError(WalkErrorInfo),
    /// A folder on another filesystem than the folder above it, as its
    /// inventory key.
    Mount(String),
    /// Links met in one folder, as inventory keys. A link to a folder is never
    /// followed; one with rows under it keeps them.
    Links(Vec<String>),
    Done,
}

fn send_with_stop(
    sender: &mpsc::Sender<WalkMessage>,
    stopped: &AtomicBool,
    message: WalkMessage,
) -> bool {
    let mut message = message;
    loop {
        match sender.try_send(message) {
            Ok(()) => return true,
            Err(mpsc::error::TrySendError::Closed(_)) => return false,
            Err(mpsc::error::TrySendError::Full(returned)) => {
                message = returned;
                if stopped.load(Ordering::Relaxed) {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// One-walk bounded-queue inventory scanner.
pub struct InventoryScanner {
    store: Arc<SqliteScanStore>,
    pool: BlockingPool,
    walk_deadline: Duration,
    clock: Arc<dyn droppedneedle_kernel::clock::Clock>,
}

impl InventoryScanner {
    pub fn new(
        store: Arc<SqliteScanStore>,
        pool: BlockingPool,
        clock: Arc<dyn droppedneedle_kernel::clock::Clock>,
    ) -> Self {
        Self {
            store,
            pool,
            walk_deadline: Duration::from_secs_f64(DEFAULT_WALK_DEADLINE_SECS),
            clock,
        }
    }

    /// Override the per-root probe/walk stall deadline.
    #[must_use]
    pub fn with_walk_deadline(mut self, walk_deadline: Duration) -> Self {
        self.walk_deadline = walk_deadline;
        self
    }

    fn record_failure(
        &self,
        stop: &RunStop,
        run_id: &str,
        scope: &ScanScope,
        relative_path: String,
        failure_code: FailureCode,
        failure_detail: String,
    ) -> Result<(), ScanStoreError> {
        self.store.record_failures(
            stop,
            run_id,
            &[ScanFailureRecord {
                root_id: scope.root_id.clone(),
                relative_path,
                failure_code,
                recorded_at: self.clock.now_secs(),
                failure_detail,
                phase: Phase::Discovering,
                missing_count: None,
                indexed_count: None,
            }],
        )
    }

    /// End the run as failed. A run that moved meanwhile (a control or a
    /// supersede landed first) is answered as it is now.
    fn fail_run(
        &self,
        run_id: &str,
        expected_revision: u64,
        code: FailureCode,
    ) -> Result<ScanRun, ScanStoreError> {
        match self.store.transition(
            &RunStop::never(),
            run_id,
            expected_revision,
            Event::Fail,
            self.clock.now_secs(),
            Some(code),
        ) {
            Err(ScanStoreError::StaleRevision { .. }) => Ok(self.store.get_run(run_id)?.0),
            other => other,
        }
    }

    /// Probe one scope path on the pool with the walk deadline. Returns
    /// the probe outcome: directory or not.
    async fn probe_selected(
        &self,
        root: &Path,
        root_id: &str,
        selected: &Path,
    ) -> Result<ScopeFolder, ProbeOutcome> {
        let probe_root = root.to_owned();
        let probe_selected = selected.to_owned();
        match self
            .pool
            .run_root_timeout(
                root.to_owned(),
                root_id,
                "scan_probe",
                RootWait::Until(self.walk_deadline),
                self.walk_deadline,
                move || scope_folder(&probe_root, &probe_selected),
            )
            .await
        {
            Ok(found) => Ok(found),
            Err(RootIoError::TimedOut | RootIoError::AlreadyWedged | RootIoError::Panicked) => {
                Err(ProbeOutcome::Wedged)
            }
            Err(
                RootIoError::Busy
                | RootIoError::PoolBusy
                | RootIoError::CapacityExhausted
                | RootIoError::Cancelled,
            ) => Err(ProbeOutcome::Unavailable),
        }
    }

    /// Resolve cross-root overlaps for `root_id` through `BlockingPool`,
    /// skipping other roots already marked wedged and bounding each sibling
    /// root's `canonicalize` so one hung mount never blocks healthy roots.
    async fn resolve_yielded_for_root(&self, roots: &[LibraryRoot], root_id: &str) -> Vec<PathBuf> {
        if roots.len() <= 1 {
            return Vec::new();
        }
        let other_bound = OVERLAP_RESOLVE_DEADLINE.min(self.walk_deadline);
        let mut resolved = Vec::with_capacity(roots.len());
        for entry in roots {
            if entry.id == root_id {
                let id = entry.id.clone();
                let path = entry.path.clone();
                let res = self
                    .pool
                    .run_root_timeout(
                        entry.path.clone(),
                        &entry.id,
                        "scan_overlap_resolve",
                        RootWait::Until(self.walk_deadline),
                        self.walk_deadline,
                        move || crate::publish::paths::ResolvedRoot::of(&id, &path),
                    )
                    .await
                    .unwrap_or_else(|_| crate::publish::paths::ResolvedRoot {
                        id: entry.id.clone(),
                        configured: entry.path.clone(),
                        real: None,
                    });
                resolved.push(res);
            } else if self.pool.is_root_wedged(&entry.path) {
                resolved.push(crate::publish::paths::ResolvedRoot {
                    id: entry.id.clone(),
                    configured: entry.path.clone(),
                    real: None,
                });
            } else {
                let id = entry.id.clone();
                let path = entry.path.clone();
                let res = self
                    .pool
                    .run_root_timeout(
                        entry.path.clone(),
                        &entry.id,
                        "scan_overlap_resolve",
                        RootWait::Until(other_bound),
                        other_bound,
                        move || crate::publish::paths::ResolvedRoot::of(&id, &path),
                    )
                    .await
                    .unwrap_or_else(|_| crate::publish::paths::ResolvedRoot {
                        id: entry.id.clone(),
                        configured: entry.path.clone(),
                        real: None,
                    });
                resolved.push(res);
            }
        }
        yielded_by_resolved(roots, &resolved, root_id)
            .into_iter()
            .map(|overlap| overlap.folder)
            .collect()
    }

    /// Discover every scope of a run.
    pub async fn discover<C: Checkpoint>(
        &self,
        run: &ScanRun,
        scopes: &[ScanScope],
        root_paths: &HashMap<String, PathBuf>,
        resolver: &PolicyResolver,
        checkpoint: &C,
        stop: &RunStop,
    ) -> Result<ScanRun, ScanStoreError> {
        // GH-296 skip-and-report: a scope whose root cannot be resolved or
        // probed is recorded while remaining scopes keep walking.
        // The run fails wholesale only when nothing was discoverable.
        let mut current = run.clone();
        let mut unavailable_scopes = 0usize;
        let mut linked_scopes = 0usize;
        let mut wedged_scopes = 0usize;
        let mut probe_unavailable_scopes = 0usize;
        for scope in scopes {
            if self.store.scope_discovery_state(
                stop,
                &run.id,
                &scope.root_id,
                &scope.relative_path,
            )? == ScopeDiscoveryState::Completed
            {
                continue;
            }
            if !checkpoint.check(&run.id, &scope.policy_revision) {
                return Ok(self.store.reread_run(stop, &run.id)?.0);
            }
            let root = root_paths
                .get(&scope.root_id)
                .cloned()
                .or_else(|| scope.root_path.as_ref().map(PathBuf::from));
            let Some(root) = root else {
                self.record_failure(
                    stop,
                    &run.id,
                    scope,
                    scope.relative_path.clone(),
                    FailureCode::RootUnavailable,
                    "The library root has no configured path.".to_owned(),
                )?;
                self.store.complete_scope_discovery(
                    stop,
                    &run.id,
                    &scope.root_id,
                    &scope.relative_path,
                    ScopeDiscoveryState::Unavailable,
                    Some(FailureCode::RootUnavailable),
                )?;
                unavailable_scopes += 1;
                continue;
            };
            let selected = if scope.relative_path == "." {
                root.clone()
            } else {
                root.join(&scope.relative_path)
            };
            match self.probe_selected(&root, &scope.root_id, &selected).await {
                Err(ProbeOutcome::Unavailable) => {
                    self.record_failure(
                        stop,
                        &run.id,
                        scope,
                        scope.relative_path.clone(),
                        FailureCode::ProbeUnavailable,
                        "A previous root probe never completed; scanning is paused for this folder until the filesystem responds.".to_owned(),
                    )?;
                    self.store.complete_scope_discovery(
                        stop,
                        &run.id,
                        &scope.root_id,
                        &scope.relative_path,
                        ScopeDiscoveryState::Unavailable,
                        Some(FailureCode::ProbeUnavailable),
                    )?;
                    unavailable_scopes += 1;
                    probe_unavailable_scopes += 1;
                    continue;
                }
                Err(ProbeOutcome::Wedged) => {
                    tracing::warn!(run_id = %run.id, root_id = %scope.root_id, "library_scan event=walk_timeout");
                    self.record_failure(
                        stop,
                        &run.id,
                        scope,
                        scope.relative_path.clone(),
                        FailureCode::WalkTimeout,
                        format!(
                            "The library root probe exceeded {:.1}s.",
                            self.walk_deadline.as_secs_f64()
                        ),
                    )?;
                    self.store.complete_scope_discovery(
                        stop,
                        &run.id,
                        &scope.root_id,
                        &scope.relative_path,
                        ScopeDiscoveryState::Unavailable,
                        Some(FailureCode::WalkTimeout),
                    )?;
                    unavailable_scopes += 1;
                    wedged_scopes += 1;
                    continue;
                }
                Ok(ScopeFolder::Renamed) => {
                    self.store.begin_scope_walk(
                        stop,
                        &run.id,
                        &scope.root_id,
                        &scope.relative_path,
                    )?;
                    self.store.complete_scope_discovery(
                        stop,
                        &run.id,
                        &scope.root_id,
                        &scope.relative_path,
                        ScopeDiscoveryState::Completed,
                        Some(FailureCode::ScopeRenamed),
                    )?;
                    continue;
                }
                Ok(ScopeFolder::Linked) => {
                    self.record_failure(
                        stop,
                        &run.id,
                        scope,
                        scope.relative_path.clone(),
                        FailureCode::ScopeThroughLink,
                        format!(
                            "This folder is a link, or inside one, and is not read: {}",
                            scope.relative_path
                        ),
                    )?;
                    self.store.complete_scope_discovery(
                        stop,
                        &run.id,
                        &scope.root_id,
                        &scope.relative_path,
                        ScopeDiscoveryState::Unavailable,
                        Some(FailureCode::ScopeThroughLink),
                    )?;
                    unavailable_scopes += 1;
                    linked_scopes += 1;
                    continue;
                }
                Ok(ScopeFolder::Missing) => {
                    let detail =
                        format!("The library root path is missing: {}", scope.relative_path);
                    self.record_failure(
                        stop,
                        &run.id,
                        scope,
                        scope.relative_path.clone(),
                        FailureCode::RootUnavailable,
                        detail,
                    )?;
                    self.store.complete_scope_discovery(
                        stop,
                        &run.id,
                        &scope.root_id,
                        &scope.relative_path,
                        ScopeDiscoveryState::Unavailable,
                        Some(FailureCode::RootUnavailable),
                    )?;
                    unavailable_scopes += 1;
                    continue;
                }
                Ok(ScopeFolder::Walkable) => {}
            }
            let mut restarts = 0u32;
            let (completed, walk_failure_code) = loop {
                let generation = self.store.scope_discovery_generation(
                    stop,
                    &run.id,
                    &scope.root_id,
                    &scope.relative_path,
                )?;
                self.store
                    .begin_scope_walk(stop, &run.id, &scope.root_id, &scope.relative_path)?;
                let (next, completed, code) = self
                    .walk_scope(
                        &current, scope, &root, &selected, resolver, checkpoint, generation, stop,
                    )
                    .await?;
                current = next;
                // GH-444: a transient mid-walk stall must not fail the whole
                // run. Wait boundedly for the root's blocked syscall to unwind
                // before retrying (worst case 3 walks); mounts that stay wedged
                // break out without spawning duplicate walkers.
                if !completed && code == Some(FailureCode::WalkTimeout) {
                    current = self.store.reread_run(stop, &run.id)?.0;
                    if restarts < 2
                        && current.state == RunState::Running(Phase::Discovering)
                        && checkpoint.check(&run.id, &scope.policy_revision)
                    {
                        restarts += 1;
                        if tokio::time::timeout(
                            self.walk_deadline,
                            self.pool.wait_root_clear(&root),
                        )
                        .await
                        .is_err()
                        {
                            break (false, code);
                        }
                        current = self.store.reread_run(stop, &run.id)?.0;
                        if current.state != RunState::Running(Phase::Discovering)
                            || !checkpoint.check(&run.id, &scope.policy_revision)
                        {
                            break (false, code);
                        }
                        tracing::warn!(run_id = %run.id, attempt = restarts, "library_scan event=walk_timeout_retry");
                        self.store.restart_scope_discovery(
                            stop,
                            &run.id,
                            &scope.root_id,
                            &scope.relative_path,
                        )?;
                        current = self.store.reread_run(stop, &run.id)?.0;
                        self.store.cleanup_stale_inventory(stop, &run.id)?;
                        continue;
                    }
                }
                break (completed, code);
            };
            if !completed {
                current = self.store.reread_run(stop, &run.id)?.0;
                if current.state == RunState::Running(Phase::Discovering) {
                    let code = walk_failure_code.unwrap_or(FailureCode::RootPermissionDenied);
                    current = self.fail_run(&run.id, current.row_revision, code)?;
                }
                return Ok(current);
            }
            if let Some(code) = walk_failure_code {
                self.store.complete_scope_discovery(
                    stop,
                    &run.id,
                    &scope.root_id,
                    &scope.relative_path,
                    ScopeDiscoveryState::PartiallyRead,
                    Some(code),
                )?;
            } else {
                self.store.complete_scope_discovery(
                    stop,
                    &run.id,
                    &scope.root_id,
                    &scope.relative_path,
                    ScopeDiscoveryState::Completed,
                    None,
                )?;
            }
        }
        if unavailable_scopes > 0 && unavailable_scopes == scopes.len() {
            // GH-296: every scope proved unreachable, so the run fails
            // instead of completing silently green, preserving exact
            // single-root failure codes.
            tracing::warn!(run_id = %run.id, count = unavailable_scopes, "library_scan event=all_scopes_unavailable");
            let code = if linked_scopes == unavailable_scopes {
                FailureCode::ScopeThroughLink
            } else if wedged_scopes == unavailable_scopes {
                FailureCode::WalkTimeout
            } else if probe_unavailable_scopes == unavailable_scopes {
                FailureCode::ProbeUnavailable
            } else if wedged_scopes + probe_unavailable_scopes == unavailable_scopes {
                FailureCode::WalkTimeout
            } else {
                FailureCode::RootUnavailable
            };
            return self.fail_run(&run.id, current.row_revision, code);
        }
        Ok(current)
    }

    /// Walk one scope and persist its inventory.
    #[allow(clippy::too_many_arguments)]
    async fn walk_scope<C: Checkpoint>(
        &self,
        run: &ScanRun,
        scope: &ScanScope,
        root: &Path,
        selected: &Path,
        resolver: &PolicyResolver,
        checkpoint: &C,
        generation: u64,
        stop: &RunStop,
    ) -> Result<(ScanRun, bool, Option<FailureCode>), ScanStoreError> {
        let yielded = self
            .resolve_yielded_for_root(resolver.registry().roots(), &scope.root_id)
            .await;
        let (sender, mut receiver) = mpsc::channel::<WalkMessage>(INVENTORY_QUEUE_SIZE);
        let stopped = Arc::new(AtomicBool::new(false));
        let _stop_guard = StopGuard(Arc::clone(&stopped));
        let heartbeat = Arc::new(WalkHeartbeat::new());
        let producer_heartbeat = Arc::clone(&heartbeat);
        let producer_stopped = Arc::clone(&stopped);
        let producer_selected = selected.to_owned();
        let producer_root = root.to_owned();
        let producer_handle = self
            .pool
            .start_root(
                root.to_owned(),
                &scope.root_id,
                "scan_walk",
                RootWait::Until(self.walk_deadline),
                self.walk_deadline,
                Some(Arc::clone(&stopped)),
                move || {
                    produce_inventory(
                        &producer_selected,
                        &producer_root,
                        &yielded,
                        &sender,
                        &producer_stopped,
                        &producer_heartbeat,
                        &folder_device,
                    )
                },
            )
            .await;
        let mut producer = match producer_handle {
            Ok(handle) => Some(handle),
            Err(RootIoError::CapacityExhausted) => {
                self.record_failure(
                    stop,
                    &run.id,
                    scope,
                    scope.relative_path.clone(),
                    FailureCode::WalkerUnavailable,
                    "Too many wedged directory walks are still in flight; the walk was not started."
                        .to_owned(),
                )?;
                self.store.complete_scope_discovery(
                    stop,
                    &run.id,
                    &scope.root_id,
                    &scope.relative_path,
                    ScopeDiscoveryState::PartiallyRead,
                    Some(FailureCode::WalkerUnavailable),
                )?;
                return Ok((run.clone(), false, Some(FailureCode::WalkerUnavailable)));
            }
            Err(RootIoError::AlreadyWedged | RootIoError::TimedOut) => {
                self.record_failure(
                    stop,
                    &run.id,
                    scope,
                    scope.relative_path.clone(),
                    FailureCode::WalkTimeout,
                    format!(
                        "The directory walk could not start within {:.1}s.",
                        self.walk_deadline.as_secs_f64()
                    ),
                )?;
                self.store.complete_scope_discovery(
                    stop,
                    &run.id,
                    &scope.root_id,
                    &scope.relative_path,
                    ScopeDiscoveryState::PartiallyRead,
                    Some(FailureCode::WalkTimeout),
                )?;
                return Ok((run.clone(), false, Some(FailureCode::WalkTimeout)));
            }
            Err(
                RootIoError::Busy
                | RootIoError::PoolBusy
                | RootIoError::Cancelled
                | RootIoError::Panicked,
            ) => {
                self.record_failure(
                    stop,
                    &run.id,
                    scope,
                    scope.relative_path.clone(),
                    FailureCode::WalkerUnavailable,
                    "The directory walk could not start because the worker pool is busy."
                        .to_owned(),
                )?;
                self.store.complete_scope_discovery(
                    stop,
                    &run.id,
                    &scope.root_id,
                    &scope.relative_path,
                    ScopeDiscoveryState::PartiallyRead,
                    Some(FailureCode::WalkerUnavailable),
                )?;
                return Ok((run.clone(), false, Some(FailureCode::WalkerUnavailable)));
            }
        };

        let mut batch: Vec<(PathBuf, DiscoveredFile, String)> = Vec::new();
        let mut current = run.clone();
        let mut row_revision = run.row_revision;
        let mut completed = true;
        let mut discard_remaining = false;
        let mut detached = false;
        // A checkpoint-false exit is pause/stop/supersede,
        // not a filesystem error.
        let mut control_exit = false;
        let mut walk_failure_code: Option<FailureCode> = None;
        // First degraded code becomes the scope diagnostic.
        let mut degraded_code: Option<FailureCode> = None;
        let mut stale_cleanup_pending = true;
        let mut last_checkpoint = tokio::time::Instant::now();
        let mut last_log = tokio::time::Instant::now();
        let mut last_progress_at = tokio::time::Instant::now();
        let mut last_ticks = heartbeat.ticks();
        // Distinct persisted keys within one discovery generation.
        let mut seen: HashSet<String> = HashSet::new();
        let mut discovered = 0usize;

        loop {
            let item = match tokio::time::timeout(Duration::from_millis(250), receiver.recv()).await
            {
                Ok(Some(item)) => item,
                Ok(None) => {
                    // The producer ended without `Done`: it panicked. What
                    // it delivered is not the whole scope, so reconcile
                    // must not read the gap as missing files.
                    completed = false;
                    walk_failure_code = Some(FailureCode::WalkError);
                    self.record_failure(
                        stop,
                        &run.id,
                        scope,
                        scope.relative_path.clone(),
                        FailureCode::WalkError,
                        "The directory walk stopped unexpectedly.".to_owned(),
                    )?;
                    break;
                }
                Err(_) => {
                    let current_ticks = heartbeat.ticks();
                    if current_ticks != last_ticks {
                        last_ticks = current_ticks;
                        last_progress_at = tokio::time::Instant::now();
                    }
                    if last_progress_at.elapsed() >= self.walk_deadline {
                        completed = false;
                        stopped.store(true, Ordering::Relaxed);
                        walk_failure_code = Some(FailureCode::WalkTimeout);
                        let last = heartbeat.last_directory();
                        tracing::warn!(run_id = %run.id, "library_scan event=walk_timeout");
                        self.record_failure(
                            stop,
                            &run.id,
                            scope,
                            if last.is_empty() {
                                scope.relative_path.clone()
                            } else {
                                relativize(Path::new(&last), root)
                            },
                            FailureCode::WalkTimeout,
                            format!(
                                "The directory walk made no delivered progress for {:.1}s.",
                                self.walk_deadline.as_secs_f64()
                            ),
                        )?;
                        // The producer is wedged in a syscall; release its
                        // pool permit immediately while `BlockingPool` keeps
                        // the root fenced until the OS syscall unwinds.
                        if let Some(handle) = producer.take() {
                            handle.mark_wedged_and_detach();
                        }
                        detached = true;
                        break;
                    }
                    if !checkpoint.check(&run.id, &scope.policy_revision) {
                        completed = false;
                        stopped.store(true, Ordering::Relaxed);
                        discard_remaining = true;
                        control_exit = true;
                    }
                    last_checkpoint = tokio::time::Instant::now();
                    continue;
                }
            };
            last_progress_at = tokio::time::Instant::now();
            last_ticks = heartbeat.ticks();
            match item {
                WalkMessage::Done => break,
                // Recorded however the run ends.
                WalkMessage::Mount(relative_path) => {
                    self.store
                        .record_mount(stop, &scope.root_id, &relative_path)?;
                }
                _ if discard_remaining => continue,
                WalkMessage::Links(links) => {
                    for relative_path in links {
                        if self
                            .store
                            .refuse_link(stop, &run.id, scope, &relative_path)?
                        {
                            self.record_failure(
                                stop,
                                &run.id,
                                scope,
                                relative_path.clone(),
                                FailureCode::ScopeThroughLink,
                                format!("This folder is a link and is not read: {relative_path}"),
                            )?;
                        }
                    }
                }
                WalkMessage::Skips(skips) => {
                    for (relative_path, failure_code) in skips {
                        let failure_detail = match failure_code {
                            FailureCode::SymlinkEscapeOut => {
                                "A symbolic link resolves outside its library root; it was not followed."
                            }
                            FailureCode::NonRegularFile => {
                                "The path is not a regular file (FIFO, socket, or device node); it was skipped without reading tags."
                            }
                            _ => "A filename is not valid UTF-8; the file was skipped.",
                        }
                        .to_owned();
                        self.record_failure(
                            stop,
                            &run.id,
                            scope,
                            relative_path,
                            failure_code,
                            failure_detail,
                        )?;
                    }
                }
                WalkMessage::WalkError(error) => {
                    // GH-296: record the row but keep consuming.
                    if degraded_code.is_none() {
                        degraded_code = Some(error.code);
                    }
                    tracing::warn!(run_id = %run.id, path = %relativize(&error.path, root), "library_scan event=walk_error");
                    self.record_failure(
                        stop,
                        &run.id,
                        scope,
                        relativize(&error.path, root),
                        error.code,
                        error.detail,
                    )?;
                }
                WalkMessage::File(file) => {
                    // An in-root alias resolves onto its target's
                    // own path; dedupe against everything already
                    // persisted in this generation.
                    let key = inventory_key(&file.resolved, root);
                    if !seen.insert(key.clone()) {
                        // Collision rule: first wins, the
                        // loser gets an inventory-phase failure row naming
                        // its own on-disk form, and the run stays green.
                        self.record_failure(
                            stop,
                            &run.id,
                            scope,
                            text_safe_posix(
                                file.resolved.strip_prefix(root).unwrap_or(&file.resolved),
                            ),
                            FailureCode::NfcTwinCollision,
                            "Two on-disk names normalize to the same inventory key; the first file won and this twin was skipped.".to_owned(),
                        )?;
                        continue;
                    }
                    batch.push((file.resolved.clone(), file, key));
                    if batch.len() >= INVENTORY_BATCH_SIZE {
                        let (revision, persisted) = self.persist_batch(
                            stop,
                            &run.id,
                            row_revision,
                            scope,
                            &batch,
                            resolver,
                            generation,
                        )?;
                        row_revision = revision;
                        // A skipped batch degrades the scope: its files are
                        // absent from inventory, so the scope must not read
                        // Completed and let reconcile delete their catalog
                        // rows as missing.
                        if persisted {
                            discovered += batch.len();
                        } else if degraded_code.is_none() {
                            degraded_code = Some(FailureCode::WalkError);
                        }
                        batch.clear();
                        if stale_cleanup_pending {
                            self.store.cleanup_stale_inventory(stop, &run.id)?;
                            stale_cleanup_pending = false;
                        }
                        if !checkpoint.check(&run.id, &scope.policy_revision) {
                            completed = false;
                            stopped.store(true, Ordering::Relaxed);
                            discard_remaining = true;
                            control_exit = true;
                        }
                        last_checkpoint = tokio::time::Instant::now();
                    } else if last_checkpoint.elapsed() >= Duration::from_millis(250) {
                        if !checkpoint.check(&run.id, &scope.policy_revision) {
                            completed = false;
                            stopped.store(true, Ordering::Relaxed);
                            discard_remaining = true;
                            control_exit = true;
                        }
                        last_checkpoint = tokio::time::Instant::now();
                    }
                    if last_log.elapsed() >= Duration::from_secs(30) {
                        tracing::info!(
                            discovered = discovered + batch.len(),
                            "library_scan event=discovery_progress"
                        );
                        last_log = tokio::time::Instant::now();
                    }
                }
            }
        }
        if !batch.is_empty() && completed {
            let (revision, persisted) = self.persist_batch(
                stop,
                &run.id,
                row_revision,
                scope,
                &batch,
                resolver,
                generation,
            )?;
            row_revision = revision;
            if !persisted && degraded_code.is_none() {
                degraded_code = Some(FailureCode::WalkError);
            }
            if stale_cleanup_pending {
                self.store.cleanup_stale_inventory(stop, &run.id)?;
            }
        }
        if !detached && let Some(handle) = producer.take() {
            let _ = handle.join().await;
        }
        current.row_revision = row_revision;
        if !completed {
            let scope_error = if control_exit && walk_failure_code.is_none() {
                None
            } else {
                Some(walk_failure_code.unwrap_or(FailureCode::RootPermissionDenied))
            };
            self.store.complete_scope_discovery(
                stop,
                &run.id,
                &scope.root_id,
                &scope.relative_path,
                ScopeDiscoveryState::PartiallyRead,
                scope_error,
            )?;
        } else if let Some(code) = degraded_code {
            // The walk finished, but some paths were unreadable.
            self.store.complete_scope_discovery(
                stop,
                &run.id,
                &scope.root_id,
                &scope.relative_path,
                ScopeDiscoveryState::PartiallyRead,
                Some(code),
            )?;
        }
        if degraded_code.is_none() {
            Ok((current, completed, walk_failure_code))
        } else {
            Ok((current, completed, degraded_code))
        }
    }

    /// Classify and persist one inventory page.
    /// Returns the revision plus whether the batch landed: a skipped
    /// batch degrades the scope (its files are invisible to reconcile),
    /// so the outcome must reach the caller, not just the log.
    #[allow(clippy::too_many_arguments)]
    fn persist_batch(
        &self,
        stop: &RunStop,
        run_id: &str,
        row_revision: u64,
        scope: &ScanScope,
        batch: &[(PathBuf, DiscoveredFile, String)],
        resolver: &PolicyResolver,
        generation: u64,
    ) -> Result<(u64, bool), ScanStoreError> {
        // Items build on demand: the first attempt moves its batch, and
        // only the rare stale retry rebuilds (reclassifying is cheap
        // against the store's snapshot). Cloning every batch doubled
        // discovery's string churn for a path that never fires.
        let build_items = || -> Result<Vec<ScanInventoryItem>, ScanStoreError> {
            let inputs: Vec<ClassifyInput> = batch
                .iter()
                .map(|(_, file, key)| {
                    (
                        key.clone(),
                        file.size_bytes,
                        file.mtime_ns,
                        file.mtime_secs,
                        file.revision.clone(),
                    )
                })
                .collect();
            let verdicts = self
                .store
                .classify(stop, &scope.root_id, &inputs, Some(run_id))?;
            let mut items = Vec::with_capacity(batch.len());
            for ((path, file, key), _) in batch.iter().zip(inputs.iter()) {
                let policy = resolver.resolve(path).unwrap_or(scope.effective_policy);
                let (mut verdict, track_id) =
                    verdicts.get(key).cloned().unwrap_or((Verdict::New, None));
                if policy == EffectivePolicy::Excluded {
                    verdict = Verdict::Excluded;
                }
                items.push(ScanInventoryItem {
                    root_id: scope.root_id.clone(),
                    relative_path: key.clone(),
                    absolute_path: path.display().to_string(),
                    file_size_bytes: file.size_bytes,
                    file_mtime_ns: file.mtime_ns,
                    stat_revision: file.revision.clone(),
                    effective_policy: policy,
                    comparison_result: verdict,
                    policy_revision: scope.policy_revision.clone(),
                    local_track_id: track_id,
                    scope_relative_path: scope.relative_path.clone(),
                });
            }
            Ok(items)
        };
        // Single-worker stores never go stale here; retry once with a
        // fresh revision so a racing writer costs one retry instead of a
        // failed run. A second stale is recorded and the batch is
        // skipped: losing one page with a failure row beats failing the
        // whole run. A row the store refuses costs that row only (the
        // store stores the page row by row); any other store error ends
        // the drive by the scan's failure rule.
        match self.store.add_inventory_batch(
            stop,
            run_id,
            &build_items()?,
            row_revision,
            self.clock.now_secs(),
            generation,
        ) {
            Ok((revision, refused)) => Ok((revision, refused == 0)),
            Err(ScanStoreError::StaleRevision { .. }) => {
                let fresh = self.store.reread_run(stop, run_id)?.0.row_revision;
                match self.store.add_inventory_batch(
                    stop,
                    run_id,
                    &build_items()?,
                    fresh,
                    self.clock.now_secs(),
                    generation,
                ) {
                    Ok((revision, refused)) => Ok((revision, refused == 0)),
                    Err(error @ ScanStoreError::StaleRevision { .. }) => {
                        tracing::error!(%error, "scan inventory batch lost its retry");
                        self.record_failure(
                            stop,
                            run_id,
                            scope,
                            scope.relative_path.clone(),
                            FailureCode::WalkError,
                            format!("The inventory page failed to persist: {error}"),
                        )?;
                        Ok((fresh, false))
                    }
                    Err(error) => Err(error),
                }
            }
            Err(error) => Err(error),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProbeOutcome {
    Unavailable,
    Wedged,
}

/// What a scope's path turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScopeFolder {
    Walkable,
    Missing,
    /// It or a folder on the way to it, below the root, is a link. The
    /// root's own path is the admin's and may go through links.
    Linked,
    /// The exact path is not on the disk, and a folder differing only in case
    /// is, at full depth, holding files. The scope completes empty; a row here
    /// is judged gone only as the mass-missing guard allows, and a row whose
    /// file the twin holds at the same place does not count against it.
    Renamed,
}

fn scope_folder(root: &Path, selected: &Path) -> ScopeFolder {
    let mut at = root.to_path_buf();
    let below = selected.strip_prefix(root).unwrap_or(Path::new(""));
    for part in below.components() {
        at.push(part);
        match at.symlink_metadata() {
            Ok(meta) if meta.file_type().is_symlink() => return ScopeFolder::Linked,
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(_) => return ScopeFolder::Missing,
        }
    }
    if let Some(relative) = below.to_str().filter(|relative| !relative.is_empty()) {
        match super::roots::renamed_to_a_twin(root, relative) {
            Ok(false) => {}
            Ok(true) => return ScopeFolder::Renamed,
            Err(_) => return ScopeFolder::Missing,
        }
    }
    if selected.is_dir() {
        ScopeFolder::Walkable
    } else {
        ScopeFolder::Missing
    }
}

struct StopGuard(Arc<AtomicBool>);

impl Drop for StopGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// The filesystem a folder is on, or `None` when it cannot be read. Follows
/// a symlink, so a root reached through one reads as its target.
#[cfg(unix)]
fn folder_device(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::metadata(path).ok().map(|meta| meta.dev())
}

/// Mounts are found on unix only.
#[cfg(not(unix))]
fn folder_device(_path: &Path) -> Option<u64> {
    None
}

/// A folder is a mount when it is on another filesystem than the folder
/// above it. A folder whose filesystem cannot be read counts as on its
/// parent's.
fn is_mount(parent: Option<u64>, folder: Option<u64>) -> bool {
    matches!((parent, folder), (Some(parent), Some(folder)) if parent != folder)
}

/// The filesystem of `selected`, reporting each folder from below the root
/// down to it that is a mount, so a scan of one folder still finds the
/// mount above it. The root is the base: it is never compared with its own
/// parent.
fn scope_device(
    selected: &Path,
    root: &Path,
    device: &dyn Fn(&Path) -> Option<u64>,
    report: &mut dyn FnMut(&Path),
) -> Option<u64> {
    let mut current = device(root);
    let Ok(below) = selected.strip_prefix(root) else {
        return current;
    };
    let mut folder = root.to_owned();
    for part in below.components() {
        folder.push(part);
        let own = device(&folder);
        if is_mount(current, own) {
            report(&folder);
        }
        current = own.or(current);
    }
    current
}

/// True when a walk goes down into the entry at `path`: a real folder (a
/// link to one is never followed) that is not the publisher's own.
fn descends_into(path: &Path, file_type: &std::fs::FileType) -> bool {
    file_type.is_dir() && !is_management_artifact(path)
}

/// What the files directly in one folder looked like.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FolderDigest {
    /// A hash of each file's name, size and modification time.
    pub digest: i64,
    /// How many of the files are music files.
    pub audio_files: i64,
}

/// One digest per folder under `root`, keyed by the folder's path in the
/// root as on disk (`.` for the root), found by walking the tree the way a
/// scan does: links are never followed and the publisher's files are
/// skipped. Stat only. A folder whose path is not UTF-8 cannot be named in
/// a scan scope, so its files count toward the nearest folder above it that
/// can. An unreadable subfolder is skipped (a scan reports it); an
/// unreadable root is an error. `stop` is asked before each folder; once it
/// answers true the walk ends with `Interrupted`.
pub fn folder_digests(
    root: &Path,
    stop: &dyn Fn() -> bool,
) -> std::io::Result<HashMap<String, FolderDigest>> {
    FolderRecord::default()
        .pass(root, &[".".to_owned()], 0.0, stop)
        .map(|record| record.digests())
}

/// Digest one folder (`rel_dir`, using `"."` for `root` itself) using the
/// exact rules of [`FolderRecord::pass`]: management artifacts are ignored,
/// symlinks are never followed, and a missing, linked, or non-directory path
/// returns `Ok(None)`. Any non-UTF-8 child subtrees fold into this folder's
/// digest just as [`FolderRecord::digests`] computes.
pub fn digest_folder(root: &Path, rel_dir: &str) -> std::io::Result<Option<FolderDigest>> {
    let relative = match rel_dir {
        "." | "" => PathBuf::new(),
        other => PathBuf::from(other),
    };
    let is_root = relative.as_os_str().is_empty();
    if !is_root && (is_management_artifact(&relative) || !reached_without_links(root, &relative)) {
        return Ok(None);
    }
    let path = root.join(&relative);
    let stat = if is_root {
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_dir() => FolderStat::of(&meta),
            Ok(_) => return Ok(None),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
    } else {
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => FolderStat::of(&meta),
            Ok(_) => return Ok(None),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
    };
    let read = match read_folder(&path, &relative, None, stat, 0.0, &|| false, &|| {}) {
        Ok(Some(read)) => read,
        Ok(None) => return Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut total = read.own;
    // Fold any non-UTF-8 descendant directories that roll up into this key.
    let mut stack: Vec<PathBuf> = read
        .subfolders
        .into_iter()
        .filter(|name| name.to_str().is_none())
        .map(|name| relative.join(name))
        .collect();
    while let Some(child_rel) = stack.pop() {
        let child_path = root.join(&child_rel);
        let child_stat = match std::fs::symlink_metadata(&child_path) {
            Ok(meta) if meta.is_dir() => FolderStat::of(&meta),
            _ => continue,
        };
        if let Ok(Some(child_read)) = read_folder(
            &child_path,
            &child_rel,
            Some(read.key.clone()),
            child_stat,
            0.0,
            &|| false,
            &|| {},
        ) {
            total.digest = total.digest.wrapping_add(child_read.own.digest);
            total.audio_files += child_read.own.audio_files;
            for sub in child_read.subfolders {
                stack.push(child_rel.join(sub));
            }
        }
    }
    Ok(Some(total))
}

/// How close to a read a folder's times may be before that read cannot
/// tell a later change in the same timestamp tick from the one it saw.
const RACY_NS: i128 = 2_000_000_000;

/// A folder's own times and inode, as `lstat` reads them. Adding, removing
/// or renaming an entry moves them; rewriting a file in place does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FolderStat {
    pub mtime_ns: i64,
    pub ctime_ns: i64,
    pub inode: u64,
}

impl FolderStat {
    fn of(meta: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            Self {
                mtime_ns: mtime_ns_from_metadata(meta),
                ctime_ns: meta
                    .ctime()
                    .saturating_mul(1_000_000_000)
                    .saturating_add(meta.ctime_nsec()),
                inode: meta.ino(),
            }
        }
        #[cfg(not(unix))]
        {
            Self {
                mtime_ns: mtime_ns_from_metadata(meta),
                ctime_ns: 0,
                inode: 0,
            }
        }
    }

    /// True when either time is within 2 seconds of `read_at` (seconds on
    /// the kernel clock) or later than it: a change made just after that
    /// read may have left the times as they were, so the folder is read
    /// again until a read finds them at least 2 seconds older.
    pub fn racy(&self, read_at: f64) -> bool {
        let read_ns = (read_at * 1e9) as i128;
        [self.mtime_ns, self.ctime_ns]
            .into_iter()
            .any(|time| i128::from(time) > read_ns - RACY_NS)
    }
}

/// One folder as the last read of it found it.
#[derive(Debug, Clone)]
struct FolderRead {
    stat: FolderStat,
    /// When it was read, in seconds on the kernel clock.
    read_at: f64,
    /// The digest key its files count toward: its own, or that of the
    /// nearest folder above it whose path is UTF-8.
    key: String,
    /// Its own share of that key's digest.
    own: FolderDigest,
    /// The folders in it a walk goes down into, by name.
    subfolders: Vec<std::ffi::OsString>,
}

/// What a walk found under one root, folder by folder, so a later pass
/// can list again only the folders whose own times moved.
#[derive(Debug, Clone, Default)]
pub struct FolderRecord {
    /// Folders by their path in the root, the root itself as "".
    folders: HashMap<PathBuf, FolderRead>,
    /// Where the walk started, as scope paths (`.` for the whole root).
    starts: Vec<String>,
}

impl FolderRecord {
    /// The scope paths the walk started from.
    pub fn starts(&self) -> &[String] {
        &self.starts
    }

    /// The digests the folders add up to: for the same tree, what
    /// [`folder_digests`] finds.
    pub fn digests(&self) -> HashMap<String, FolderDigest> {
        let mut digests: HashMap<String, FolderDigest> = HashMap::new();
        for read in self.folders.values() {
            let slot = digests.entry(read.key.clone()).or_default();
            slot.digest = slot.digest.wrapping_add(read.own.digest);
            slot.audio_files += read.own.audio_files;
        }
        digests
    }

    /// Drop cached reads for `rel_dirs` and their ancestors up to the root
    /// so the next quick pass re-reads them without changing `starts` (and
    /// without forcing a full-tree read).
    pub fn invalidate_dirs(&mut self, rel_dirs: &[String]) {
        for rel_dir in rel_dirs {
            let mut cur = match rel_dir.as_str() {
                "." | "" => PathBuf::new(),
                other => PathBuf::from(other),
            };
            loop {
                self.folders.remove(&cur);
                if cur.as_os_str().is_empty() {
                    break;
                }
                match cur.parent() {
                    Some(parent) => cur = parent.to_path_buf(),
                    None => cur = PathBuf::new(),
                }
            }
        }
    }

    /// Walk `root` from each of `starts` (scope paths, `.` for the whole
    /// root) at `read_at`, seconds on the kernel clock. A folder this
    /// record holds whose stat is unchanged, and was not racy when it was
    /// read, keeps what that read found, and the walk goes on into the
    /// subfolders it found; every other folder is listed and its files
    /// stated. A folder that is gone, unreadable, no longer a folder or now
    /// a link drops out with everything below it, which is never read. A
    /// start reached through a link is not walked. The root's own path may
    /// go through links; an unreadable root is an error. `stop` is asked
    /// before each folder; once it answers true the pass ends with
    /// `Interrupted`.
    pub fn pass(
        &self,
        root: &Path,
        starts: &[String],
        read_at: f64,
        stop: &dyn Fn() -> bool,
    ) -> std::io::Result<Self> {
        self.pass_with_progress(root, starts, read_at, stop, &|| {})
    }

    /// [`Self::pass`] with a progress callback invoked per directory and every
    /// 64 directory entries so stall detection distinguishes a large healthy
    /// tree from a wedged mount.
    pub fn pass_with_progress(
        &self,
        root: &Path,
        starts: &[String],
        read_at: f64,
        stop: &dyn Fn() -> bool,
        on_progress: &dyn Fn(),
    ) -> std::io::Result<Self> {
        let root_meta = std::fs::metadata(root)?;
        if !root_meta.is_dir() {
            return Err(std::io::Error::other("library folder is not a folder"));
        }
        on_progress();
        let mut next = Self {
            folders: HashMap::new(),
            starts: starts.to_vec(),
        };
        let start_paths: Vec<PathBuf> = starts
            .iter()
            .map(|start| match start.as_str() {
                "." => PathBuf::new(),
                path => PathBuf::from(path),
            })
            .collect();
        for (n, start) in start_paths.iter().enumerate() {
            // A start inside another, or repeating an earlier one, is
            // walked with it.
            let covered = start_paths.iter().enumerate().any(|(other, path)| {
                other != n && start.starts_with(path) && (start != path || other < n)
            });
            if covered || !reached_without_links(root, start) {
                continue;
            }
            // Each folder carries the key of the folder above it.
            let mut stack: Vec<(PathBuf, Option<String>)> = vec![(start.clone(), None)];
            while let Some((relative, above)) = stack.pop() {
                if stop() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "folder walk stopped",
                    ));
                }
                on_progress();
                let is_root = relative.as_os_str().is_empty();
                let path = root.join(&relative);
                let stat = if is_root {
                    FolderStat::of(&root_meta)
                } else {
                    match std::fs::symlink_metadata(&path) {
                        Ok(meta) if meta.is_dir() => FolderStat::of(&meta),
                        _ => continue,
                    }
                };
                let read = match self.folders.get(&relative) {
                    Some(old) if old.stat == stat && !old.stat.racy(old.read_at) => old.clone(),
                    _ => {
                        match read_folder(&path, &relative, above, stat, read_at, stop, on_progress)
                        {
                            Ok(Some(read)) => read,
                            Ok(None) => continue,
                            Err(error)
                                if is_root || error.kind() == std::io::ErrorKind::Interrupted =>
                            {
                                return Err(error);
                            }
                            Err(error) => {
                                tracing::debug!(path = %path.display(), %error, "folder watcher skipping an unreadable folder");
                                continue;
                            }
                        }
                    }
                };
                for name in &read.subfolders {
                    stack.push((relative.join(name), Some(read.key.clone())));
                }
                next.folders.insert(relative, read);
            }
        }
        Ok(next)
    }
}

/// True when every folder from below `root` down to `relative` is a real
/// folder named by a plain path part, none of them a link.
fn reached_without_links(root: &Path, relative: &Path) -> bool {
    let mut path = root.to_owned();
    relative.components().all(|part| {
        path.push(part);
        matches!(part, std::path::Component::Normal(_))
            && matches!(std::fs::symlink_metadata(&path), Ok(meta) if meta.is_dir())
    })
}

/// List the folder at `path` (`relative` in its root), whose `lstat` read
/// `stat` just before: its files' names, sizes and modification times
/// hashed into its share of a digest, and the subfolders a walk goes into.
/// `above` is the key of the folder above, none at a start. None when the
/// folder has no key to count toward, or was swapped for something else
/// while it was listed (the next pass sees it as it is then).
fn read_folder(
    path: &Path,
    relative: &Path,
    above: Option<String>,
    stat: FolderStat,
    read_at: f64,
    stop: &dyn Fn() -> bool,
    on_progress: &dyn Fn(),
) -> std::io::Result<Option<FolderRead>> {
    use sha2::{Digest as _, Sha256};

    let entries = std::fs::read_dir(path)?;
    let own_key = if relative.as_os_str().is_empty() {
        Some(".".to_owned())
    } else {
        relative.to_str().map(|text| text.replace('\\', "/"))
    };
    let Some(key) = own_key.clone().or(above) else {
        return Ok(None);
    };
    let mut files: Vec<(Vec<u8>, u64, i64)> = Vec::new();
    let mut subfolders = Vec::new();
    let mut audio_files = 0i64;
    for (index, entry) in entries.enumerate() {
        if index & 63 == 0 {
            if stop() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "folder walk stopped",
                ));
            }
            on_progress();
        }
        let Ok(entry) = entry else { continue };
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let entry_path = entry.path();
        if is_management_artifact(&entry_path) {
            continue;
        }
        if descends_into(&entry_path, &file_type) {
            subfolders.push(entry.file_name());
            continue;
        }
        // Never follows a link: a link is recorded as itself.
        let Ok(meta) = entry.metadata() else { continue };
        if is_audio_file(&entry_path) {
            audio_files += 1;
        }
        files.push((
            text_safe_posix(Path::new(&entry.file_name())).into_bytes(),
            meta.len(),
            mtime_ns_from_metadata(&meta),
        ));
    }
    if !relative.as_os_str().is_empty() {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() && FolderStat::of(&meta).inode == stat.inode => {}
            _ => return Ok(None),
        }
    }
    files.sort_unstable();
    let mut hasher = Sha256::new();
    if own_key.is_none() {
        // Folded into the folder above: the path keeps a move between
        // two such folders visible.
        hasher.update(text_safe_posix(relative).as_bytes());
        hasher.update([0]);
    }
    for (name, size, mtime_ns) in &files {
        hasher.update(name);
        hasher.update([0]);
        hasher.update(size.to_le_bytes());
        hasher.update(mtime_ns.to_le_bytes());
    }
    let hash = hasher.finalize();
    let mut first = [0u8; 8];
    first.copy_from_slice(&hash[..8]);
    Ok(Some(FolderRead {
        stat,
        read_at,
        key,
        own: FolderDigest {
            digest: i64::from_le_bytes(first),
            audio_files,
        },
        subfolders,
    }))
}

/// Blocking walk producing inventory messages. Runs on the
/// pool: stat-only, symlink-cautious, skip-and-report. `device` reads the
/// filesystem of each folder the walk descends into, once, to report mounts.
/// `yielded` holds the real folders of other roots that index the files
/// this root shares with them ([`yielded_by`]): the walk never goes into one,
/// and walks nothing when its own folder lies inside one.
#[allow(clippy::too_many_arguments)]
fn produce_inventory(
    selected: &Path,
    root: &Path,
    yielded: &[PathBuf],
    sender: &mpsc::Sender<WalkMessage>,
    stopped: &AtomicBool,
    heartbeat: &WalkHeartbeat,
    device: &dyn Fn(&Path) -> Option<u64>,
) {
    let report_mount = |folder: &Path| {
        let key = inventory_key(folder, root);
        if !key.is_empty() && key != "." {
            send_with_stop(sender, stopped, WalkMessage::Mount(key));
        }
    };
    // Symlink targets resolve to canonical paths; compare them against the
    // canonical root so a root reached through a symlink (`/music` ->
    // `/mnt/nas/music`) still recognizes its own files.
    let canonical_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_owned());
    // No folder below the root is a link (linked folders are never
    // descended), so a folder's real path is the root's real folder
    // joined with the path below it.
    let given_to_another = |folder: &Path| {
        let real = folder
            .strip_prefix(root)
            .map(|below| canonical_root.join(below))
            .unwrap_or_else(|_| folder.to_owned());
        yielded.iter().any(|other| real.starts_with(other))
    };
    // Unreadable directories are collected and reported instead of
    // aborting the walk.
    let mut walk_errors: Vec<WalkErrorInfo> = Vec::new();
    match std::fs::read_dir(selected) {
        Ok(_) => {}
        Err(error) => {
            let info = WalkErrorInfo {
                path: selected.to_owned(),
                code: walk_error_code(&error),
                detail: walk_failure_detail(&error),
            };
            send_with_stop(sender, stopped, WalkMessage::WalkError(info));
            send_with_stop(sender, stopped, WalkMessage::Done);
            return;
        }
    }
    if given_to_another(selected) {
        send_with_stop(sender, stopped, WalkMessage::Done);
        return;
    }
    let base = scope_device(selected, root, device, &mut |folder| report_mount(folder));
    // Each folder carries its filesystem, for its subfolders to compare.
    let mut stack = vec![(selected.to_owned(), base)];
    while let Some((directory, directory_device)) = stack.pop() {
        if stopped.load(Ordering::Relaxed) {
            break;
        }
        heartbeat.touch(&directory.display().to_string());
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries.collect::<Vec<_>>(),
            Err(error) => {
                walk_errors.push(WalkErrorInfo {
                    path: directory.clone(),
                    code: walk_error_code(&error),
                    detail: walk_failure_detail(&error),
                });
                continue;
            }
        };
        let mut skips: Vec<(String, FailureCode)> = Vec::new();
        let mut links: Vec<String> = Vec::new();
        let mut inspected: Vec<Result<DiscoveredFile, WalkErrorInfo>> = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    walk_errors.push(WalkErrorInfo {
                        path: directory.clone(),
                        code: walk_error_code(&error),
                        detail: walk_failure_detail(&error),
                    });
                    continue;
                }
            };
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(error) => {
                    walk_errors.push(WalkErrorInfo {
                        path: entry.path(),
                        code: walk_error_code(&error),
                        detail: walk_failure_detail(&error),
                    });
                    continue;
                }
            };
            let path = entry.path();
            if file_type.is_dir() {
                if descends_into(&path, &file_type) && !given_to_another(&path) {
                    let own = device(&path);
                    if is_mount(directory_device, own) {
                        report_mount(&path);
                    }
                    stack.push((path, own.or(directory_device)));
                }
                continue;
            }
            if file_type.is_symlink() {
                links.push(
                    path.strip_prefix(root)
                        .map(text_safe_posix)
                        .unwrap_or_else(|_| text_safe_posix(&path)),
                );
            }
            if !is_audio_file(&path) || is_management_artifact(&path) {
                continue;
            }
            if path.to_str().is_none() {
                // Non-UTF-8 names would poison downstream TEXT
                // binds; skip and report with a percent-encoded key.
                let relative = path
                    .strip_prefix(root)
                    .map(text_safe_posix)
                    .unwrap_or_else(|_| text_safe_posix(&path));
                skips.push((relative, FailureCode::WalkNameEncoding));
                continue;
            }
            // In-root file symlinks resolve onto their target's own path;
            // escape-out links are audited below (symlinks are never
            // followed into the library).
            let resolved = if file_type.is_symlink() {
                match std::fs::canonicalize(&path) {
                    // Its file is indexed under the root that won the
                    // shared folder.
                    Ok(target) if yielded.iter().any(|other| target.starts_with(other)) => {
                        continue;
                    }
                    Ok(target) => match target.strip_prefix(&canonical_root) {
                        // Re-expressed under the configured root, so its
                        // inventory key matches a plain file's.
                        Ok(inside) => root.join(inside),
                        Err(_) => {
                            let relative = path
                                .strip_prefix(root)
                                .map(text_safe_posix)
                                .unwrap_or_else(|_| text_safe_posix(&path));
                            skips.push((relative, FailureCode::SymlinkEscapeOut));
                            continue;
                        }
                    },
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => {
                        inspected.push(Err(WalkErrorInfo {
                            path: path.clone(),
                            code: walk_error_code(&error),
                            detail: walk_failure_detail(&error),
                        }));
                        continue;
                    }
                }
            } else {
                path.clone()
            };
            let meta = match std::fs::metadata(&resolved) {
                Ok(meta) => meta,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    inspected.push(Err(WalkErrorInfo {
                        path: path.clone(),
                        code: walk_error_code(&error),
                        detail: walk_failure_detail(&error),
                    }));
                    continue;
                }
            };
            if file_type.is_symlink() && meta.is_dir() {
                // A symlinked directory is recorded as nothing and
                // never descended.
                continue;
            }
            if !meta.is_file() {
                // FIFOs/sockets/devices with an audio suffix would
                // wedge a tag reader in open(); skip them in the
                // inventory phase without touching the tag-reader budget.
                let relative = path
                    .strip_prefix(root)
                    .map(text_safe_posix)
                    .unwrap_or_else(|_| text_safe_posix(&path));
                skips.push((relative, FailureCode::NonRegularFile));
                continue;
            }
            let mtime_ns = mtime_ns_from_metadata(&meta);
            inspected.push(Ok(DiscoveredFile {
                resolved,
                size_bytes: meta.len(),
                mtime_ns,
                mtime_secs: mtime_ns as f64 / 1_000_000_000.0,
                revision: exact_stat_revision(meta.len(), mtime_ns),
            }));
        }
        if !links.is_empty() && !send_with_stop(sender, stopped, WalkMessage::Links(links)) {
            break;
        }
        if !skips.is_empty() && !send_with_stop(sender, stopped, WalkMessage::Skips(skips)) {
            break;
        }
        let mut halted = false;
        for item in inspected {
            let message = match item {
                Ok(file) => WalkMessage::File(file),
                Err(error) => WalkMessage::WalkError(error),
            };
            if !send_with_stop(sender, stopped, message) {
                halted = true;
                break;
            }
            // Delivery is a progress signal, not just reads.
            heartbeat.touch(&directory.display().to_string());
        }
        if halted {
            break;
        }
    }
    for error in walk_errors {
        if !send_with_stop(sender, stopped, WalkMessage::WalkError(error)) {
            break;
        }
    }
    send_with_stop(sender, stopped, WalkMessage::Done);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A name that is not UTF-8 is stored percent-encoded from its bytes,
    /// keeping the unreserved characters: a different spelling would key
    /// the same file as a new track. An absolute path keeps one leading
    /// slash.
    #[cfg(unix)]
    #[test]
    fn a_name_that_is_not_utf8_keys_by_its_encoded_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::OsStr::from_bytes(b"a-b_c.d~e f\xff.flac");
        let path = Path::new("/music").join(name);
        assert_eq!(text_safe_posix(&path), "/music/a-b_c.d~e%20f%FF.flac");
    }

    /// A file on disk is the same file the catalog holds: audio suffixes
    /// match in any case, and an NFD name keys as its NFC form. A miss
    /// marks tracks gone.
    #[test]
    fn walk_keys_files_by_folded_name() {
        assert!(is_audio_file(Path::new("a.FLAC")));
        assert!(is_audio_file(Path::new("a.Opus")));
        for alias in ["a.M4B", "a.oga", "a.wave"] {
            assert!(is_audio_file(Path::new(alias)), "{alias}");
        }
        assert!(!is_audio_file(Path::new("a.MP4")));
        assert!(!is_audio_file(Path::new("a.wma")));
        assert!(!is_audio_file(Path::new("a.txt")));
        assert!(!is_audio_file(Path::new("aflac")));

        let root = Path::new("/music");
        let nfd: String = "cafe\u{301}.flac".to_owned();
        let key = inventory_key(&Path::new("/music").join(&nfd), root);
        assert_eq!(key, "caf\u{e9}.flac");
    }

    /// The mounts a walk of `selected` under `root` reports.
    fn mounts_walked(
        selected: &Path,
        root: &Path,
        device: &dyn Fn(&Path) -> Option<u64>,
    ) -> Vec<String> {
        let (sender, mut receiver) = mpsc::channel(INVENTORY_QUEUE_SIZE);
        let stopped = AtomicBool::new(false);
        produce_inventory(
            selected,
            root,
            &[],
            &sender,
            &stopped,
            &WalkHeartbeat::new(),
            device,
        );
        let mut mounts = Vec::new();
        while let Ok(message) = receiver.try_recv() {
            if let WalkMessage::Mount(folder) = message {
                mounts.push(folder);
            }
        }
        mounts
    }

    /// A folder on another filesystem than the folder above it is reported
    /// once, by its path in the root, also by a walk of a folder below it.
    /// The root is never compared with its own parent, so a root reached
    /// through a symlink reports nothing.
    #[test]
    fn a_walk_reports_the_folders_on_another_filesystem() {
        let scratch =
            droppedneedle_kernel::test_support::ScratchDir::new("walk-mounts").expect("scratch");
        let root = scratch.join("music");
        for file in ["local/1.flac", "nas/x/2.flac", "nas/y/z/3.flac"] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, b"x").expect("write");
        }
        let nas = root.join("nas");
        let device = |path: &Path| Some(if path.starts_with(&nas) { 2 } else { 1 });
        assert_eq!(mounts_walked(&root, &root, &device), ["nas"]);
        assert_eq!(mounts_walked(&root.join("nas/x"), &root, &device), ["nas"]);

        #[cfg(unix)]
        {
            let link = scratch.join("link");
            std::os::unix::fs::symlink(&root, &link).expect("symlink");
            assert!(mounts_walked(&link, &link, &folder_device).is_empty());
        }
    }

    struct AlwaysGoCheckpoint;
    impl Checkpoint for AlwaysGoCheckpoint {
        fn check(&self, _run_id: &str, _policy_revision: &str) -> bool {
            true
        }
    }

    /// Multi-root `discover` skips a wedged root (`Unavailable` /
    /// `WalkTimeout`) and finishes scanning healthy roots without blocking
    /// inside `yielded_by_resolved` or leaking `BlockingPool` permits; a
    /// single-scope run targeting only the wedged root still fails with
    /// `WalkTimeout`.
    #[tokio::test(start_paused = true)]
    async fn multi_root_discover_skips_wedged_root_and_scans_healthy_root() {
        use super::super::models::{Outcome, ScanKind, ScanRequest, ScanTrigger};
        use super::super::roots::RootRegistry;
        use droppedneedle_kernel::clock::SystemClock;
        use droppedneedle_kernel::db::Db;
        use std::sync::{Barrier, mpsc};

        let scratch =
            droppedneedle_kernel::test_support::ScratchDir::new("walk-wedged-multi").expect("dir");
        let hung = scratch.join("hung");
        let healthy = scratch.join("healthy");
        std::fs::create_dir_all(&hung).expect("hung");
        std::fs::create_dir_all(healthy.join("Artist/Album")).expect("healthy");
        std::fs::write(healthy.join("Artist/Album/01.flac"), b"fake-audio-1").expect("write 1");
        std::fs::write(healthy.join("Artist/Album/02.flac"), b"fake-audio-2").expect("write 2");

        let db = Db::scratch("walk-wedged-multi").expect("db");
        let clock: Arc<dyn droppedneedle_kernel::clock::Clock> = Arc::new(SystemClock);
        let store = Arc::new(SqliteScanStore::new(db, Arc::clone(&clock)));
        let pool = BlockingPool::new(4);

        // Pre-wedge `hung` on the shared BlockingPool using a channel barrier.
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        {
            let mut wedge = std::pin::pin!(pool.run_root_timeout(
                hung.clone(),
                "hung",
                "scan_probe",
                RootWait::SkipIfBusy,
                Duration::from_secs(5),
                move || {
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv();
                },
            ));
            tokio::select! {
                res = wedge.as_mut() => panic!("expected wedged op, got {res:?}"),
                entered = entered_rx => entered.expect("entered"),
            };
            assert!(futures_util::poll!(wedge.as_mut()).is_pending());
            tokio::time::advance(Duration::from_secs(6)).await;
            assert_eq!(wedge.await, Err(RootIoError::TimedOut));
        }
        assert!(pool.is_root_wedged(&hung));

        let registry = RootRegistry::new(
            vec![
                LibraryRoot::new("hung", hung.clone(), EffectivePolicy::Automatic),
                LibraryRoot::new("healthy", healthy.clone(), EffectivePolicy::Automatic),
            ],
            true,
            "rev-1",
        );
        let root_paths = registry.root_paths();
        let resolver = PolicyResolver::new(registry.clone());
        let scanner = InventoryScanner::new(Arc::clone(&store), pool.clone(), Arc::clone(&clock))
            .with_walk_deadline(Duration::from_secs(5));

        // 1. Multi-root scan: `hung` is Unavailable(WalkTimeout), `healthy` completes.
        let req = ScanRequest {
            kind: ScanKind::Incremental,
            trigger: ScanTrigger::Automatic,
            scopes: registry.scheduled_root_scopes(),
            requested_by_user_id: None,
            policy_revision: registry.fingerprint().to_owned(),
        };
        let created = store
            .request_run(&req, "run-multi", 100.0)
            .expect("create run");
        let (run, scopes, _) = store.get_run(&created.run_id).expect("get run");
        let run = store
            .transition(
                &RunStop::never(),
                &run.id,
                run.row_revision,
                Event::Claim,
                100.0,
                None,
            )
            .expect("start run");
        let after = scanner
            .discover(
                &run,
                &scopes,
                &root_paths,
                &resolver,
                &AlwaysGoCheckpoint,
                &RunStop::never(),
            )
            .await
            .expect("discover succeeds");
        assert_eq!(
            after.state,
            RunState::Running(Phase::Discovering),
            "multi-root discover keeps run alive when healthy scopes remain"
        );
        assert_eq!(
            store
                .scope_discovery_state(&RunStop::never(), &run.id, "hung", ".")
                .expect("hung state"),
            ScopeDiscoveryState::Unavailable
        );
        assert_eq!(
            store
                .scope_discovery_state(&RunStop::never(), &run.id, "healthy", ".")
                .expect("healthy state"),
            ScopeDiscoveryState::Completed
        );
        let failures = store.failures(&run.id).expect("failures");
        assert!(
            failures
                .iter()
                .any(|f| f.root_id == "hung" && f.failure_code == FailureCode::WalkTimeout),
            "expected WalkTimeout failure row for hung root: {failures:?}"
        );
        let (items, _) = store
            .inventory_page(&RunStop::never(), &run.id, None, 100)
            .expect("inventory page");
        assert_eq!(items.len(), 2, "healthy root tracks persisted");

        // All 4 BlockingPool permits are still free.
        let barrier = Arc::new(Barrier::new(4));
        let mut workers = Vec::new();
        for _ in 0..4 {
            let p = pool.clone();
            let b = Arc::clone(&barrier);
            workers.push(tokio::spawn(async move {
                p.run(move || {
                    b.wait();
                })
                .await
                .expect("permit free");
            }));
        }
        for w in workers {
            w.await.expect("joins");
        }

        // End the multi-root run before starting a single-scope run.
        let _ = store.transition(
            &RunStop::never(),
            &after.id,
            after.row_revision,
            Event::Fail,
            101.0,
            Some(FailureCode::WalkTimeout),
        );

        // 2. Single-scope run on `hung` alone still fails with `WalkTimeout`.
        let single_scope = ScanScope::root("hung", &hung.to_string_lossy(), registry.fingerprint());
        let single_req = ScanRequest {
            kind: ScanKind::Incremental,
            trigger: ScanTrigger::Manual,
            scopes: vec![single_scope],
            requested_by_user_id: None,
            policy_revision: registry.fingerprint().to_owned(),
        };
        let single_created = store
            .request_run(&single_req, "run-single", 102.0)
            .expect("create single");
        let (s_run, s_scopes, _) = store.get_run(&single_created.run_id).expect("get single");
        let s_run = store
            .transition(
                &RunStop::never(),
                &s_run.id,
                s_run.row_revision,
                Event::Claim,
                102.0,
                None,
            )
            .expect("start single");
        let s_after = scanner
            .discover(
                &s_run,
                &s_scopes,
                &root_paths,
                &resolver,
                &AlwaysGoCheckpoint,
                &RunStop::never(),
            )
            .await
            .expect("single discover");
        assert_eq!(
            s_after.state,
            RunState::Ended {
                outcome: Outcome::Failed,
                reached: Some(Phase::Discovering),
            }
        );
        assert_eq!(s_after.terminal_code, Some(FailureCode::WalkTimeout));

        release_tx.send(()).expect("release hung thread");
        pool.wait_root_clear(&hung).await;
    }

    #[tokio::test(start_paused = true)]
    async fn resolve_yielded_waits_for_healthy_busy_sibling_and_preserves_overlap() {
        use droppedneedle_kernel::clock::SystemClock;
        use droppedneedle_kernel::db::Db;
        use std::sync::mpsc;

        let scratch =
            droppedneedle_kernel::test_support::ScratchDir::new("walk-overlap-busy").expect("dir");
        let outer = scratch.join("outer");
        let inner = outer.join("sub");
        std::fs::create_dir_all(&inner).expect("mkdir overlapping roots");

        // First-saved root (`inner`) wins the overlap, so `outer` yields `inner`.
        let roots = vec![
            LibraryRoot::new("inner", inner.clone(), EffectivePolicy::Automatic),
            LibraryRoot::new("outer", outer.clone(), EffectivePolicy::Automatic),
        ];

        let db = Db::scratch("walk-overlap-busy-sibling").expect("db");
        let clock: Arc<dyn droppedneedle_kernel::clock::Clock> = Arc::new(SystemClock);
        let store = Arc::new(SqliteScanStore::new(db, Arc::clone(&clock)));
        let pool = BlockingPool::new(2);
        let scanner = InventoryScanner::new(store, pool.clone(), clock);

        // Simulate a concurrently running healthy watcher pass on sibling `inner`.
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let sibling_handle = pool
            .start_root(
                inner.clone(),
                "inner",
                "watcher_quick_pass",
                RootWait::SkipIfBusy,
                Duration::from_secs(5),
                None,
                move || {
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv();
                },
            )
            .await
            .expect("start busy sibling op");
        entered_rx.await.expect("sibling op entered blocking pool");

        // `resolve_yielded_for_root` for `outer` must wait briefly (`RootWait::Until`)
        // for healthy sibling `inner` instead of `SkipIfBusy`-dropping the overlap.
        let mut resolve_fut = std::pin::pin!(scanner.resolve_yielded_for_root(&roots, "outer"));
        assert!(
            futures_util::poll!(resolve_fut.as_mut()).is_pending(),
            "resolve_yielded_for_root must wait for a concurrently running healthy sibling"
        );

        release_tx.send(()).expect("release healthy sibling");
        sibling_handle.join().await.expect("sibling finishes");

        let yielded = resolve_fut.await;
        let expected = std::fs::canonicalize(&inner).expect("canonical inner");
        assert_eq!(
            yielded,
            vec![expected],
            "outer root must still yield overlapping inner folder after healthy sibling finishes"
        );
    }
}
