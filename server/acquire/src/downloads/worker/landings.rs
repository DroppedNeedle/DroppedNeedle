//! Landings off the worker pass.
//!
//! A finished transfer's import can take minutes (a large album is read,
//! matched, copied, tagged and published), so it never runs inside a
//! pass: a poll round starts it on its own task and moves on, and the
//! worker pass resumes one left `processing`. A per-task in-flight set
//! keeps polls and the enqueue pass off a task while its landing runs,
//! and a reimport goes through the same path, so a reimport and a pass can
//! never land one task twice. At shutdown the landing list closes: no
//! slot is claimed and no landing starts after that, and a task left
//! `processing` resumes on the next start.
//!
//! The outcome settles the task: a
//! complete import completes it; held files, or tracks still missing,
//! blocklist this source and fail over to the next candidate (which is
//! asked only for the missing tracks); held or partial is the final word
//! only once the candidates run out. A single found only as its album's
//! track is held at once.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex};

use super::{Attempt, DownloadWorker, Pass, handled_count};
use crate::downloads::quarantine::QuarantineReason;
use crate::downloads::sources::{
    DownloadSource, SoulseekScope, SourceError, SourceHandle, soulseek_scopes,
    soulseek_scopes_conflict,
};
use crate::downloads::state::{AttemptState, TaskStatus};
use crate::downloads::store::{AttemptRow, ReimportStart, StoreError, TaskOutcome, TaskRow};
use crate::landing::specs::Disposition;
use crate::landing::{LandingReport, LandingResult};
use crate::reason::{Reason, ReasonKind};

/// The outcome a reason records when its own sentence is the log text.
fn said(reason: Reason) -> TaskOutcome<'static> {
    TaskOutcome::new(reason, reason.message())
}

/// The outcome of a landing whose source could not hand over its files. A
/// refusal that settles the matter keeps its own reason (another task
/// holding the files is `AlreadyDownloading`, which blames nothing). Any
/// other failure is `FilesUnlisted`: the reasons the sources give for a
/// refused poll or enqueue would misread here.
fn not_landed(error: &SourceError) -> TaskOutcome<'_> {
    match error {
        SourceError::Rejected { reason, detail } if reason.kind() == ReasonKind::Settled => {
            TaskOutcome::new(*reason, detail)
        }
        _ => said(Reason::FilesUnlisted),
    }
}

/// Passes a landing may wait on files that are not ready before the task
/// fails (about five minutes at the 30-second cadence of the worker pass,
/// which resumes waiting landings).
const MAX_LANDING_WAITS: u32 = 10;

/// The landings started so far, and whether new ones may still start.
#[derive(Default)]
pub(super) struct Landings {
    /// Set once at shutdown: nothing claims a slot or starts after it.
    closed: bool,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

/// Why a reimport could not run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReimportError {
    /// Imports or the task's download client are not set up.
    Unavailable(String),
    /// Shutdown closed landings before the reimport could start.
    Busy(String),
    /// The journal could not be read or written.
    Journal(String),
}

/// One task's place in the in-flight map, given back when dropped (also
/// when a landing task panics).
pub(super) struct InFlight {
    map: Arc<Mutex<HashMap<String, Vec<SoulseekScope>>>>,
    task_id: String,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        if let Ok(mut map) = self.map.lock() {
            map.remove(&self.task_id);
        }
    }
}

/// Where a landing came from: the poll pass (which can fail over and
/// wait) or a reimport (which settles on the spot).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Origin {
    Poll,
    Reimport { was_partial: bool },
}

impl DownloadWorker {
    /// Whether a landing runs for this task right now.
    pub(super) fn landing_in_flight(&self, task_id: &str) -> bool {
        self.in_flight
            .lock()
            .map(|map| map.contains_key(task_id))
            .unwrap_or(true)
    }

    /// Whether any other in-flight landing currently holds a Soulseek scope
    /// conflicting with `scopes`. Fails closed if the mutex is poisoned.
    pub(super) fn in_flight_soulseek_conflict(
        &self,
        exclude_task_id: &str,
        scopes: &[SoulseekScope],
    ) -> bool {
        let Ok(map) = self.in_flight.lock() else {
            return true;
        };
        map.iter().any(|(task_id, other_scopes)| {
            task_id != exclude_task_id && soulseek_scopes_conflict(scopes, other_scopes)
        })
    }

