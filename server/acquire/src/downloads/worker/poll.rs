//! The poll pass: live attempts report progress through the watchdog,
//! whose verdicts complete, fail over or requeue their tasks.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::{Attempt, DownloadWorker, Pass, handled_count, live_attempt};
use crate::downloads::quarantine::{QUARANTINE_TTL_SECONDS, QuarantineReason, failover_identities};
use crate::downloads::source_tag::SourceTag;
use crate::downloads::sources::{DownloadSource, SourceError, SourceHandle, TransferProgress};
use crate::downloads::state::{AttemptDisposition, AttemptState, TaskStatus};
use crate::downloads::store::{AttemptRow, TaskOutcome, TaskRow};
use crate::downloads::watchdog::{PollSample, WatchdogOutcome};
use crate::reason::Reason;

/// First wait before polling a source again after its client stopped
/// answering; it doubles while the client keeps failing.
const POLL_BACKOFF_BASE_SECONDS: f64 = 30.0;

/// Longest wait between polls of a client that keeps failing, so one that
/// comes back is polled again within a few minutes.
const POLL_BACKOFF_CAP_SECONDS: f64 = 5.0 * 60.0;

/// One client's jobs: the source, and which of its clients holds them
/// ([`DownloadSource::client_of`]).
pub(super) type PollLane = (SourceTag, &'static str);

/// A client that stopped answering polls: how many poll passes failed in
/// a row and when it is polled again.
#[derive(Debug, Clone, Copy)]
pub(super) struct PollBackoff {
    failures: u32,
    not_before: f64,
}

impl PollBackoff {
    /// The backoff after one more failed poll at `now`: the base doubled
    /// per failure, capped, then spread by up to 20% so sources that went
    /// down together are not retried together.
    fn after_failure(previous: Option<Self>, now: f64, retry_after: Option<u64>) -> Self {
        let failures = previous
            .map_or(0, |backoff| backoff.failures)
            .saturating_add(1);
        let grown = POLL_BACKOFF_BASE_SECONDS * 2_f64.powi(failures.min(16) as i32 - 1);
        let mut byte = [0u8; 1];
        let spread = if getrandom::fill(&mut byte).is_ok() {
            f64::from(byte[0]) / 255.0 * 0.2
        } else {
            0.0
        };
        Self {
            failures,
            not_before: now
                + (grown.min(POLL_BACKOFF_CAP_SECONDS) * (1.0 + spread))
                    .max(retry_after.unwrap_or(0) as f64),
        }
    }
}

/// What one task's poll learned about its source.
enum Polled {
    /// The client answered (or the task needed no poll).
    Answered,
    /// The client did not answer.
    Unavailable(PollLane, Option<u64>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PollCause {
    Scheduled,
    ClientFinished,
}

/// Per-task poll memory: byte progress across passes.
#[derive(Debug, Clone)]
pub(super) struct PollMemory {
    pub(super) enqueued_at: f64,
    pub(super) last_bytes: u64,
    pub(super) last_move_at: f64,
    /// Start of the preferred-quality wait: the enqueue, or the last
    /// search that found no other copy.
    pub(super) give_way_from: f64,
    /// A poll since the batch was last active reported it waiting in its
    /// client's own queue, or this run has not yet seen it active there.
    pub(super) waited_at_client: bool,
    /// Latched true once the client has ever materialized a transfer for this
    /// attempt (or bytes moved, or the source keeps a local queue), so a later
    /// empty/zero-byte poll (e.g. slskd `Removed=1`) never trips
    /// `MaterializeTimeout`.
    pub(super) ever_materialized: bool,
}

impl PollMemory {
    /// Memory for a live attempt first seen in this run, measured from its
    /// own enqueue and its task's last poll (`now` when it has none). A
    /// batch in a queue the client keeps for itself may have waited there
    /// all the while the worker was away, so it counts as waiting until it
    /// turns active.
    fn reseeded(
        enqueued_at: f64,
        last_polled_at: f64,
        downloaded_bytes: u64,
        source: &dyn DownloadSource,
    ) -> Self {
        // The preferred-quality wait starts again from the last poll: when
        // it began is not stored.
        Self {
            enqueued_at,
            last_bytes: downloaded_bytes,
            last_move_at: last_polled_at,
            give_way_from: last_polled_at,
            waited_at_client: source.queue_is_local(),
            ever_materialized: downloaded_bytes > 0 || source.queue_is_local(),
        }
    }

    /// Take one poll's progress into the memory and turn it into the
    /// watchdog's sample. Growing bytes count as movement, and so does a
    /// batch turning active after it waited in its client's own queue, so
    /// that wait is not read as a stall. Once materialized (a Soulseek
    /// transfer reports a size, bytes move, a transfer turns active, or the
    /// client reports holding it in its queue), `ever_materialized` latches
    /// true and `downloaded_bytes` stays monotonic so a momentary empty poll
    /// never triggers `MaterializeTimeout` or `GiveWay`.
    fn sample(&mut self, progress: &TransferProgress, now: f64, soulseek: bool) -> PollSample {
        if progress.downloaded_bytes > self.last_bytes {
            self.last_move_at = now;
            self.last_bytes = progress.downloaded_bytes;
        }
        if progress.has_active_transfer {
            if self.waited_at_client {
                self.last_move_at = now;
            }
            self.waited_at_client = false;
        } else if progress.queued_at_client {
            self.waited_at_client = true;
        }
        if (soulseek && progress.total_bytes.is_some())
            || progress.downloaded_bytes > 0
            || progress.has_active_transfer
            || progress.queued_at_client
            || self.waited_at_client
        {
            self.ever_materialized = true;
        }
        PollSample {
            elapsed_seconds: now - self.enqueued_at,
            idle_seconds: now - self.last_move_at,
            has_active_transfer: progress.has_active_transfer,
            downloaded_bytes: self.last_bytes,
            all_terminal: progress.all_terminal,
            all_succeeded: progress.all_succeeded,
            materialize_wait_seconds: if !self.ever_materialized
                && self.last_bytes == 0
                && progress.downloaded_bytes == 0
                && !progress.has_active_transfer
            {
                now - self.enqueued_at
            } else {
                0.0
            },
        }
    }
}

/// The blocklist a verdict that fails a copy over files it under. A wait
/// or a stall in a queue the client keeps for itself, or a transfer that
/// never materialized, says nothing against the copy, so it files none there.
fn verdict_quarantine(
    outcome: WatchdogOutcome,
    source: &dyn DownloadSource,
) -> Option<QuarantineReason> {
    if outcome == WatchdogOutcome::MaterializeTimeout {
        return None;
    }
    let local_wait = matches!(
        outcome,
        WatchdogOutcome::QueuedTimeout | WatchdogOutcome::Stalled
    ) && source.queue_is_local();
    (!local_wait).then_some(QuarantineReason::DownloadFailed)
}

/// Whether a person picked the copy this attempt fetches: they picked
/// the task's candidate from a search, and the attempt's handle says it
/// fetches exactly that candidate. The task's source follows every
/// attempt, so it never tells a pick from a failover. A copy the
/// automatic search review took is not.
fn picked_by_hand(task: &TaskRow, handle: &SourceHandle) -> bool {
    task.picked_by_person && handle.pinned
}

impl DownloadWorker {
    /// Poll every live task through the watchdog. Each source's tasks are
    /// polled in their own round, the rounds side by side, so a client that
    /// stops answering only holds up its own tasks. Returns the IDs of all
    /// tasks polled in this pass.
    pub(super) async fn poll_pass(self: &Arc<Self>, pass: &Pass) -> HashSet<String> {
        self.poll_transfers(pass, PollCause::Scheduled).await
    }

    pub(super) async fn poll_transfers(
        self: &Arc<Self>,
        pass: &Pass,
        cause: PollCause,
    ) -> HashSet<String> {
        let _poll = self.poll_gate.lock().await;
        let Some(tasks) = self
            .read_step("downloads.live", |store| {
                store.list_active(&[TaskStatus::Downloading, TaskStatus::Processing])
            })
            .await
        else {
            return HashSet::new();
        };
        let polled: HashSet<String> = tasks.iter().map(|task| task.id.clone()).collect();
        if let Ok(mut cache) = self.poll_cache.lock() {
            cache.retain(|task_id, _| polled.contains(task_id.as_str()));
        }
        if let Ok(mut backoff) = self.poll_backoff.lock() {
            backoff.retain(|(tag, _), _| pass.sources.iter().any(|source| source.tag() == *tag));
        }
        // Grouped by the source of each task's live attempt, the client its
        // poll asks.
        let mut rounds: HashMap<Option<SourceTag>, Vec<(&TaskRow, Vec<Attempt>)>> = HashMap::new();
        let mut live_attempt_ids: HashSet<String> = HashSet::new();
        let mut all_attempts_read = true;
        for task in &tasks {
            let Some(attempts) = self.attempts(&task.id).await else {
                all_attempts_read = false;
                continue;
            };
            for attempt in &attempts {
                live_attempt_ids.insert(attempt.row.id.clone());
            }
            let tag = live_attempt(&attempts).map(|attempt| attempt.row.source.clone());
            rounds.entry(tag).or_default().push((task, attempts));
        }
        if all_attempts_read && let Ok(mut waits) = self.landing_waits.lock() {
            waits.retain(|attempt_id, _| live_attempt_ids.contains(attempt_id));
        }
        futures_util::future::join_all(
            rounds
                .into_values()
                .map(|round| self.poll_round(pass, round, cause)),
        )
        .await;
        polled
    }

    /// Poll one source's tasks in turn. The first poll a client does not
    /// answer backs that client off; its other tasks wait for a later pass,
    /// and their stall clocks keep running. The source's other clients'
    /// tasks are still polled.
    async fn poll_round(
        self: &Arc<Self>,
        pass: &Pass,
        tasks: Vec<(&TaskRow, Vec<Attempt>)>,
        cause: PollCause,
    ) {
        for (task, attempts) in tasks {
            // A notification cannot spend a deferred landing retry or requeue work.
            if cause == PollCause::ClientFinished
                && (task.status != TaskStatus::Downloading || live_attempt(&attempts).is_none())
            {
                continue;
            }
            match self.poll_one(pass, task, &attempts, cause).await {
                Polled::Answered => {}
                Polled::Unavailable(lane, retry_after) => {
                    if let Ok(mut backoff) = self.poll_backoff.lock() {
                        let next = PollBackoff::after_failure(
                            backoff.get(&lane).copied(),
                            pass.now,
                            retry_after,
                        );
                        tracing::warn!(
                            source = %lane.0,
                            client = lane.1,
                            failures = next.failures,
                            retry_in_seconds = (next.not_before - pass.now).round(),
                            "download client not answering; polls back off"
                        );
                        backoff.insert(lane, next);
                    }
                }
            }
        }
    }

    /// Whether `lane`'s client is backing off at `now`.
    fn backing_off(&self, lane: &PollLane, now: f64) -> bool {
        self.poll_backoff
            .lock()
            .is_ok_and(|backoff| backoff.get(lane).is_some_and(|wait| now < wait.not_before))
    }

    /// Poll one live task: judge the sample, then complete, fail over, or
    /// keep waiting. Poll errors never fail the task directly; the stall
    /// math ages a dead client out into failover instead.
    async fn poll_one(
        self: &Arc<Self>,
        pass: &Pass,
        task: &TaskRow,
        attempts: &[Attempt],
        cause: PollCause,
    ) -> Polled {
        let now = pass.now;
        if self.landing_in_flight(&task.id) {
            return Polled::Answered;
        }
        // The pass listed its tasks before any of them were polled; a
        // landing that settled since then must not be seen as live again.
        let task = match self.journal.read_task(&task.id).await {
            Ok(Some(fresh)) if fresh.status == task.status => fresh,
            Ok(_) => return Polled::Answered,
            Err(error) => {
                tracing::warn!(task_id = %task.id, %error, "task re-read failed; poll skipped");
                return Polled::Answered;
            }
        };
        let task = &task;
        if task.status == TaskStatus::Processing {
            if !self.resume_landing(pass, task, attempts).await {
                // No handle-bearing attempt exists at all: back to queued for a
                // fresh enqueue.
                let task_id = task.id.clone();
                self.step("downloads.requeue", move |store| {
                    store.transition_task(&task_id, TaskStatus::Queued, now, None)
                })
                .await;
            }
            return Polled::Answered;
        }
        let Some(attempt) = live_attempt(attempts).cloned() else {
            // No pollable attempt: back to queued for a fresh enqueue.
            let task_id = task.id.clone();
            self.step("downloads.requeue", move |store| {
                store.transition_task(&task_id, TaskStatus::Queued, now, None)
            })
            .await;
            return Polled::Answered;
        };
        let Some(handle) = attempt.handle.clone() else {
            return Polled::Answered;
        };
        let Some(source) = pass.source_for(&attempt.row.source) else {
            // Plugin sources have no adapter yet; leave the row for a
            // worker that knows them rather than failing it here.
            return Polled::Answered;
        };
        let lane = (attempt.row.source.clone(), source.client_of(&handle));
        if self.backing_off(&lane, now) {
            return Polled::Answered;
        }
        let mut memory = self.poll_memory(&task.id, task, &attempt.row, source.as_ref(), now);
        match source.poll(&handle).await {
            Ok(progress)
                if cause == PollCause::ClientFinished
                    && !(progress.all_terminal && progress.all_succeeded) =>
            {
                // A file event may be early, repeated, or for another job. Leave
                // failover, partial batches and the watchdog to the scheduled poll.
                self.clear_backoff(&lane);
                Polled::Answered
            }
            Ok(progress) => {
                let soulseek = attempt.row.source == SourceTag::Soulseek;
                let sample = memory.sample(&progress, now, soulseek);
                let give_way_waited = (soulseek
                    && !picked_by_hand(task, &handle)
                    && handled_count(attempts, None) < pass.config.max_failover_attempts)
                    .then_some(now - memory.give_way_from);
                self.store_poll_memory(&task.id, &memory);
                self.apply_verdict(
                    pass,
                    task,
                    &attempt.row,
                    source,
                    &handle,
                    progress,
                    sample,
                    give_way_waited,
                )
                .await;
                self.clear_backoff(&lane);
                Polled::Answered
            }
            Err(SourceError::Rejected { .. }) if cause == PollCause::ClientFinished => {
                self.clear_backoff(&lane);
                Polled::Answered
            }
            Err(SourceError::Rejected { reason, detail }) => {
                self.fail_over(
                    now,
                    task,
                    &attempt.row,
                    source,
                    &handle,
                    TaskOutcome::new(reason, &detail),
                    Some(QuarantineReason::DownloadFailed),
                )
                .await;
                self.clear_backoff(&lane);
                Polled::Answered
            }
            Err(error) => {
                // Unavailable or local fault: stamp the poll and let the
                // stall math age the task out; a momentary outage must
                // not fail a healthy transfer. Only a client that does not
                // answer backs its source off.
                tracing::warn!(task_id = %task.id, %error, "download poll failed");
                if cause == PollCause::Scheduled {
                    self.touch_poll(&task.id, now).await;
                }
                match error {
                    SourceError::Unavailable(_) => Polled::Unavailable(lane, None),
                    SourceError::Paced { retry_after, .. } => {
                        Polled::Unavailable(lane, retry_after)
                    }
                    _ => Polled::Answered,
                }
            }
        }
    }

    /// Forget a client's backoff once it answers again.
    fn clear_backoff(&self, lane: &PollLane) {
        if let Ok(mut backoff) = self.poll_backoff.lock() {
            backoff.remove(lane);
        }
    }

    /// Cached poll memory, seeded from the live attempt on first sight.
    fn poll_memory(
        &self,
        task_id: &str,
        task: &TaskRow,
        attempt: &AttemptRow,
        source: &dyn DownloadSource,
        now: f64,
    ) -> PollMemory {
        if let Ok(cache) = self.poll_cache.lock()
            && let Some(memory) = cache.get(task_id)
        {
            return memory.clone();
        }
        // The copy is measured from its own enqueue, as an unbroken run
        // measures it, because the task can be hours older (approval,
        // earlier copies).
        PollMemory::reseeded(
            attempt.created_at,
            task.last_polled_at.unwrap_or(now),
            task.downloaded_bytes.max(0) as u64,
            source,
        )
    }

    /// Store refreshed poll memory.
    fn store_poll_memory(&self, task_id: &str, memory: &PollMemory) {
        if let Ok(mut cache) = self.poll_cache.lock() {
            cache.insert(task_id.to_owned(), memory.clone());
        }
    }

    /// Apply one watchdog verdict to its task and attempt.
    #[allow(clippy::too_many_arguments)]
    async fn apply_verdict(
        self: &Arc<Self>,
        pass: &Pass,
        task: &TaskRow,
        attempt: &AttemptRow,
        source: &Arc<dyn DownloadSource>,
        handle: &SourceHandle,
        progress: TransferProgress,
        sample: PollSample,
        give_way_waited: Option<f64>,
    ) {
        let now = pass.now;
        let outcome = pass.watchdog.evaluate_with(&sample, give_way_waited);
        let (reason, text) = match outcome {
            WatchdogOutcome::Continue => {
                self.record_progress(pass, task, &progress).await;
                return;
            }
            WatchdogOutcome::Completed if pass.library.is_some() => {
                // The files wait where they are until the library folder
                // can take them; nothing is read or decided meanwhile.
                self.touch_poll(&task.id, now).await;
                return;
            }
            WatchdogOutcome::Completed => {
                self.record_progress(pass, task, &progress).await;
                self.start_landing(task, attempt, source, handle, now).await;
                return;
            }
            WatchdogOutcome::Terminal
                if attempt.source == SourceTag::Soulseek
                    && progress.files_completed > 0
                    && !progress.succeeded_filenames.is_empty() =>
            {
                if pass.library.is_some() {
                    self.touch_poll(&task.id, now).await;
                } else {
                    self.record_progress(pass, task, &progress).await;
                    self.start_landing(task, attempt, source, handle, now).await;
                }
                return;
            }
            WatchdogOutcome::Terminal => (
                Reason::SourceFailed,
                format!(
                    "source batch terminal ({} files succeeded)",
                    progress.succeeded_filenames.len()
                ),
            ),
            WatchdogOutcome::Stalled => (Reason::Stalled, "transfer stalled".to_owned()),
            WatchdogOutcome::GiveWay => {
                if !self.give_way(pass, task, attempt, source, handle).await {
                    // No other copy now: this one keeps its place in the
                    // queue, and the next look waits another full wait.
                    if let Ok(mut cache) = self.poll_cache.lock()
                        && let Some(memory) = cache.get_mut(&task.id)
                    {
                        memory.give_way_from = now;
                    }
                    self.record_progress(pass, task, &progress).await;
                }
                return;
            }
            WatchdogOutcome::QueuedTimeout => {
                let text = if source.queue_is_local() {
                    "waited too long in the download client's queue"
                } else {
                    "stuck in the remote queue"
                };
                (Reason::QueueTimeout, text.to_owned())
            }
            WatchdogOutcome::MaterializeTimeout => (
                Reason::NeverStarted,
                "no transfer materialized after enqueue".to_owned(),
            ),
            WatchdogOutcome::Deadline => (Reason::Deadline, "poll deadline hit".to_owned()),
        };
        self.fail_over(
            now,
            task,
            attempt,
            source,
            handle,
            TaskOutcome::new(reason, &text),
            verdict_quarantine(outcome, source.as_ref()),
        )
        .await;
    }

    /// Move a copy that sat in a peer's queue past the preferred-quality
    /// wait on to the source's next copy. The next copy is enqueued first,
    /// and only once it is journaled is the waiting one handed to cleanup,
    /// so a peer that is the only one sharing the album keeps its place.
    /// The slow peer is not blocklisted: the next search skips it because
    /// this task already tried it. Answers whether the copy moved.
    async fn give_way(
        &self,
        pass: &Pass,
        task: &TaskRow,
        attempt: &AttemptRow,
        source: &Arc<dyn DownloadSource>,
        handle: &SourceHandle,
    ) -> bool {
        // No new copy while the library folder cannot take files, as for
        // any enqueue.
        if pass.library.is_some() {
            return false;
        }
        let Some(attempts) = self.attempts(&task.id).await else {
            return false;
        };
        let handled = handled_count(&attempts, None);
        let source_index = handled_count(&attempts, Some(&source.tag()));
        let key = format!("enqueue:{}:{handled}", task.id);
        let task_id = task.id.clone();
        let now = pass.now;
        if self
            .step("downloads.enqueue_key", move |store| {
                store.claim_key(&key, &task_id, "enqueue", now)
            })
            .await
            .is_none()
        {
            return false;
        }
        match source.enqueue(&task.id, source_index).await {
            Ok(next) => {
                let moved = self
                    .journal_enqueued(
                        pass,
                        task,
                        source,
                        handled,
                        source_index,
                        &next,
                        Some(attempt),
                    )
                    .await;
                if moved {
                    source.note_attempt_failure(handle, Reason::QueueGaveWay);
                    tracing::info!(task_id = %task.id, "queued copy gave way to the next one");
                }
                moved
            }
            Err(error) => {
                tracing::info!(task_id = %task.id, %error, "no other copy to give way to; still waiting");
                false
            }
        }
    }

    /// Fail one attempt over to the next candidate: blocklist the failed
    /// release under `quarantine` (never for a reason that says nothing
    /// against the source), hand the attempt to `cleanup_pass` for deferred
    /// discard, and requeue the task in one write so the next pass enqueues
    /// the following candidate without stalling `poll_round` on client DELETEs.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn fail_over(
        &self,
        now: f64,
        task: &TaskRow,
        attempt: &AttemptRow,
        source: &Arc<dyn DownloadSource>,
        handle: &SourceHandle,
        outcome: TaskOutcome<'_>,
        quarantine: Option<QuarantineReason>,
    ) {
        source.note_attempt_failure(handle, outcome.reason);
        if let Some(quarantine) = quarantine
            && outcome.reason.against_source()
        {
            self.quarantine_failed(task, attempt, handle, quarantine, outcome, now)
                .await;
        }
        let attempt_id = attempt.id.clone();
        let revision = attempt.row_revision;
        let task_id = task.id.clone();
        let (reason, text) = (outcome.reason, outcome.text.to_owned());
        let error_code = (reason == Reason::NeverStarted).then_some(Reason::NeverStarted.code());
        self.step("downloads.fail_over", move |store| {
            store.transition_attempt(
                &attempt_id,
                revision,
                AttemptState::CleanupPending,
                now,
                Some(AttemptDisposition::Discard),
                error_code,
                true,
            )?;
            store.reset_task_progress(&task_id, now)?;
            store.transition_task(
                &task_id,
                TaskStatus::Queued,
                now,
                Some(TaskOutcome::new(reason, &text)),
            )
        })
        .await;
        if let Ok(mut cache) = self.poll_cache.lock() {
            cache.remove(&task.id);
        }
        if let Ok(mut waits) = self.landing_waits.lock() {
            waits.remove(&attempt.id);
        }
    }

    /// Blocklist a failed release by source identity, scoped to the album
    /// for retry-clearing, with the outcome that failed it.
    async fn quarantine_failed(
        &self,
        task: &TaskRow,
        attempt: &AttemptRow,
        handle: &SourceHandle,
        quarantine: QuarantineReason,
        outcome: TaskOutcome<'_>,
        now: f64,
    ) {
        let identities = failover_identities(handle);
        if identities.is_empty() {
            return;
        }
        let (reason, text) = (outcome.reason, outcome.text.to_owned());
        let source = attempt.source.to_string();
        let scope = if task.release_group_mbid.is_empty() {
            None
        } else {
            Some(task.release_group_mbid.clone())
        };
        let recorded = self
            .step("downloads.quarantine", move |store| {
                for identity in &identities {
                    store.record_quarantine(
                        &source,
                        identity,
                        quarantine.as_str(),
                        Some(TaskOutcome::new(reason, &text)),
                        scope.as_deref(),
                        now,
                        QUARANTINE_TTL_SECONDS,
                    )?;
                }
                Ok(())
            })
            .await;
        if recorded.is_some() {
            tracing::info!(
                task_id = %task.id,
                source = %attempt.source,
                blocklist = quarantine.as_str(),
                code = outcome.reason.code(),
                detail = outcome.text,
                "download source blocklisted"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::downloads::watchdog::{Watchdog, WatchdogConfig};
    use crate::landing::Landed;
    use crate::search_jobs::candidates::Candidate;
    use crate::target::SearchTarget;
    use futures_util::future::BoxFuture;

    /// A source that only says whether its client keeps its own queue.
    struct Queue {
        local: bool,
    }

    fn refused<'a, T: Send + 'a>() -> BoxFuture<'a, Result<T, SourceError>> {
        Box::pin(async { Err(SourceError::Unavailable("not called here".to_owned())) })
    }

    impl DownloadSource for Queue {
        fn tag(&self) -> SourceTag {
            SourceTag::plugin("queue")
        }
        fn search<'a>(
            &'a self,
            _target: &'a SearchTarget,
        ) -> BoxFuture<'a, Result<Vec<Candidate>, SourceError>> {
            refused()
        }
        fn enqueue<'a>(
            &'a self,
            _task_id: &'a str,
            _candidate_index: i64,
        ) -> BoxFuture<'a, Result<SourceHandle, SourceError>> {
            refused()
        }
        fn poll<'a>(
            &'a self,
            _handle: &'a SourceHandle,
        ) -> BoxFuture<'a, Result<TransferProgress, SourceError>> {
            refused()
        }
        fn landed<'a>(
            &'a self,
            _handle: &'a SourceHandle,
        ) -> BoxFuture<'a, Result<Landed, SourceError>> {
            refused()
        }
        fn discard<'a>(
            &'a self,
            _handle: &'a SourceHandle,
        ) -> BoxFuture<'a, Result<bool, SourceError>> {
            refused()
        }
        fn abort<'a>(
            &'a self,
            _handle: &'a SourceHandle,
        ) -> BoxFuture<'a, Result<bool, SourceError>> {
            refused()
        }
        fn queue_is_local(&self) -> bool {
            self.local
        }
    }

    const MINUTE: f64 = 60.0;

    /// One poll of `source`'s batch at `now` minutes, as the poll pass
    /// judges it: the verdict, and the blocklist a fail-over would file.
    fn judge(
        source: &Queue,
        memory: &mut PollMemory,
        progress: TransferProgress,
        now: f64,
        soulseek: bool,
    ) -> (WatchdogOutcome, Option<QuarantineReason>) {
        let watchdog = Watchdog::new(WatchdogConfig::default());
        let outcome = watchdog.evaluate(&memory.sample(&progress, now * MINUTE, soulseek));
        (outcome, verdict_quarantine(outcome, source))
    }

    fn enqueued() -> PollMemory {
        PollMemory {
            enqueued_at: 0.0,
            last_bytes: 0,
            last_move_at: 0.0,
            give_way_from: 0.0,
            waited_at_client: false,
            ever_materialized: false,
        }
    }

    /// Waiting in the client's own queue, as a source that keeps one says.
    fn at_client() -> TransferProgress {
        TransferProgress {
            queued_at_client: true,
            ..Default::default()
        }
    }

    /// Waiting at a Soulseek peer, which slskd reports with a size.
    fn at_peer() -> TransferProgress {
        TransferProgress {
            total_bytes: Some(1),
            ..Default::default()
        }
    }

    fn started() -> TransferProgress {
        TransferProgress {
            has_active_transfer: true,
            ..Default::default()
        }
    }

    /// Active, and still said to be in the client's queue.
    fn both() -> TransferProgress {
        TransferProgress {
            queued_at_client: true,
            ..started()
        }
    }

    /// A batch waiting in its client's own queue is not "never started",
    /// its stall clock starts when it turns active, and a queue wait or a
    /// stall there fails over with no blocklist. A source that reports
    /// neither keeps the verdicts and the blocklist it had.
    #[test]
    fn a_batch_in_its_clients_own_queue_waits_without_blame() {
        let local = Queue { local: true };
        let blocklist = Some(QuarantineReason::DownloadFailed);
        let go_on = WatchdogOutcome::Continue;

        let mut memory = enqueued();
        assert_eq!(judge(&local, &mut memory, at_client(), 2.0, false).0, go_on);
        assert_eq!(
            judge(&local, &mut memory, at_client(), 90.0, false).0,
            go_on
        );
        assert_eq!(judge(&local, &mut memory, started(), 91.0, false).0, go_on);
        assert_eq!(judge(&local, &mut memory, both(), 100.0, false).0, go_on);
        assert_eq!(judge(&local, &mut memory, started(), 120.0, false).0, go_on);
        assert_eq!(
            judge(&local, &mut memory, both(), 121.0, false),
            (WatchdogOutcome::Stalled, None)
        );

        // A poll that reports neither, after one that said queued, is not
        // read as never started.
        let mut memory = enqueued();
        assert_eq!(judge(&local, &mut memory, at_client(), 1.0, false).0, go_on);
        assert_eq!(
            judge(&local, &mut memory, TransferProgress::default(), 2.0, false).0,
            go_on
        );

        // After the worker was away, a batch there may have waited in its
        // queue all along: turning active starts its stall clock.
        let mut memory = PollMemory::reseeded(0.0, 10.0 * MINUTE, 0, &local);
        assert_eq!(judge(&local, &mut memory, started(), 150.0, false).0, go_on);

        let mut memory = enqueued();
        assert_eq!(
            judge(&local, &mut memory, at_client(), 60.0, false).0,
            go_on
        );
        assert_eq!(
            judge(&local, &mut memory, at_client(), 120.0, false),
            (WatchdogOutcome::QueuedTimeout, None)
        );
        assert_eq!(
            verdict_quarantine(WatchdogOutcome::Deadline, &local),
            blocklist
        );

        let elsewhere = Queue { local: false };
        let mut memory = PollMemory::reseeded(0.0, 10.0 * MINUTE, 0, &elsewhere);
        assert_eq!(
            judge(&elsewhere, &mut memory, started(), 150.0, false),
            (WatchdogOutcome::Stalled, blocklist)
        );
        let mut memory = enqueued();
        assert_eq!(
            judge(
                &elsewhere,
                &mut memory,
                TransferProgress::default(),
                2.0,
                false
            ),
            (WatchdogOutcome::MaterializeTimeout, None)
        );
        // Once bytes move, a subsequent zero-byte empty poll never fires MaterializeTimeout.
        let mut memory = enqueued();
        let moved = TransferProgress {
            downloaded_bytes: 1024,
            total_bytes: Some(2048),
            has_active_transfer: true,
            ..Default::default()
        };
        assert_eq!(judge(&elsewhere, &mut memory, moved, 1.0, true).0, go_on);
        assert_eq!(
            judge(
                &elsewhere,
                &mut memory,
                TransferProgress::default(),
                5.0,
                true
            )
            .0,
            go_on
        );
        let mut memory = enqueued();
        assert_eq!(
            judge(&elsewhere, &mut memory, at_peer(), 90.0, true).0,
            go_on
        );
        assert_eq!(
            judge(&elsewhere, &mut memory, started(), 91.0, true),
            (WatchdogOutcome::Stalled, blocklist)
        );
        let mut memory = enqueued();
        assert_eq!(
            judge(&elsewhere, &mut memory, at_peer(), 120.0, true),
            (WatchdogOutcome::QueuedTimeout, blocklist)
        );
    }
}
