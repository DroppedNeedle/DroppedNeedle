//! Poll rounds: live attempts report progress through the watchdog,
//! whose verdicts start landings, fail over or requeue their tasks. A copy
//! due to give way is only noted here; the worker pass moves it on, so a
//! poll round never adds a client job.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::{Attempt, DownloadWorker, Pass, handled_count, live_attempt};
use crate::downloads::quarantine::{QUARANTINE_TTL_SECONDS, QuarantineReason, failover_identities};
use crate::downloads::source_tag::SourceTag;
use crate::downloads::sources::{DownloadSource, SourceError, SourceHandle, TransferProgress};
use crate::downloads::state::{AttemptDisposition, AttemptState, TaskStatus};
use crate::downloads::store::{AttemptRow, StoreError, TaskOutcome, TaskRow};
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
    fn after_failure(previous: Option<Self>, now: f64) -> Self {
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
            not_before: now + grown.min(POLL_BACKOFF_CAP_SECONDS) * (1.0 + spread),
        }
    }
}

/// What one task's poll learned about its source.
enum Polled {
    /// The client answered (or the task needed no poll).
    Answered,
    /// The poll failed short of a refusal: the client did not answer, or
    /// our side could not ask it.
    Failed(PollLane),
}

/// Per-attempt poll memory: byte progress across rounds.
#[derive(Debug, Clone)]
pub(super) struct PollMemory {
    /// The task the attempt fetches for.
    pub(super) task_id: String,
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
    /// The last poll found the copy past the preferred-quality wait with
    /// another left to try: the worker pass moves it on.
    pub(super) give_way_due: bool,
}

impl PollMemory {
    /// Memory for an attempt enqueued for `task_id` at `now`.
    pub(super) fn enqueued(task_id: &str, now: f64, source: &dyn DownloadSource) -> Self {
        Self {
            task_id: task_id.to_owned(),
            enqueued_at: now,
            last_bytes: 0,
            last_move_at: now,
            give_way_from: now,
            waited_at_client: false,
            ever_materialized: source.queue_is_local(),
            give_way_due: false,
        }
    }

