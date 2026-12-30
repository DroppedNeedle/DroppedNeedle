//! Background worker loop, startup recovery, root dirtying, and apply scheduling.

use droppedneedle_kernel::db::Lane;

use super::super::fill_in::Filled;
use super::super::models::{JobMode, ManagementError};
use super::super::store::{self, Snapshot};
use super::super::takeover;
use super::{Management, WAITING_ON_RECOVERY, profile_run};
use crate::jobs::{self, ManagementPhase, OperationKind, OperationState};
use crate::publish::JournalStore;

/// Bounded exponential backoff (in seconds) when every remaining album in an
/// applying job is waiting on unsettled publish recovery.
const RECOVERY_BACKOFF_SECS: [f64; 4] = [5.0, 15.0, 30.0, 60.0];

impl Management {
    // -----------------------------------------------------------------
    // The worker.
    // -----------------------------------------------------------------

    /// Requeue every management job an earlier process left running, with
    /// the album it was writing. The loop's first turn calls this.
    /// Blocking.
    pub fn recover_at_start(&self) -> Result<u64, ManagementError> {
        let now = self.parts.clock.now_secs();
        let recovered = self.parts.db.write_blocking(
            Lane::Background,
            "management.recover_at_start",
            |tx| {
                Ok::<_, ManagementError>(jobs::recover_at_start(
                    tx,
                    OperationKind::LibraryManagement,
                    now,
                )?)
            },
        )?;
        store::recover_staged_jobs(
            &self.parts.db,
            &self.parts.boot_id,
            &self.parts.active_staged,
            now,
        )?;
        Ok(recovered)
    }

    /// Settle orphaned or unguarded staging cursors without touching running
    /// jobs. Called when an in-process multi-chunk operation exits unsettled.
    pub fn recover_staged(&self) -> Result<(), ManagementError> {
        let now = self.parts.clock.now_secs();
        store::recover_staged_jobs(
            &self.parts.db,
            &self.parts.boot_id,
            &self.parts.active_staged,
            now,
        )
    }