    /// Take the task's in-flight slot; `None` when a landing holds it or
    /// the landing list closed, so nothing moves a task to `processing`
    /// after shutdown began.
    pub(super) fn claim(&self, task_id: &str, handle: Option<&SourceHandle>) -> Option<InFlight> {
        if self.lock_landings().closed {
            return None;
        }
        let mut map = self.in_flight.lock().ok()?;
        if map.contains_key(task_id) {
            return None;
        }
        let scopes = handle.map(soulseek_scopes).unwrap_or_default();
        map.insert(task_id.to_owned(), scopes);
        Some(InFlight {
            map: self.in_flight.clone(),
            task_id: task_id.to_owned(),
        })
    }

    fn lock_landings(&self) -> std::sync::MutexGuard<'_, Landings> {
        self.landings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Start no landing from now on (shutdown, tests).
    pub fn close_landings(&self) {
        self.lock_landings().closed = true;
    }

    /// Await every landing started so far (shutdown, tests).
    pub async fn wait_for_landings(&self) {
        loop {
            let pending = std::mem::take(&mut self.lock_landings().tasks);
            if pending.is_empty() {
                return;
            }
            for task in pending {
                if let Err(error) = task.await {
                    tracing::warn!(%error, "landing task ended abnormally");
                }
            }
        }
    }

    /// Resume every landing left `processing` (deferred, or cut off by a
    /// restart), and wake the poll job while anything downloads (the
    /// library may be back, or a pass moved a task back to downloading).
    /// One read lists the live tasks with their attempts; the landing
    /// waits of attempts no longer live are dropped.
    pub(super) async fn resume_pass(self: &Arc<Self>, pass: &Pass) {
        let Some((tasks, mut attempts)) = self
            .live_view(&[TaskStatus::Downloading, TaskStatus::Processing])
            .await
        else {
            return;
        };
        if let Ok(mut waits) = self.landing_waits.lock() {
            let live: HashSet<&str> = attempts
                .values()
                .flatten()
                .map(|attempt| attempt.row.id.as_str())
                .collect();
            waits.retain(|attempt_id, _| live.contains(attempt_id.as_str()));
        }
        let mut downloading = false;
        for task in &tasks {
            if task.status == TaskStatus::Downloading {
                downloading = true;
                continue;
            }
            if self.landing_in_flight(&task.id) {
                continue;
            }
            // The pass listed its tasks before resuming any of them; a
            // landing that settled since then must not be resumed again.
            let task = match self.journal.read_task(&task.id).await {
                Ok(Some(fresh)) if fresh.status == TaskStatus::Processing => fresh,
                Ok(_) => continue,
                Err(error) => {
                    tracing::warn!(task_id = %task.id, %error, "task re-read failed; resume skipped");
                    continue;
                }
            };
            let attempts = attempts.remove(&task.id).unwrap_or_default();
            if !self.resume_landing(pass, &task, &attempts).await {
                // No handle-bearing attempt exists at all: back to queued
                // for a fresh enqueue.
                let (task_id, now) = (task.id.clone(), pass.now);
                self.step("downloads.requeue", move |store| {
                    store.transition_task(&task_id, TaskStatus::Queued, now, None)
                })
                .await;
            }
        }
        if downloading {
            self.wake_poll();
        }
    }

