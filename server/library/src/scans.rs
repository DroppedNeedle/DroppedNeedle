//! Scan controls: requests by kind and scope, the policy guard,
//! estimates, history pages, failure lists, and pause, resume and stop.
//! The scan and watcher loop turns are in `loops`.
//!
//! A request names roots
//! and path rules by id and carries the policy revision the caller saw
//! in the library settings; if the settings moved since, the request is
//! refused rather than scanning scopes the caller never looked at.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::scan::coordinator::ScanRequestError;
use super::scan::models::{
    EffectivePolicy, Event, RunState, ScanFailureRecord, ScanInventoryItem, ScanKind, ScanRequest,
    ScanRequestResult, ScanRun, ScanScope, ScanTrigger, scope_covers_path,
};
use super::scan::pool::BlockingPool;
use super::scan::roots::{LibraryRoot, RootRegistry};
use super::scan::selection::{UnknownScopes, select_scopes};
use super::scan::sqlite_store::SqliteScanStore;
use super::scan::store::ScanStoreError;
use super::scan::watcher::WatcherState;
use super::service::ServiceError;
use super::settings::LibrarySettings;
use super::wiring::{LibraryCore, ScanCoordinator};
use crate::publish::session::publish_error;
use droppedneedle_kernel::page::TimeKey;
use droppedneedle_kernel::runtime_config::Plain;
use droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary;

/// Most finished runs one history page carries.
pub const MAX_PAGE: usize = 50;
/// Most failure rows one page carries.
pub const MAX_FAILURE_PAGE: usize = 200;
/// Inventory rows a run detail view shows: the most recent ones.
const RUN_DETAIL_FILES: usize = 500;

/// What a caller asks a run to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunControl {
    Pause,
    Resume,
    Stop,
}

/// A run after a control, plus the scan stream revision it landed at.
#[derive(Debug, Clone)]
pub struct ControlledRun {
    pub run: ScanRun,
    pub stream_revision: u64,
}

/// What kind of folder a mass-missing hold covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HeldScopeKind {
    Root,
    Mount,
    Folder,
}

/// One held-back folder resolved against live library settings.
#[derive(Debug, Clone, PartialEq)]
pub struct HeldScopeSummary {
    pub root_id: String,
    pub root_label: String,
    pub root_path: String,
    pub relative_path: String,
    pub folder_path: String,
    pub kind: HeldScopeKind,
    pub held_at: f64,
    pub missing_count: Option<u64>,
    pub guard_total_count: Option<u64>,
    pub indexed_count: u64,
}

pub(crate) fn store_error(error: ScanStoreError) -> ServiceError {
    match error {
        ScanStoreError::NotFound { .. } => ServiceError::NotFound,
        ScanStoreError::StaleRevision { message } | ScanStoreError::InvalidControl { message } => {
            ServiceError::Conflict { message }
        }
        ScanStoreError::Busy { .. } | ScanStoreError::LaneClosed => ServiceError::Busy {
            cause: error.to_string(),
        },
        ScanStoreError::TxTimeout { .. }
        | ScanStoreError::ReadCancelled { .. }
        | ScanStoreError::Stopped
        | ScanStoreError::Internal { .. } => ServiceError::Internal {
            cause: error.to_string(),
        },
    }
}

fn request_error(error: ScanRequestError) -> ServiceError {
    let message = error.to_string();
    match error {
        ScanRequestError::Disabled
        | ScanRequestError::StalePolicy
        | ScanRequestError::UnknownRoots => ServiceError::Conflict { message },
        ScanRequestError::EmptyScopes => ServiceError::InvalidInput { message },
        ScanRequestError::Store(cause) => store_error(cause),
    }
}

/// Refusal for ids the engine cannot scan. Ids the saved settings hold
/// belong to a root the engine had to leave out (its path is not
/// absolute, or it overlaps another root), so the message says that
/// instead of claiming they are gone.
fn unknown_scopes(settings: &TypedLibrary, UnknownScopes(ids): UnknownScopes) -> ServiceError {
    let saved = |id: &String| {
        settings
            .library_roots
            .iter()
            .any(|root| &root.id == id || root.rules.iter().any(|rule| &rule.id == id))
    };
    let message = if !ids.is_empty() && ids.iter().all(saved) {
        format!(
            "These library scopes are saved but cannot be scanned: {}. Check their folders \
             in Settings > Library.",
            ids.join(", ")
        )
    } else {
        "One or more selected library scopes no longer exist.".to_owned()
    };
    ServiceError::InvalidInput { message }
}