    /// Requeue the management jobs whose worker vanished, then claim and
    /// run the next queued one under `worker`, never while the library is
    /// switched off. Planning yields while any scan runs; applying yields
    /// only when a scan touches the album's own roots. True when a job was
    /// worked on. Blocking.
    pub fn run_next(&self, worker: &str) -> Result<bool, ManagementError> {
        if self.library_off() {
            return Ok(false);
        }
        let now = self.parts.clock.now_secs();
        let Some((job_id, phase)) =
            self.parts
                .db
                .write_blocking(Lane::Background, "management.claim", |tx| {
                    let Some(job) = jobs::claim(tx, OperationKind::LibraryManagement, worker, now)?
                    else {
                        return Ok::<_, ManagementError>(None);
                    };
                    let phase = store::phase(tx, &job.id)?;
                    Ok(Some((job.id, phase)))
                })?
        else {
            return Ok(false);
        };
        let outcome: Result<bool, ManagementError> = match phase {
            Some(ManagementPhase::Planning) => {
                if !self.parts.coordinator.current().is_empty() {
                    self.parts.db.write_blocking(
                        Lane::Background,
                        "management.plan_release_for_scan",
                        |tx| {
                            Ok::<_, ManagementError>(jobs::release(
                                tx,
                                &job_id,
                                worker,
                                self.parts.clock.now_secs(),
                            )?)
                        },
                    )?;
                    return Ok(false);
                }
                self.plan(&job_id, worker).map(|()| true)
            }
            Some(
                ManagementPhase::Applying | ManagementPhase::Undoing | ManagementPhase::Restoring,
            ) => self.apply_work(&job_id, worker),
            Some(ManagementPhase::Ready) => {
                tracing::error!(
                    job_id,
                    "refusing to run management job in Ready phase; returning to Ready"
                );
                if let Err(error) = self.parts.db.write_blocking(
                    Lane::Background,
                    "management.return_ready",
                    |tx| {
                        Ok::<_, ManagementError>(jobs::park_ready(
                            tx,
                            &job_id,
                            worker,
                            self.parts.clock.now_secs(),
                        )?)
                    },
                ) {
                    tracing::warn!(%error, job_id, "failed to return Ready management job");
                }
                return Ok(false);
            }
            Some(ManagementPhase::Complete) => {
                tracing::error!(job_id, "refusing to run management job in Complete phase");
                let _ = self.parts.db.write_blocking(
                    Lane::Background,
                    "management.refuse_complete_phase",
                    |tx| {
                        Ok::<_, ManagementError>(jobs::finish(
                            tx,
                            &job_id,
                            worker,
                            OperationState::Succeeded,
                            "ALREADY_COMPLETE",
                            jobs::Tally::AsCounted,
                            self.parts.clock.now_secs(),
                        )?)
                    },
                );
                return Ok(false);
            }
            None => {
                tracing::error!(job_id, "refusing to run management job with no phase");
                let _ = self.parts.db.write_blocking(
                    Lane::Background,
                    "management.refuse_missing_phase",
                    |tx| {
                        Ok::<_, ManagementError>(jobs::finish(
                            tx,
                            &job_id,
                            worker,
                            OperationState::Failed,
                            "MISSING_SNAPSHOT",
                            jobs::Tally::AsCounted,
                            self.parts.clock.now_secs(),
                        )?)
                    },
                );
                return Ok(false);
            }
        };
        match outcome {
            Ok(worked) => Ok(worked),
            // Waiting is not the job's fault (a busy database, or no recycle
            // bin known yet): it goes back to the queue as it stood, as at a
            // shutdown, with why it waits on its work, and the worker waits
            // before it takes it again. A put-back that fails leaves it to
            // its lease.
            Err(error @ (ManagementError::Busy(_) | ManagementError::BinsUnknown(_))) => {
                let cause = match &error {
                    ManagementError::Busy(cause) => {
                        tracing::warn!(job_id, "management job waits: {cause}");
                        cause.clone()
                    }
                    other => {
                        tracing::debug!(job_id, "management job waits: {other}");
                        other.to_string()
                    }
                };
                let released =
                    self.parts
                        .db
                        .write_blocking(Lane::Background, "management.release", |tx| {
                            let now = self.parts.clock.now_secs();
                            Ok::<_, ManagementError>(jobs::release_until(
                                tx,
                                &job_id,
                                worker,
                                now,
                                Some(&cause),
                                now,
                            )?)
                        });
                if let Err(error) = released {
                    tracing::warn!(%error, job_id, "management job not put back; its lease brings it back");
                }
                Err(error)
            }
            Err(error) => {
                tracing::error!(%error, job_id, "management job failed");
                self.clear_recovery_defers(&job_id);
                self.parts
                    .db
                    .write_blocking(Lane::Background, "management.fail_job", |tx| {
                        Ok::<_, ManagementError>(store::fail_job(
                            tx,
                            &job_id,
                            worker,
                            "MANAGEMENT_FAILED",
                            self.parts.clock.now_secs(),
                        )?)
                    })?;
                if phase != Some(ManagementPhase::Planning) {
                    self.scan_written_roots(&job_id);
                }
                Ok(true)
            }
        }
    }

    /// Honour a pause, a stop, or a server shutdown. True when the job
    /// left `running` (or went back to the queue) and the step must end.
    pub(super) fn checkpoint(&self, job_id: &str, worker: &str) -> Result<bool, ManagementError> {
        if self
            .shutdown
            .as_ref()
            .is_some_and(|shutdown| shutdown.is_cancelled())
        {
            self.parts
                .db
                .write_blocking(Lane::Background, "management.release", |tx| {
                    Ok::<_, ManagementError>(jobs::release(
                        tx,
                        job_id,
                        worker,
                        self.parts.clock.now_secs(),
                    )?)
                })?;
            return Ok(true);
        }
        self.parts
            .db
            .write_blocking(Lane::Background, "management.checkpoint", |tx| {
                Ok(jobs::checkpoint(tx, job_id, worker, self.parts.clock.now_secs())?.is_some())
            })
    }