    /// A finished transfer: the task shows `processing`, an `acquiring`
    /// attempt advances to `in_use` in the same transaction, and its landing
    /// starts on its own task.
    pub(super) async fn start_landing(
        self: &Arc<Self>,
        task: &TaskRow,
        attempt: &AttemptRow,
        source: &Arc<dyn DownloadSource>,
        handle: &SourceHandle,
        now: f64,
    ) {
        let Some(slot) = self.claim(&task.id, Some(handle)) else {
            return;
        };
        let need_task = task.status != TaskStatus::Processing;
        let need_attempt = attempt.state == AttemptState::Acquiring;
        let attempt = if need_task || need_attempt {
            let task_id = task.id.clone();
            let attempt_id = attempt.id.clone();
            let revision = attempt.row_revision;
            let fallback = attempt.clone();
            let Some(refreshed) = self
                .step("downloads.processing", move |store| {
                    if need_task {
                        store.transition_task(&task_id, TaskStatus::Processing, now, None)?;
                    }
                    if need_attempt {
                        store
                            .transition_attempt(
                                &attempt_id,
                                revision,
                                AttemptState::InUse,
                                now,
                                None,
                                None,
                                false,
                            )?
                            .ok_or_else(|| {
                                StoreError::InvalidTransition(format!(
                                    "attempt {attempt_id} changed before landing started"
                                ))
                            })
                    } else {
                        Ok(fallback)
                    }
                })
                .await
            else {
                return;
            };
            refreshed
        } else {
            attempt.clone()
        };
        let mut task = task.clone();
        task.status = TaskStatus::Processing;
        self.spawn_landing(
            slot,
            task,
            attempt,
            source.clone(),
            handle.clone(),
            Origin::Poll,
        );
    }

    /// A task left `processing` (deferred landing or interrupted by a restart):
    /// resume landing from its handle-bearing attempt without polling the
    /// download client again. Returns `false` strictly when no handle-bearing
    /// attempt exists at all.
    pub(super) async fn resume_landing(
        self: &Arc<Self>,
        pass: &Pass,
        task: &TaskRow,
        attempts: &[Attempt],
    ) -> bool {
        let Some(attempt) = processing_attempt(attempts) else {
            return false;
        };
        let Some(handle) = attempt.handle.clone() else {
            return false;
        };
        let Some(source) = pass.source_for(&attempt.row.source).cloned() else {
            // Adapter absent (e.g. plugin unloaded or client temporarily
            // unconfigured): leave the task alone in `processing` rather than
            // requeuing an attempt that still owns files on disk.
            return true;
        };
        if pass.library.is_some() {
            // The landing waits for the library folder with the files.
            self.touch_poll(&task.id, pass.now).await;
            return true;
        }
        let Some(slot) = self.claim(&task.id, Some(&handle)) else {
            return true;
        };
        // With the slot held nothing else can land this task; only a task
        // still `processing` is an interrupted landing (one that settled
        // since the pass read it is left alone).
        let task = match self.journal.read_task(&task.id).await {
            Ok(Some(fresh)) if fresh.status == TaskStatus::Processing => fresh,
            Ok(_) => return true,
            Err(error) => {
                tracing::warn!(task_id = %task.id, %error, "task re-read failed; resume skipped");
                return true;
            }
        };
        let attempt_row = if attempt.row.state == AttemptState::Acquiring {
            let attempt_id = attempt.row.id.clone();
            let revision = attempt.row.row_revision;
            let now = pass.now;
            let Some(refreshed) = self
                .step("downloads.processing_promote", move |store| {
                    store
                        .transition_attempt(
                            &attempt_id,
                            revision,
                            AttemptState::InUse,
                            now,
                            None,
                            None,
                            false,
                        )?
                        .ok_or_else(|| {
                            StoreError::InvalidTransition(format!(
                                "attempt {attempt_id} changed before landing resumed"
                            ))
                        })
                })
                .await
            else {
                return true;
            };
            refreshed
        } else {
            attempt.row.clone()
        };
        tracing::info!(task_id = %task.id, "resuming an interrupted landing");
        self.spawn_landing(slot, task, attempt_row, source, handle, Origin::Poll);
        true
    }