/// Scans: requests by kind and scope, history, failure lists and run
/// controls, adding a root, and the turns the scan and watcher loops run.
#[derive(Clone)]
pub struct Scans {
    pub coordinator: Arc<ScanCoordinator>,
    pub scan_store: Arc<SqliteScanStore>,
    /// The roots, their dirty marks and wakeups, and the publish cell a
    /// new root opens.
    pub core: LibraryCore,
    pub(crate) settings: LibrarySettings,
    /// Blocking pool shared by scan and the watcher.
    pub(crate) pool: BlockingPool,
    /// Watcher state across ticks.
    pub(crate) watcher_state: Arc<Mutex<WatcherState>>,
}

impl Scans {
    /// The saved settings and the registry matching them. Refuses with a
    /// conflict when `expected` is given and no longer matches the
    /// settings' policy revision (the one `GET /settings/library` shows).
    fn guarded_registry(
        &self,
        expected: Option<&str>,
    ) -> Result<(std::sync::Arc<Plain<TypedLibrary>>, RootRegistry), ServiceError> {
        let settings = self
            .settings
            .library
            .get()
            .map_err(|error| ServiceError::internal(&error))?;
        let live = self
            .core
            .registry_matching(&settings, expected)
            .ok_or_else(|| ServiceError::Conflict {
                message: "The library policy changed. Refresh this page and try again.".to_owned(),
            })?;
        Ok((settings, live))
    }

    /// Request a scan by kind over the selected roots and rules (all
    /// roots when `scope_ids` is empty). `policy_reconcile` walks the
    /// scopes again under the current policy without rereading tags.
    /// Blocking.
    pub fn request_scan_run(
        &self,
        kind: ScanKind,
        scope_ids: &[String],
        expected_policy_revision: &str,
        user_id: &str,
    ) -> Result<ScanRequestResult, ServiceError> {
        let (settings, registry) = self.guarded_registry(Some(expected_policy_revision))?;
        let scopes = select_scopes(&registry, scope_ids)
            .map_err(|unknown| unknown_scopes(&settings, unknown))?;
        let trigger = if kind == ScanKind::PolicyReconcile {
            ScanTrigger::PolicyApply
        } else {
            ScanTrigger::Manual
        };
        self.coordinator
            .request_run(&ScanRequest {
                kind,
                trigger,
                scopes,
                requested_by_user_id: Some(user_id.to_owned()),
                policy_revision: registry.fingerprint().to_owned(),
            })
            .map_err(request_error)
    }

    /// Approximate file count for a scan over the selected scopes, and
    /// when it was taken. Blocking.
    pub fn estimate_scan(&self, scope_ids: &[String]) -> Result<(u64, f64), ServiceError> {
        let (settings, registry) = self.guarded_registry(None)?;
        let scopes = select_scopes(&registry, scope_ids)
            .map_err(|unknown| unknown_scopes(&settings, unknown))?;
        self.coordinator.estimate(&scopes).map_err(store_error)
    }

    /// The run holding the worker and the next queued one. Blocking.
    pub fn current_scan_runs(&self) -> Result<(Option<ScanRun>, Option<ScanRun>), ServiceError> {
        let runs = self.coordinator.current_runs().map_err(store_error)?;
        let active = runs
            .iter()
            .find(|run| run.state != RunState::Queued)
            .cloned();
        let queued = runs.into_iter().find(|run| run.state == RunState::Queued);
        Ok((active, queued))
    }

    /// One page of finished runs, newest first, and the cursor for the
    /// next page. Blocking.
    pub fn scan_history_page(
        &self,
        limit: usize,
        before: Option<TimeKey>,
    ) -> Result<(Vec<ScanRun>, Option<TimeKey>), ServiceError> {
        self.coordinator
            .history_page(limit.clamp(1, MAX_PAGE), before)
            .map_err(store_error)
    }

    /// One page of a run's failed paths, oldest first. Blocking.
    pub fn scan_run_failures(
        &self,
        run_id: &str,
        limit: usize,
        cursor: Option<i64>,
    ) -> Result<(Vec<ScanFailureRecord>, Option<i64>), ServiceError> {
        self.coordinator
            .scan_run_failures(run_id, limit.clamp(1, MAX_FAILURE_PAGE), cursor)
            .map_err(store_error)
    }