    /// Mark dirty the roots of bundles in `job_id` that still need a scan:
    /// either cleanup stayed unsettled (`state != Cleaned`), or any non-adopted
    /// audio row was left unsynced (manual tag edit, undo, externally edited
    /// source, or unreadable operation JSON). Cleanly settled `from_match`
    /// bundles and pure moves already refreshed `local_tracks` inline and
    /// patched the folder watcher after cleanup.
    fn scan_unsettled_written_roots(&self, job_id: &str) {
        let roots = self.parts.db.read_long(
            "management.unsettled_written_roots",
            &droppedneedle_kernel::db::CancelFlag::never(),
            |conn| {
                let mut roots = std::collections::BTreeSet::new();
                for (_, bundle_id) in store::applied_bundles(conn, job_id)? {
                    let journals = JournalStore::new(conn)
                        .bundle(&bundle_id)
                        .map_err(|error| ManagementError::Store(error.to_string()))?;
                    let all_roots_marked = journals.iter().all(|journal| {
                        roots.contains(&journal.dest_root)
                            && journal
                                .source
                                .as_ref()
                                .is_none_or(|(root, _)| roots.contains(root))
                    });
                    if all_roots_marked {
                        continue;
                    }
                    let unsettled = journals
                        .iter()
                        .any(|journal| journal.state != crate::publish::JournalState::Cleaned);
                    let needs_rescan = unsettled
                        || crate::publish::planner::recorded_bundle_has_unsynced_audio(
                            conn, &bundle_id, &journals,
                        );
                    if !needs_rescan {
                        continue;
                    }
                    for journal in journals {
                        roots.insert(journal.dest_root);
                        if let Some((root, _)) = journal.source {
                            roots.insert(root);
                        }
                    }
                }
                Ok::<_, ManagementError>(roots)
            },
        );
        match roots {
            Ok(roots) if roots.is_empty() => {}
            Ok(roots) => {
                for root in &roots {
                    self.parts.core.dirty.mark(root);
                }
                self.parts.wakeups.notify("scan");
            }
            Err(error) => {
                tracing::warn!(%error, job_id, "unsettled written folders unreadable; the next scan reads them");
            }
        }
    }

    /// Have the scan read every library folder a failed run's published albums
    /// wrote in, so nothing left partial waits for the watcher.
    fn scan_written_roots(&self, job_id: &str) {
        // One snapshot, so the bundles and their journals agree.
        let roots = self.parts.db.read_long(
            "management.written_roots",
            &droppedneedle_kernel::db::CancelFlag::never(),
            |conn| {
                let mut roots = std::collections::BTreeSet::new();
                for (_, bundle_id) in store::applied_bundles(conn, job_id)? {
                    let journals = JournalStore::new(conn)
                        .bundle(&bundle_id)
                        .map_err(|error| ManagementError::Store(error.to_string()))?;
                    for journal in journals {
                        roots.insert(journal.dest_root);
                        if let Some((root, _)) = journal.source {
                            roots.insert(root);
                        }
                    }
                }
                Ok::<_, ManagementError>(roots)
            },
        );
        match roots {
            Ok(roots) if roots.is_empty() => {}
            Ok(roots) => {
                for root in &roots {
                    self.parts.core.dirty.mark(root);
                }
                self.parts.wakeups.notify("scan");
            }
            Err(error) => {
                tracing::warn!(%error, job_id, "written folders unreadable; the next scan reads them");
            }
        }
    }

    pub(in crate::management) fn heartbeat(
        &self,
        job_id: &str,
        worker: &str,
    ) -> Result<bool, ManagementError> {
        self.parts
            .db
            .write_blocking(Lane::Background, "management.heartbeat", |conn| {
                Ok(jobs::heartbeat(
                    conn,
                    job_id,
                    worker,
                    self.parts.clock.now_secs(),
                )?)
            })
    }