    fn spawn_tracked<F>(self: &Arc<Self>, slot: InFlight, future: F) -> bool
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let mut landings = self.lock_landings();
        if landings.closed {
            // Drop `landings` before `slot`, whose Drop locks `in_flight`.
            drop(landings);
            drop(slot);
            return false;
        }
        let join = tokio::spawn(async move {
            let _slot = slot;
            future.await;
        });
        landings.tasks.retain(|task| !task.is_finished());
        landings.tasks.push(join);
        true
    }

    pub(super) fn spawn_landing(
        self: &Arc<Self>,
        slot: InFlight,
        task: TaskRow,
        attempt: AttemptRow,
        source: Arc<dyn DownloadSource>,
        handle: SourceHandle,
        origin: Origin,
    ) {
        let worker = self.clone();
        self.spawn_tracked(slot, async move {
            worker
                .run_landing(&task, &attempt, &source, &handle, origin)
                .await;
        });
    }

    /// One landing, start to settle.
    async fn run_landing(
        &self,
        task: &TaskRow,
        attempt: &AttemptRow,
        source: &Arc<dyn DownloadSource>,
        handle: &SourceHandle,
        origin: Origin,
    ) {
        let landing = self.landing.clone();
        let now = self.now_unix_f64();
        let landed = match source.landed(handle).await {
            Ok(landed) => landed,
            Err(error) => {
                tracing::warn!(task_id = %task.id, %error, "download client could not list the landed files");
                let outcome = not_landed(&error);
                match origin {
                    Origin::Poll => self.wait_or_fail(task, attempt, outcome, now).await,
                    Origin::Reimport { was_partial } => {
                        self.settle_failed(task, attempt, outcome, true, was_partial, now)
                            .await;
                    }
                }
                return;
            }
        };
        let patient = origin == Origin::Poll
            && self.waits(&task.id, &attempt.id).await + 1 < MAX_LANDING_WAITS;
        let report = landing.land(task, Some(&attempt.id), landed, patient).await;
        self.conclude(task, attempt, source, handle, report, origin, now)
            .await;
    }

    /// Settle (or fail over) a task from its landing report.
    #[allow(clippy::too_many_arguments)]
    async fn conclude(
        &self,
        task: &TaskRow,
        attempt: &AttemptRow,
        source: &Arc<dyn DownloadSource>,
        handle: &SourceHandle,
        report: LandingReport,
        origin: Origin,
        now: f64,
    ) {
        let was_partial = matches!(origin, Origin::Reimport { was_partial: true });
        match report.result {
            LandingResult::Imported { complete: true } => {
                self.settle(
                    task,
                    &attempt.id,
                    TaskStatus::Completed,
                    None,
                    report.files_unheld > 0,
                    now,
                )
                .await;
            }
            LandingResult::Imported { complete: false } | LandingResult::Held { .. }
                if report.local_only =>
            {
                // Short only for reasons on our side (a destination already
                // taken, an upgrade waiting): the source did its job, so it
                // is neither blocklisted nor replaced.
                // A task that imported anything before stays partial.
                self.settle_short(task, attempt, &report.result, report.files_unheld > 0, now)
                    .await;
            }
            LandingResult::Held {
                code:
                    Reason::AlbumVersionOnly
                    | Reason::NotChosenEdition
                    | Reason::SuspectTranscode
                    | Reason::LowerDynamicRange
                    | Reason::Corrupt,
                ..
            } => {
                // Only the album's track was found for a single, a pinned
                // edition was held for the person (read-only tags or a manual
                // pick of another edition), or an opt-in forensic / DR check
                // held the batch for human review: stop here without failing
                // over or quarantining the source.
                self.settle_short(task, attempt, &report.result, report.files_unheld > 0, now)
                    .await;
            }
            LandingResult::Held {
                code: Reason::FormatNotListed,
                detail,
            } if origin == Origin::Poll
                && report.files_unheld == 0
                && (report.files_held > 0 || report.format_set_held) =>
            {
                // The album holds a copy, this one or an earlier one, so
                // this source goes as a refused one does and the next one is
                // tried. A copy that could not be held keeps its source.
                self.forget_landing(&attempt.id);
                self.fail_over(
                    now,
                    task,
                    attempt,
                    source,
                    handle,
                    TaskOutcome::new(Reason::FormatNotListed, &detail),
                    Some(QuarantineReason::VerifyFailed),
                )
                .await;
            }
            LandingResult::Held {
                code: Reason::FormatNotListed,
                ..
            } => {
                // Nothing could be held (or some files failed to copy): the
                // files stay where they landed for a person, and the source
                // with them.
                let preserve =
                    report.files_unheld > 0 || (report.files_held == 0 && !report.format_set_held);
                self.settle_short(task, attempt, &report.result, preserve, now)
                    .await;
            }
            LandingResult::Imported { complete: false } | LandingResult::Held { .. } => {
                // A release that finished but did not deliver what was asked
                // is blocklisted, so the next candidate is a different source
                // and a retry does not fetch it again; held rows stay.
                let blocklist = origin == Origin::Poll && report.files_unheld == 0;
                let failovers_left = if blocklist {
                    self.failovers_left(task).await
                } else {
                    None
                };
                let outcome = TaskOutcome::new(
                    Reason::TracksMissing,
                    "the download did not deliver every requested track",
                );
                if failovers_left == Some(true) {
                    self.forget_landing(&attempt.id);
                    self.fail_over(
                        now,
                        task,
                        attempt,
                        source,
                        handle,
                        outcome,
                        Some(QuarantineReason::VerifyFailed),
                    )
                    .await;
                    return;
                }
                let settled = self
                    .settle_short(task, attempt, &report.result, report.files_unheld > 0, now)
                    .await;
                // The last failover is spent: nothing replaces this release,
                // but the retry of a short task must not pick it again. A
                // walk that could not be read blocklists nothing.
                if failovers_left == Some(false) && settled {
                    self.quarantine_failed(
                        task,
                        attempt,
                        handle,
                        QuarantineReason::VerifyFailed,
                        outcome,
                        now,
                    )
                    .await;
                }
            }
            LandingResult::Rejected(rejection) => match (rejection.disposition, origin) {
                (Disposition::Permanent, Origin::Poll) => {
                    self.forget_landing(&attempt.id);
                    self.fail_over(
                        now,
                        task,
                        attempt,
                        source,
                        handle,
                        TaskOutcome::new(rejection.code, &rejection.detail),
                        rejection.quarantine,
                    )
                    .await;
                }
                (_, Origin::Poll)
                    if matches!(
                        rejection.code,
                        Reason::LibraryFolderMissing | Reason::LibraryOff
                    ) =>
                {
                    // The files are fine and the folder may come back by
                    // itself (a share mounting again, the library switched
                    // on): the landing waits without using up its waits and
                    // lands again then.
                    tracing::info!(task_id = %task.id, detail = %rejection.detail, "landing waits for the library");
                    self.touch_poll(&task.id, now).await;
                }
                (Disposition::Outage, Origin::Poll) => {
                    // The landing lands by itself once the service answers.
                    tracing::info!(task_id = %task.id, code = %rejection.code, detail = %rejection.detail, "landing waits out an outage");
                    self.touch_poll(&task.id, now).await;
                }
                (Disposition::Temporary, _) if rejection.code == Reason::JournalUnreadable => {
                    // A busy database never uses up the landing's waits, so
                    // it can never fail the task: the next pass lands again,
                    // a reimport's too (it resumes a task left processing).
                    tracing::info!(task_id = %task.id, detail = %rejection.detail, "landing waits for the database");
                    let task_id = task.id.clone();
                    self.step("downloads.touch_poll", move |store| {
                        store.touch_poll(&task_id, now)
                    })
                    .await;
                }
                (Disposition::Temporary, Origin::Poll) => {
                    tracing::info!(task_id = %task.id, code = %rejection.code, detail = %rejection.detail, "landing deferred");
                    self.wait_or_fail(task, attempt, said(rejection.code), now)
                        .await;
                }
                _ => {
                    // Our own fault, or a reimport that cannot fail over:
                    // keep the files for another try.
                    tracing::info!(task_id = %task.id, code = %rejection.code, detail = %rejection.detail, "landing kept for retry");
                    self.settle_failed(task, attempt, said(rejection.code), true, was_partial, now)
                        .await;
                }
            },
        }
    }

    /// Settle a landing that held files or landed short, with no candidate
    /// left: tracks imported by this or an earlier landing make it partial,
    /// held files alone make it a failure held for review. Answers whether
    /// the settle was saved.
    async fn settle_short(
        &self,
        task: &TaskRow,
        attempt: &AttemptRow,
        result: &LandingResult,
        preserve_attempt: bool,
        now: f64,
    ) -> bool {
        let held = match result {
            LandingResult::Held { code, .. } => {
                Some((*code, format!("Held for review: {}", code.message())))
            }
            _ => None,
        };
        self.forget_landing(&attempt.id);
        let task_id = task.id.clone();
        let attempt_id = attempt.id.clone();
        // The history and the settle share one transaction: a history that
        // cannot be read settles nothing, so imported tracks never end as
        // a plain failure.
        let settled = self
            .step("downloads.settle_short", move |store| {
                let history = store.landing_history(&task_id)?;
                let (status, outcome) = if history.files_imported > 0 {
                    (TaskStatus::Partial, held)
                } else {
                    let outcome = held.unwrap_or_else(|| {
                        (Reason::NoTracks, Reason::NoTracks.message().to_owned())
                    });
                    (TaskStatus::Failed, Some(outcome))
                };
                store.finalize_task_and_attempt(
                    &task_id,
                    status,
                    now,
                    outcome
                        .as_ref()
                        .map(|(reason, text)| TaskOutcome::new(*reason, text)),
                    Some(&attempt_id),
                    preserve_attempt,
                )?;
                Ok(status)
            })
            .await;
        let Some(status) = settled else {
            return false;
        };
        self.announce_settled(task, status).await;
        true
    }

    /// Fail a landed task; a reimport of a partial task stays partial.
    async fn settle_failed(
        &self,
        task: &TaskRow,
        attempt: &AttemptRow,
        outcome: TaskOutcome<'_>,
        preserve: bool,
        was_partial: bool,
        now: f64,
    ) {
        let status = if was_partial {
            TaskStatus::Partial
        } else {
            TaskStatus::Failed
        };
        self.settle(task, &attempt.id, status, Some(outcome), preserve, now)
            .await;
    }

    /// Whether another candidate may still be tried for this task, or `None`
    /// while the attempts or the settings cannot be read.
    async fn failovers_left(&self, task: &TaskRow) -> Option<bool> {
        let attempts = self.attempts(&task.id).await?;
        // While the settings do not read no other candidate is tried. Passes
        // are skipped then, so no poll landing reaches this in practice.
        let config = self.settings.config()?;
        Some(handled_count(&attempts, None) < config.max_failover_attempts)
    }

    async fn waits(&self, task_id: &str, attempt_id: &str) -> u32 {
        if let Ok(waits) = self.landing_waits.lock()
            && let Some(&count) = waits.get(attempt_id)
        {
            return count;
        }
        match self
            .journal
            .read_deferred_decision_count(task_id, attempt_id)
            .await
        {
            Ok(count) => {
                if let Ok(mut waits) = self.landing_waits.lock() {
                    return *waits.entry(attempt_id.to_owned()).or_insert(count);
                }
                count
            }
            Err(error) => {
                tracing::warn!(
                    task_id,
                    attempt_id,
                    %error,
                    "deferred landing decision count unreadable"
                );
                0
            }
        }
    }

    /// Wait another pass for files that are not ready, up to
    /// [`MAX_LANDING_WAITS`]; then fail with the files kept.
    async fn wait_or_fail(
        &self,
        task: &TaskRow,
        attempt: &AttemptRow,
        outcome: TaskOutcome<'_>,
        now: f64,
    ) {
        let cached = self.landing_waits.lock().ok().and_then(|mut waits| {
            let count = waits.get_mut(&attempt.id)?;
            *count = count.saturating_add(1);
            Some(*count)
        });
        let waited = match cached {
            Some(count) => count,
            None => match self
                .journal
                .read_deferred_decision_count(&task.id, &attempt.id)
                .await
            {
                Ok(count) => {
                    let seeded = count.max(1);
                    if let Ok(mut waits) = self.landing_waits.lock() {
                        *waits.entry(attempt.id.clone()).or_insert(seeded)
                    } else {
                        seeded
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        task_id = %task.id,
                        attempt_id = %attempt.id,
                        %error,
                        "deferred landing decision count unreadable during wait"
                    );
                    1
                }
            },
        };
        if waited < MAX_LANDING_WAITS {
            tracing::info!(task_id = %task.id, waited, detail = outcome.text, "landing waits for the next pass");
            let task_id = task.id.clone();
            self.step("downloads.touch_poll", move |store| {
                store.touch_poll(&task_id, now)
            })
            .await;
            return;
        }
        self.settle(
            task,
            &attempt.id,
            TaskStatus::Failed,
            Some(outcome),
            true,
            now,
        )
        .await;
    }

    /// Finalize one landed task, its attempt and its requests, and
    /// announce it.
    async fn settle(
        &self,
        task: &TaskRow,
        attempt_id: &str,
        status: TaskStatus,
        outcome: Option<TaskOutcome<'_>>,
        preserve_attempt: bool,
        now: f64,
    ) {
        self.forget_landing(attempt_id);
        let task_id = task.id.clone();
        let attempt_id = attempt_id.to_owned();
        let outcome = outcome.map(|outcome| (outcome.reason, outcome.text.to_owned()));
        let settled = self
            .step("downloads.settle_landing", move |store| {
                store.finalize_task_and_attempt(
                    &task_id,
                    status,
                    now,
                    outcome
                        .as_ref()
                        .map(|(reason, text)| TaskOutcome::new(*reason, text)),
                    Some(&attempt_id),
                    preserve_attempt,
                )
            })
            .await;
        if settled.is_some() {
            self.announce_settled(task, status).await;
        }
    }

    /// Announce a settled landing to plugins. Its requests settled in the
    /// same write as the task.
    async fn announce_settled(&self, task: &TaskRow, status: TaskStatus) {
        let (kind, outcome) = match status {
            TaskStatus::Completed => (
                droppedneedle_plugins::runtime::EventKind::DownloadCompleted,
                "completed",
            ),
            TaskStatus::Partial => (
                droppedneedle_plugins::runtime::EventKind::DownloadCompleted,
                "partial",
            ),
            _ => (
                droppedneedle_plugins::runtime::EventKind::DownloadFailed,
                "failed",
            ),
        };
        crate::plugin_events::download_event(&self.plugins, kind, task, &task.source, outcome);
    }

    /// A task a person completed by hand (its last held files imported):
    /// announce it like a landing would.
    pub async fn announce_completed(&self, task: &TaskRow) {
        crate::plugin_events::download_event(
            &self.plugins,
            droppedneedle_plugins::runtime::EventKind::DownloadCompleted,
            task,
            &task.source,
            "completed",
        );
    }

    /// Drop an attempt's poll memory and landing waits.
    fn forget_landing(&self, attempt_id: &str) {
        if let Ok(mut cache) = self.poll_cache.lock() {
            cache.remove(attempt_id);
        }
        if let Ok(mut waits) = self.landing_waits.lock() {
            waits.remove(attempt_id);
        }
    }

    /// Import a failed or short-landed task's files again, right away:
    /// the files its last attempt kept go through the
    /// same landing as a finished transfer, without a new search or
    /// download. `Ok(None)` when the task is missing, not reimportable, or
    /// already landing; the row is the task after the landing.
    pub async fn reimport(
        self: &Arc<Self>,
        task_id: &str,
    ) -> Result<Option<TaskRow>, ReimportError> {
        let library = self.landing.library().clone();
        let off = tokio::task::spawn_blocking(move || library.library_off())
            .await
            .unwrap_or(false);
        if off {
            return Err(ReimportError::Unavailable(
                droppedneedle_library::removal::LIBRARY_OFF_TEXT.to_owned(),
            ));
        }
        let Some(task) = self
            .journal
            .read_task(task_id)
            .await
            .map_err(|error| ReimportError::Journal(error.to_string()))?
        else {
            return Ok(None);
        };
        if !matches!(task.status, TaskStatus::Failed | TaskStatus::Partial) {
            return Ok(None);
        }
        let Some(attempts) = self.attempts(task_id).await else {
            return Err(ReimportError::Journal(
                "download attempts unreadable".to_owned(),
            ));
        };
        let Some(attempt) = landable_attempt(&attempts) else {
            return Ok(None);
        };
        let Some(handle) = attempt.handle.clone() else {
            return Ok(None);
        };
        let Some(source) = self
            .settings
            .sources()
            .iter()
            .find(|source| source.tag() == attempt.row.source)
            .cloned()
        else {
            return Err(ReimportError::Unavailable(format!(
                "the {} download client is not configured",
                attempt.row.source
            )));
        };
        // The slot is held before the task turns `processing`, so no pass
        // can see a processing task without its landing.
        let Some(slot) = self.claim(task_id, Some(&handle)) else {
            if self.lock_landings().closed {
                return Err(ReimportError::Busy("server is shutting down".to_owned()));
            }
            return Ok(None);
        };
        let now = self.now_unix_f64();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let worker = self.clone();
        let owned_task_id = task_id.to_owned();
        let attempt_id = attempt.row.id.clone();
        // Run begin_reimport + landing inside one tracked landing task so a
        // client disconnect cannot strand the task mid-queue and shutdown
        // waits for it before closing SQLite.
        let started = self.spawn_tracked(slot, async move {
            let begun = {
                let task_id = owned_task_id.clone();
                let attempt_id = attempt_id.clone();
                worker
                    .journal
                    .run_foreground("downloads.reimport", move |store| {
                        store.begin_reimport(&task_id, &attempt_id, now)
                    })
                    .await
            };
            let (task, row, was_partial) = match begun {
                Ok(ReimportStart::Begun {
                    task,
                    attempt,
                    was_partial,
                }) => (task, attempt, was_partial),
                Ok(ReimportStart::NotReimportable) => {
                    let _ = tx.send(Ok(None));
                    return;
                }
                Ok(ReimportStart::FilesGone) => {
                    let _ = tx.send(Err(ReimportError::Unavailable(
                        "The download's files were cleaned up, so it can't be imported again."
                            .to_owned(),
                    )));
                    return;
                }
                Err(error) => {
                    let _ = tx.send(Err(ReimportError::Journal(error.to_string())));
                    return;
                }
            };
            worker
                .run_landing(
                    &task,
                    &row,
                    &source,
                    &handle,
                    Origin::Reimport { was_partial },
                )
                .await;
            let final_task = worker
                .journal
                .read_task(&owned_task_id)
                .await
                .map_err(|error| ReimportError::Journal(error.to_string()));
            let _ = tx.send(final_task);
        });
        if !started {
            return Err(ReimportError::Busy("server is shutting down".to_owned()));
        }
        match rx.await {
            Ok(result) => result,
            Err(_) => {
                tracing::warn!(task_id, "reimport landing ended abnormally");
                self.journal
                    .read_task(task_id)
                    .await
                    .map_err(|error| ReimportError::Journal(error.to_string()))
            }
        }
    }
}