    /// Pause, resume or stop a run. `expected_revision` is the run's row
    /// revision as the caller saw it; repeating a control that already
    /// took effect answers the run as it is. Blocking.
    pub fn control_scan_run(
        &self,
        run_id: &str,
        control: RunControl,
        expected_revision: u64,
    ) -> Result<ControlledRun, ServiceError> {
        let event = match control {
            RunControl::Pause => Event::Pause,
            RunControl::Resume => Event::Resume,
            RunControl::Stop => Event::Stop,
        };
        let (run, stream_revision) = self
            .coordinator
            .control(run_id, event, expected_revision)
            .map_err(store_error)?;
        Ok(ControlledRun {
            run,
            stream_revision,
        })
    }

    /// Add a library root. The path must exist, be absolute, and be a
    /// directory; the id must be unused. Adding the first root
    /// enables the library and marks the root dirty so Hook B picks
    /// it up for an initial scan. Blocking file and database work:
    /// handlers run this off the async runtime.
    pub fn add_root(
        &self,
        id: Option<String>,
        path: String,
        policy: EffectivePolicy,
    ) -> Result<(LibraryRoot, String), ServiceError> {
        let dir =
            crate::policy::clean_absolute(&path).ok_or_else(|| ServiceError::InvalidInput {
                message: "Root path must be absolute".to_owned(),
            })?;
        let meta = std::fs::symlink_metadata(&dir).map_err(|_| ServiceError::InvalidInput {
            message: "Root path does not exist".to_owned(),
        })?;
        if !meta.file_type().is_dir() {
            return Err(ServiceError::InvalidInput {
                message: "Root path is not a directory".to_owned(),
            });
        }
        let id = id.unwrap_or_else(|| self.core.ids.new_id());
        if id.is_empty() || id.contains('/') || id.contains('\0') || id.contains("::") {
            return Err(ServiceError::InvalidInput {
                message: "Root id is not a plain name".to_owned(),
            });
        }
        let root = LibraryRoot::new(&id, dir, policy);
        self.settings.add_root(&root)?;
        // The refresh swaps the new root in and marks it dirty, so the
        // supervisor gives it an initial scan.
        let registry = self.core.refresh_registry();
        let revision = registry.fingerprint().to_owned();
        // Open (or reopen) the publish cell under the new root set.
        // A reconcile failure here is a 409: the root is registered
        // but publishing stays closed until recovery passes.
        {
            let mut cell = self
                .core
                .publish
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let session = cell.session(&registry);
            cell.refresh_to(session, &self.core.root_dirs)
                .map_err(publish_error)?;
        }
        Ok((root, revision))
    }

    /// Run detail plus discovered files (bounded to the latest 500).
    pub fn run_detail(
        &self,
        run_id: &str,
    ) -> Result<(ScanRun, Vec<ScanScope>, Vec<ScanInventoryItem>), ServiceError> {
        let (run, scopes, _) = self.coordinator.snapshot(run_id).map_err(store_error)?;
        let files = self
            .scan_store
            .inventory_for_run(run_id, RUN_DETAIL_FILES)
            .map_err(store_error)?;
        Ok((run, scopes, files))
    }

    /// Configured library folders currently held back by the mass-missing guard,
    /// together with the current policy revision. Blocking.
    pub fn held_scopes(&self) -> Result<(String, Vec<HeldScopeSummary>), ServiceError> {
        let settings = self
            .settings
            .library
            .get()
            .map_err(|error| ServiceError::internal(&error))?;
        let policy_revision = crate::policy::stored_revision(&settings);
        let rows = self.scan_store.list_held_scopes().map_err(store_error)?;
        let summaries = rows
            .into_iter()
            .filter_map(|row| {
                let root = settings
                    .library_roots
                    .iter()
                    .find(|root| root.id == row.root_id)?;
                let folder_path = if row.relative_path == "." {
                    root.path.clone()
                } else {
                    Path::new(&root.path)
                        .join(&row.relative_path)
                        .to_string_lossy()
                        .into_owned()
                };
                let kind = if row.relative_path == "." {
                    HeldScopeKind::Root
                } else if row.is_mount {
                    HeldScopeKind::Mount
                } else {
                    HeldScopeKind::Folder
                };
                Some(HeldScopeSummary {
                    root_id: row.root_id,
                    root_label: root.label.clone(),
                    root_path: root.path.clone(),
                    relative_path: row.relative_path,
                    folder_path,
                    kind,
                    held_at: row.held_at,
                    missing_count: row.missing_count,
                    guard_total_count: row.guard_total_count,
                    indexed_count: row.indexed_count,
                })
            })
            .collect();
        Ok((policy_revision, summaries))
    }