    /// Write the queued albums of an applying job one at a time. A scan
    /// that starts in between, or the library being switched off, hands
    /// the job back to the queue until that is over. An album waiting on
    /// unsettled publish recovery is skipped in favour of independent
    /// albums; when only unsettled albums remain, the job yields with
    /// bounded exponential backoff until recovery wakes it.
    /// Run the applying work items of `job_id`. Returns `Ok(true)` when work
    /// ran or the job finished, and `Ok(false)` when the job yielded without
    /// progress (e.g. a scan is active on the next album's roots or the
    /// library switched off), so the caller rests instead of busy-spinning.
    fn apply_work(&self, job_id: &str, worker: &str) -> Result<bool, ManagementError> {
        let snapshot = self.snapshot(job_id)?;
        let undo = snapshot.job_mode().is_some_and(JobMode::restores);
        let whole_profile = profile_run(&snapshot);
        let mut fill_in = self.fill_in_run(&snapshot)?;
        let mut min_ordinal: i64 = 0;
        let mut deferred_any = false;
        let mut worked_any = false;
        loop {
            if let Some(progress) = self.apply_halted(job_id, worker, worked_any)? {
                return Ok(progress);
            }
            let now = self.parts.clock.now_secs();
            let Some(ordinal) =
                self.parts
                    .db
                    .write_blocking(Lane::Background, "management.claim_work", |tx| {
                        Ok::<_, ManagementError>(jobs::claim_work_from(
                            tx,
                            job_id,
                            min_ordinal,
                            now,
                        )?)
                    })?
            else {
                if deferred_any {
                    // No other runnable album remains in this job: back off
                    // rather than busy-spinning while recovery settles.
                    let backoff = self.next_recovery_backoff(job_id, worked_any);
                    self.parts.db.write_blocking(
                        Lane::Background,
                        "management.apply_work_yield",
                        |tx| {
                            let now = self.parts.clock.now_secs();
                            Ok::<_, ManagementError>(jobs::release_until(
                                tx,
                                job_id,
                                worker,
                                now + backoff,
                                Some(WAITING_ON_RECOVERY),
                                now,
                            )?)
                        },
                    )?;
                    return Ok(true);
                }
                self.clear_recovery_defers(job_id);
                let refreshes = self.refresh_targets(&snapshot);
                self.parts.db.write_blocking(
                    Lane::Background,
                    "management.finish_apply",
                    |tx| {
                        if store::finish_apply(tx, job_id, worker, self.parts.clock.now_secs())? {
                            self.queue_refreshes(tx, job_id, &refreshes)?;
                        }
                        Ok::<_, ManagementError>(())
                    },
                )?;
                self.scan_unsettled_written_roots(job_id);
                return Ok(true);
            };
            if self.yield_to_scan(&snapshot, ordinal, worker)? {
                return Ok(false);
            }
            // The lookups can take minutes: what stops a run is seen again
            // before the album is written.
            let mut left_out = None;
            if let Some(run) = fill_in.as_mut() {
                match self.fill_in(run, &snapshot, ordinal, worker)? {
                    // The checkpoint sees the job is no longer held.
                    Filled::LeaseLost => {
                        return Ok(self
                            .apply_halted(job_id, worker, worked_any)?
                            .unwrap_or(worked_any));
                    }
                    Filled::Done {
                        looked,
                        left_out: note,
                    } => {
                        if looked {
                            if let Some(progress) = self.apply_halted(job_id, worker, worked_any)? {
                                return Ok(progress);
                            }
                            if self.yield_to_scan(&snapshot, ordinal, worker)? {
                                return Ok(false);
                            }
                        }
                        left_out = note;
                    }
                }
            }
            let Some((failure, bundle_id, mut result)) =
                self.apply_album(&snapshot, ordinal, undo)?
            else {
                // The album's earlier publish is not settled yet: put this
                // album back as waiting on recovery and check whether later
                // independent albums in the job can still proceed.
                self.parts
                    .db
                    .write_blocking(Lane::Background, "management.defer_work", |tx| {
                        let now = self.parts.clock.now_secs();
                        jobs::defer_running_work(tx, job_id, WAITING_ON_RECOVERY, now)?;
                        jobs::heartbeat(tx, job_id, worker, now)?;
                        Ok::<_, ManagementError>(())
                    })?;
                deferred_any = true;
                min_ordinal = ordinal.saturating_add(1);
                continue;
            };
            worked_any = true;
            self.clear_recovery_defers(job_id);
            if failure.is_none()
                && let Some(note) = left_out
                && let Some(result) = result.as_object_mut()
            {
                let warnings = result
                    .entry("warnings")
                    .or_insert_with(|| serde_json::Value::Array(Vec::new()));
                if let Some(warnings) = warnings.as_array_mut() {
                    warnings.push(note.into());
                }
                let count = result
                    .get("warning_count")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                result.insert("warning_count".to_owned(), (count + 1).into());
            }
            if failure.is_none()
                && let Some(extra) = self.after_album(&snapshot, ordinal)
                && let (Some(result), serde_json::Value::Object(extra)) =
                    (result.as_object_mut(), extra)
            {
                result.extend(extra);
            }
            if failure.is_none() && whole_profile {
                let before = self.record_applied(job_id, ordinal, &bundle_id)?;
                if !before.is_empty()
                    && let Some(result) = result.as_object_mut()
                {
                    result.insert("records_before".to_owned(), before.into());
                }
            }
            // An undo of a profile run gives back the records that run
            // replaced, with the bytes from before it.
            if failure.is_none()
                && snapshot.job_mode() == Some(JobMode::Undo)
                && let Some(source) = snapshot.linked_job_id.as_deref()
            {
                self.restore_replaced(source, ordinal)?;
            }
            self.parts
                .db
                .write_blocking(Lane::Background, "management.finish_work", |tx| {
                    let now = self.parts.clock.now_secs();
                    store::finish_work(tx, job_id, ordinal, failure.as_ref(), &result, now)?;
                    jobs::heartbeat(tx, job_id, worker, now)?;
                    Ok::<_, ManagementError>(())
                })?;
        }
    }