/// The newest attempt whose kept files a landing can read: its handle is
/// journaled and its cleanup has not run (preserved, or cleanup still
/// owed).
fn landable_attempt(attempts: &[Attempt]) -> Option<&Attempt> {
    attempts.iter().rev().find(|attempt| {
        attempt.handle.is_some()
            && matches!(
                attempt.row.state,
                AttemptState::Preserved | AttemptState::CleanupPending
            )
    })
}

/// The newest handle-bearing attempt a `processing` task can resume landing
/// from without re-polling its download client.
fn processing_attempt(attempts: &[Attempt]) -> Option<&Attempt> {
    attempts.iter().rev().find(|attempt| {
        attempt.handle.is_some()
            && matches!(
                attempt.row.state,
                AttemptState::InUse
                    | AttemptState::Acquiring
                    | AttemptState::Preserved
                    | AttemptState::CleanupPending
            )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A source that refuses a landing because another task holds the
    /// files records that, not that it could not list them; the refusals
    /// sources give for polls, and every other failure, read as unlisted.
    #[test]
    fn a_settled_refusal_keeps_its_reason() {
        let held = SourceError::rejected(Reason::AlreadyDownloading, "held by another task");
        let outcome = not_landed(&held);
        assert_eq!(outcome.reason, Reason::AlreadyDownloading);
        assert_eq!(outcome.text, "held by another task");

        for error in [
            SourceError::rejected(Reason::MovedOn, "the client that took this job is gone"),
            SourceError::rejected(Reason::DownloadFailed, "bad answer"),
            SourceError::Unavailable("down".to_owned()),
            SourceError::LocalFault("mount gone".to_owned()),
        ] {
            assert_eq!(not_landed(&error).reason, Reason::FilesUnlisted, "{error}");
        }
    }
}