    /// Confirm one or more held-back folders as intentionally deleted and
    /// schedule a scan to mark their vanished files missing. Blocking.
    pub fn confirm_held_scopes(
        &self,
        targets: &[(String, String)],
        expected_policy_revision: &str,
        user_id: &str,
    ) -> Result<ScanRequestResult, ServiceError> {
        let deduped: BTreeSet<(String, String)> = targets.iter().cloned().collect();
        if deduped.is_empty() {
            return Err(ServiceError::InvalidInput {
                message: "Select at least one held folder to confirm.".to_owned(),
            });
        }
        for (_, relative_path) in &deduped {
            if !is_plain_relative(relative_path) {
                return Err(ServiceError::InvalidInput {
                    message: "Invalid held folder path.".to_owned(),
                });
            }
        }
        let (_settings, registry) = self.guarded_registry(Some(expected_policy_revision))?;
        if !registry.enabled() {
            return Err(request_error(ScanRequestError::Disabled));
        }

        let mut candidates: Vec<ScanScope> = Vec::with_capacity(deduped.len());
        let confirmed_targets: Vec<(String, String)> = deduped.into_iter().collect();
        for (root_id, relative_path) in &confirmed_targets {
            let root = registry
                .resolve(root_id)
                .ok_or_else(|| ServiceError::InvalidInput {
                    message: "One or more selected library folders no longer exist.".to_owned(),
                })?;
            // Deleted sub-mount / sub-folder fallback: when a sub-folder no longer
            // exists on disk (without following links) while its root is still a
            // real directory, walk the root so the walk succeeds cleanly, while
            // confirming only the requested sub-folder.
            let schedule_rel = if relative_path != "." {
                let target_path = root.path.join(relative_path);
                let target_not_found = std::fs::symlink_metadata(&target_path)
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
                let root_is_dir = std::fs::metadata(&root.path).is_ok_and(|meta| meta.is_dir());
                if target_not_found && root_is_dir {
                    ".".to_owned()
                } else {
                    relative_path.clone()
                }
            } else {
                ".".to_owned()
            };
            let effective_policy = if schedule_rel == "." {
                root.policy
            } else {
                root.policy_for(&root.path.join(&schedule_rel))
            };
            candidates.push(ScanScope {
                root_id: root.id.clone(),
                scope_id: (schedule_rel == ".").then(|| root.id.clone()),
                relative_path: schedule_rel,
                root_path: Some(root.path.to_string_lossy().into_owned()),
                effective_policy,
                policy_revision: registry.fingerprint().to_owned(),
                estimated_count: None,
            });
        }
        // Collapse scheduled scopes per root so parent scopes absorb duplicates
        // or descendants (e.g. two deleted sub-mounts both falling back to `.`).
        candidates.sort_by(|left, right| {
            (
                left.root_id.as_str(),
                scope_depth(&left.relative_path),
                left.relative_path.as_str(),
            )
                .cmp(&(
                    right.root_id.as_str(),
                    scope_depth(&right.relative_path),
                    right.relative_path.as_str(),
                ))
        });
        let mut scopes: Vec<ScanScope> = Vec::new();
        for candidate in candidates {
            let covered = scopes.iter().any(|kept| {
                kept.root_id == candidate.root_id
                    && scope_covers_path(&kept.relative_path, &candidate.relative_path)
            });
            if !covered {
                scopes.push(candidate);
            }
        }

        self.coordinator
            .request_confirmed_run(
                &ScanRequest {
                    kind: ScanKind::Incremental,
                    trigger: ScanTrigger::Manual,
                    scopes,
                    requested_by_user_id: Some(user_id.to_owned()),
                    policy_revision: registry.fingerprint().to_owned(),
                },
                &confirmed_targets,
            )
            .map_err(request_error)
    }
}

fn is_plain_relative(path: &str) -> bool {
    if path == "." {
        return true;
    }
    if path.is_empty()
        || path.starts_with('/')
        || path.ends_with('/')
        || path.contains('\\')
        || path.contains("//")
        || path.contains('\0')
    {
        return false;
    }
    path.split('/')
        .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

fn scope_depth(relative_path: &str) -> usize {
    if relative_path == "." {
        0
    } else {
        relative_path
            .split('/')
            .filter(|part| !part.is_empty())
            .count()
    }
}