    /// Whether an applying run stops before its next album: `Some` with
    /// what it returns after a pause, a stop, a lost lease or the library
    /// being switched off.
    fn apply_halted(
        &self,
        job_id: &str,
        worker: &str,
        worked_any: bool,
    ) -> Result<Option<bool>, ManagementError> {
        if self.checkpoint(job_id, worker)? {
            self.clear_recovery_defers(job_id);
            self.scan_unsettled_written_roots(job_id);
            return Ok(Some(worked_any));
        }
        if self.library_off() {
            self.parts.db.write_blocking(
                Lane::Background,
                "management.apply_work_release",
                |tx| {
                    Ok::<_, ManagementError>(jobs::release(
                        tx,
                        job_id,
                        worker,
                        self.parts.clock.now_secs(),
                    )?)
                },
            )?;
            return Ok(Some(false));
        }
        Ok(None)
    }

    /// Hand the job back while a scan is active or queued on one of album
    /// `ordinal`'s own source or destination folders. True when it did.
    fn yield_to_scan(
        &self,
        snapshot: &Snapshot,
        ordinal: i64,
        worker: &str,
    ) -> Result<bool, ManagementError> {
        let job_id = snapshot.job.id.as_str();
        let album_roots = self
            .parts
            .db
            .read_blocking("management.album_roots", |conn| {
                let mut roots = Vec::new();
                for item in store::bundle_items(conn, job_id, ordinal)? {
                    if !item.source_root.is_empty() {
                        roots.push(item.source_root);
                    }
                    if let Some(dest) = item.dest_root
                        && !dest.is_empty()
                    {
                        roots.push(dest);
                    }
                }
                if let Some(target) = &snapshot.target_root_id
                    && !target.is_empty()
                {
                    roots.push(target.clone());
                }
                roots.sort();
                roots.dedup();
                Ok::<_, ManagementError>(roots)
            })?;
        let root_scanning = !album_roots.is_empty()
            && (self.parts.core.root_activity.is_scanning_any(&album_roots)
                || match self.parts.coordinator.current_scan_roots() {
                    Ok(roots) => roots
                        .iter()
                        .any(|root| album_roots.iter().any(|album_root| album_root == root)),
                    Err(error) => {
                        tracing::warn!(
                            %error,
                            job_id,
                            "active scan roots unreadable; yielding management job"
                        );
                        true
                    }
                });
        if root_scanning {
            self.parts.db.write_blocking(
                Lane::Background,
                "management.apply_work_release",
                |tx| {
                    Ok::<_, ManagementError>(jobs::release(
                        tx,
                        job_id,
                        worker,
                        self.parts.clock.now_secs(),
                    )?)
                },
            )?;
        }
        Ok(root_scanning)
    }

    fn next_recovery_backoff(&self, job_id: &str, reset: bool) -> f64 {
        let mut defers = self
            .parts
            .recovery_defers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let attempt = if reset {
            0
        } else {
            defers.get(job_id).copied().unwrap_or(0)
        };
        let delay = RECOVERY_BACKOFF_SECS[attempt.min(RECOVERY_BACKOFF_SECS.len() - 1)];
        defers.insert(job_id.to_owned(), attempt.saturating_add(1));
        delay
    }

    fn clear_recovery_defers(&self, job_id: &str) {
        self.parts
            .recovery_defers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(job_id);
    }

    /// Record the bytes a profile run placed for one album as the app's
    /// (see [`takeover::record_applied`]). Runs again with the album when
    /// a crash came between the commit and here.
    fn record_applied(
        &self,
        job_id: &str,
        ordinal: i64,
        bundle_id: &str,
    ) -> Result<serde_json::Map<String, serde_json::Value>, ManagementError> {
        let written: std::collections::HashSet<String> = self
            .parts
            .db
            .read_blocking("management.record_applied_bundle_items", |conn| {
                Ok::<_, ManagementError>(store::bundle_items(conn, job_id, ordinal)?)
            })?
            .into_iter()
            .filter(|item| item.desired.plan.is_some() && item.eligibility.writes())
            .filter_map(|item| item.track_id)
            .collect();
        let placed: Vec<(String, String)> = self
            .parts
            .db
            .read_blocking("management.applied_bundle", |conn| {
                JournalStore::new(conn)
                    .bundle(bundle_id)
                    .map_err(|error| ManagementError::Store(error.to_string()))
            })?
            .into_iter()
            .filter_map(|journal| Some((journal.track_id?, journal.staged_sha256)))
            .filter(|(track_id, _)| written.contains(track_id))
            .collect();
        self.parts
            .db
            .write_blocking(Lane::Background, "management.record_applied", |tx| {
                Ok(takeover::record_applied(tx, job_id, ordinal, &placed)?)
            })
    }
}