    /// Memory for a live attempt first seen in this run, measured from its
    /// own enqueue and its task's last poll (`now` when it has none). A
    /// batch in a queue the client keeps for itself may have waited there
    /// all the while the worker was away, so it counts as waiting until it
    /// turns active.
    fn reseeded(
        task_id: &str,
        enqueued_at: f64,
        last_polled_at: f64,
        downloaded_bytes: u64,
        source: &dyn DownloadSource,
    ) -> Self {
        // The preferred-quality wait starts again from the last poll: when
        // it began is not stored.
        Self {
            task_id: task_id.to_owned(),
            enqueued_at,
            last_bytes: downloaded_bytes,
            last_move_at: last_polled_at,
            give_way_from: last_polled_at,
            waited_at_client: source.queue_is_local(),
            ever_materialized: downloaded_bytes > 0 || source.queue_is_local(),
            give_way_due: false,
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

/// Whether the transfer waits in a queue the client keeps for itself: the
/// source always queues locally, or the client says it holds the job.
fn queued_locally(source: &dyn DownloadSource, progress: &TransferProgress) -> bool {
    source.queue_is_local() || progress.queued_at_client
}

/// The blocklist a verdict that fails a copy over files it under. A wait
/// or a stall in a queue the client keeps for itself, or a transfer that
/// never materialized, says nothing against the copy, so it files none there.
fn verdict_quarantine(
    outcome: WatchdogOutcome,
    source: &dyn DownloadSource,
    progress: &TransferProgress,
) -> Option<QuarantineReason> {
    if outcome == WatchdogOutcome::MaterializeTimeout {
        return None;
    }
    let local_wait = matches!(
        outcome,
        WatchdogOutcome::QueuedTimeout | WatchdogOutcome::Stalled
    ) && queued_locally(source, progress);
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
    /// Poll every listed `downloading` task through the watchdog, with the
    /// attempts the same read found. Each source's tasks are polled in
    /// their own round, the rounds side by side, so a client that stops
    /// answering only holds up its own tasks. Memory of attempts no longer
    /// live is dropped.
    pub(super) async fn poll_pass(
        self: &Arc<Self>,
        pass: &Pass,
        tasks: &[TaskRow],
        mut attempts: HashMap<String, Vec<Attempt>>,
    ) {
        if let Ok(mut cache) = self.poll_cache.lock() {
            let live: HashSet<&str> = attempts
                .values()
                .flatten()
                .map(|attempt| attempt.row.id.as_str())
                .collect();
            cache.retain(|attempt_id, _| live.contains(attempt_id.as_str()));
        }
        if let Ok(mut backoff) = self.poll_backoff.lock() {
            backoff.retain(|(tag, _), _| pass.sources.iter().any(|source| source.tag() == *tag));
        }
        // Grouped by the source of each task's live attempt, the client its
        // poll asks.
        let mut rounds: HashMap<Option<SourceTag>, Vec<(&TaskRow, Vec<Attempt>)>> = HashMap::new();
        for task in tasks {
            let attempts = attempts.remove(&task.id).unwrap_or_default();
            let tag = live_attempt(&attempts).map(|attempt| attempt.row.source.clone());
            rounds.entry(tag).or_default().push((task, attempts));
        }
        futures_util::future::join_all(
            rounds
                .into_values()
                .map(|round| self.poll_round(pass, round)),
        )
        .await;
    }

    /// Poll one source's tasks in turn. The first poll that fails short of
    /// a refusal backs that client off; its other tasks wait for a later
    /// round, and their stall clocks keep running. The source's other
    /// clients' tasks are still polled.
    async fn poll_round(self: &Arc<Self>, pass: &Pass, tasks: Vec<(&TaskRow, Vec<Attempt>)>) {
        for (task, attempts) in tasks {
            match self.poll_one(pass, task, &attempts).await {
                Polled::Answered => {}
                Polled::Failed(lane) => {
                    if let Ok(mut backoff) = self.poll_backoff.lock() {
                        let next =
                            PollBackoff::after_failure(backoff.get(&lane).copied(), pass.now);
                        tracing::warn!(
                            source = %lane.0,
                            client = lane.1,
                            failures = next.failures,
                            retry_in_seconds = (next.not_before - pass.now).round(),
                            "download client polls failing; polls back off"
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
    ) -> Polled {
        let now = pass.now;
        if self.landing_in_flight(&task.id) {
            return Polled::Answered;
        }
        // The round listed its tasks before any of them were polled; a task
        // that changed since (a landing settled, a copy moved on) waits for
        // the next round, so its verdict never rests on a stale attempt list.
        let task = match self.journal.read_task(&task.id).await {
            Ok(Some(fresh))
                if fresh.status == task.status && fresh.updated_at == task.updated_at =>
            {
                fresh
            }
            Ok(_) => return Polled::Answered,
            Err(error) => {
                tracing::warn!(task_id = %task.id, %error, "task re-read failed; poll skipped");
                return Polled::Answered;
            }
        };
        let task = &task;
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
        let mut memory = self.poll_memory(task, &attempt.row, source.as_ref(), now);
        match source.poll(&handle).await {
            Ok(progress) => {
                let soulseek = attempt.row.source == SourceTag::Soulseek;
                let sample = memory.sample(&progress, now, soulseek);
                let give_way_waited = (soulseek
                    && !picked_by_hand(task, &handle)
                    && handled_count(attempts, None) < pass.config.max_failover_attempts)
                    .then_some(now - memory.give_way_from);
                let outcome = pass.watchdog.evaluate_with(&sample, give_way_waited);
                memory.give_way_due = outcome == WatchdogOutcome::GiveWay;
                self.store_poll_memory(&attempt.row.id, memory);
                self.apply_verdict(
                    pass,
                    task,
                    &attempt.row,
                    source,
                    &handle,
                    progress,
                    outcome,
                    attempts.len() as i64,
                )
                .await;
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
                // Unavailable, paced or a local fault: stamp the poll and
                // let the stall math age the task out; a momentary outage
                // must not fail a healthy transfer. The client's polls back
                // off, so a lasting fault is not asked again every round.
                tracing::warn!(task_id = %task.id, %error, "download poll failed");
                if matches!(&error, SourceError::Unavailable(_)) {
                    self.wake_probes();
                }
                self.touch_poll(&task.id, now).await;
                Polled::Failed(lane)
            }
        }
    }

    /// Forget a client's backoff once it answers again.
    fn clear_backoff(&self, lane: &PollLane) {
        if let Ok(mut backoff) = self.poll_backoff.lock() {
            backoff.remove(lane);
        }
    }

    /// Cached poll memory of the live attempt, seeded from it on first
    /// sight.
    fn poll_memory(
        &self,
        task: &TaskRow,
        attempt: &AttemptRow,
        source: &dyn DownloadSource,
        now: f64,
    ) -> PollMemory {
        if let Ok(cache) = self.poll_cache.lock()
            && let Some(memory) = cache.get(&attempt.id)
        {
            return memory.clone();
        }
        // The copy is measured from its own enqueue, as an unbroken run
        // measures it, because the task can be hours older (approval,
        // earlier copies).
        PollMemory::reseeded(
            &task.id,
            attempt.created_at,
            task.last_polled_at.unwrap_or(now),
            task.downloaded_bytes.max(0) as u64,
            source,
        )
    }

    /// Store refreshed poll memory. A worker pass that looked for another
    /// copy while this poll ran restarted the preferred-quality wait; that
    /// look stands over this poll's older clock.
    fn store_poll_memory(&self, attempt_id: &str, mut memory: PollMemory) {
        if let Ok(mut cache) = self.poll_cache.lock() {
            if let Some(kept) = cache.get(attempt_id)
                && kept.give_way_from > memory.give_way_from
            {
                memory.give_way_from = kept.give_way_from;
                memory.give_way_due = false;
            }
            cache.insert(attempt_id.to_owned(), memory);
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
        outcome: WatchdogOutcome,
        attempt_number: i64,
    ) {
        let now = pass.now;
        let (reason, text) = match outcome {
            // A copy due to give way keeps its place until the worker pass
            // finds the next one.
            WatchdogOutcome::Continue | WatchdogOutcome::GiveWay => {
                self.record_progress(pass, task, &progress, attempt_number)
                    .await;
                return;
            }
            WatchdogOutcome::Completed if pass.library.is_some() => {
                // The files wait where they are until the library folder
                // can take them; nothing is read or decided meanwhile.
                self.touch_poll(&task.id, now).await;
                return;
            }
            WatchdogOutcome::Completed => {
                self.record_progress(pass, task, &progress, attempt_number)
                    .await;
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
                    self.record_progress(pass, task, &progress, attempt_number)
                        .await;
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
            WatchdogOutcome::QueuedTimeout => {
                let text = if queued_locally(source.as_ref(), &progress) {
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
            verdict_quarantine(outcome, source.as_ref(), &progress),
        )
        .await;
    }

    /// Move on every copy the last polls found due to give way (worker
    /// pass). One that finds no other copy keeps its place in the queue,
    /// and the next look waits another full wait.
    pub(super) async fn give_way_pass(&self, pass: &Pass) {
        let due: Vec<(String, String)> = self
            .poll_cache
            .lock()
            .map(|cache| {
                cache
                    .iter()
                    .filter(|(_, memory)| memory.give_way_due)
                    .map(|(attempt_id, memory)| (attempt_id.clone(), memory.task_id.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (attempt_id, task_id) in due {
            let moved = self.give_way(pass, &attempt_id, &task_id).await;
            let looked_at = self.now_unix_f64();
            if let Ok(mut cache) = self.poll_cache.lock() {
                if moved {
                    cache.remove(&attempt_id);
                } else if let Some(memory) = cache.get_mut(&attempt_id) {
                    memory.give_way_from = looked_at;
                    memory.give_way_due = false;
                }
            }
        }
    }

    /// Move a copy that sat in a peer's queue past the preferred-quality
    /// wait on to the source's next copy, while `attempt_id` is still its
    /// task's live attempt. The next copy is enqueued first, and only once
    /// it is journaled is the waiting one handed to cleanup, so a peer that
    /// is the only one sharing the album keeps its place. The slow peer is
    /// not blocklisted: the next search skips it because this task already
    /// tried it. Answers whether the copy moved.
    async fn give_way(&self, pass: &Pass, attempt_id: &str, task_id: &str) -> bool {
        // No new copy while the library folder cannot take files, as for
        // any enqueue.
        if pass.library.is_some() || self.landing_in_flight(task_id) {
            return false;
        }
        // A copy the peer started sending since the last poll keeps its place.
        let task = match self.journal.read_task(task_id).await {
            Ok(Some(task))
                if task.status == TaskStatus::Downloading && task.downloaded_bytes == 0 =>
            {
                task
            }
            Ok(_) => return false,
            Err(error) => {
                tracing::warn!(task_id, %error, "task re-read failed; give way skipped");
                return false;
            }
        };
        let Some(attempts) = self.attempts(task_id).await else {
            return false;
        };
        let Some(attempt) = live_attempt(&attempts).filter(|live| live.row.id == attempt_id) else {
            return false;
        };
        let (Some(handle), Some(source)) = (
            attempt.handle.as_ref(),
            pass.source_for(&attempt.row.source),
        ) else {
            return false;
        };
        let handled = handled_count(&attempts, None);
        let source_index = handled_count(&attempts, Some(&source.tag()));
        let key = format!("enqueue:{task_id}:{handled}");
        let claimed_for = task_id.to_owned();
        let now = pass.now;
        if self
            .step("downloads.enqueue_key", move |store| {
                store.claim_key(&key, &claimed_for, "enqueue", now)
            })
            .await
            .is_none()
        {
            return false;
        }
        match source.enqueue(task_id, source_index).await {
            Ok(next) => {
                let moved = self
                    .journal_enqueued(
                        &task,
                        source,
                        handled,
                        source_index,
                        &next,
                        Some(&attempt.row),
                    )
                    .await;
                if moved {
                    source.note_attempt_failure(handle, Reason::QueueGaveWay);
                    tracing::info!(task_id, "queued copy gave way to the next one");
                }
                moved
            }
            Err(error) => {
                tracing::info!(task_id, %error, "no other copy to give way to; still waiting");
                false
            }
        }
    }

    /// Fail one attempt over to the next candidate: hand the attempt to
    /// `cleanup_pass` for deferred discard and requeue the task in one
    /// write, so the next pass enqueues the following candidate without
    /// stalling `poll_round` on client DELETEs. The write holds only while
    /// the attempt is unchanged since it was read; only then is the failed
    /// release blocklisted under `quarantine` (never for a reason that says
    /// nothing against the source). Answers whether the attempt failed over.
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
    ) -> bool {
        let attempt_id = attempt.id.clone();
        let revision = attempt.row_revision;
        let task_id = task.id.clone();
        let (reason, text) = (outcome.reason, outcome.text.to_owned());
        let error_code = (reason == Reason::NeverStarted).then_some(Reason::NeverStarted.code());
        let failed_over = self
            .step("downloads.fail_over", move |store| {
                store
                    .transition_attempt(
                        &attempt_id,
                        revision,
                        AttemptState::CleanupPending,
                        now,
                        Some(AttemptDisposition::Discard),
                        error_code,
                        true,
                    )?
                    .ok_or_else(|| {
                        StoreError::InvalidTransition(format!(
                            "attempt {attempt_id} changed before it could fail over"
                        ))
                    })?;
                store.reset_task_progress(&task_id, now)?;
                store.transition_task(
                    &task_id,
                    TaskStatus::Queued,
                    now,
                    Some(TaskOutcome::new(reason, &text)),
                )
            })
            .await
            .is_some();
        if !failed_over {
            return false;
        }
        source.note_attempt_failure(handle, outcome.reason);
        if let Some(quarantine) = quarantine
            && outcome.reason.against_source()
        {
            self.quarantine_failed(task, attempt, handle, quarantine, outcome, now)
                .await;
        }
        if let Ok(mut cache) = self.poll_cache.lock() {
            cache.remove(&attempt.id);
        }
        if let Ok(mut waits) = self.landing_waits.lock() {
            waits.remove(&attempt.id);
        }
        true
    }

    /// Blocklist a failed release by source identity, scoped to the album
    /// for retry-clearing, with the outcome that failed it.
    pub(super) async fn quarantine_failed(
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
        (outcome, verdict_quarantine(outcome, source, &progress))
    }

    fn enqueued() -> PollMemory {
        PollMemory::enqueued("t", 0.0, &Queue { local: false })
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
        let mut memory = PollMemory::reseeded("t", 0.0, 10.0 * MINUTE, 0, &local);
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
            verdict_quarantine(WatchdogOutcome::Deadline, &local, &at_client()),
            blocklist
        );

        let elsewhere = Queue { local: false };
        // A client can positively report owning this job even when an absent job
        // on the same adapter still needs the materialization watchdog.
        let mut memory = enqueued();
        assert_eq!(
            judge(&elsewhere, &mut memory, at_client(), 120.0, false),
            (WatchdogOutcome::QueuedTimeout, None)
        );
        let mut memory = PollMemory::reseeded("t", 0.0, 10.0 * MINUTE, 0, &elsewhere);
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
