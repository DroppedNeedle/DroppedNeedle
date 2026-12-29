//! The enqueue pass: queued tasks below the concurrency cap search and
//! enqueue through the source order, journaling each attempt.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use futures_util::stream::{FuturesUnordered, StreamExt};

use super::poll::PollMemory;
use super::{Attempt, DownloadWorker, Pass, failover_exhausted, handled_count, live_attempt};
use crate::dispatch::DispatchOrigin;
use crate::downloads::source_tag::SourceTag;
use crate::downloads::sources::{DownloadSource, SourceError, SourceHandle};
use crate::downloads::state::{AttemptDisposition, AttemptState, TaskStatus};
use crate::downloads::store::{AttemptRow, StoreError, TaskOutcome, TaskRow};
use crate::reason::Reason;
use crate::target::reasons::TrackReason;

/// Song lookups that run at once, each holding a transfer slot until it
/// starts a download or fails. Three is the default transfer cap; slskd
/// searches one at a time under its own permit, so more would only queue.
const MAX_TRACK_LOOKUPS: usize = 3;

/// Enqueue backoff after a pass where no source could serve a task.
const ENQUEUE_BACKOFF_SECONDS: f64 = 15.0 * 60.0;

/// How long a source's refusal stands while another source is away, so a
/// waiting download keeps trying the away source every 15 minutes without
/// asking sources that already answered nothing 96 times a day. A blocklist
/// removal is seen at the latest after this wait.
const REFUSAL_COOLDOWN_SECONDS: f64 = 6.0 * 3_600.0;

/// One queued task's next try and fresh per-source refusals.
#[derive(Debug, Default)]
pub(super) struct Waiting {
    until: f64,
    asked_under: (f64, i64),
    refused: HashMap<SourceTag, (Reason, f64)>,
}

/// What a copy that gave way to the next one logs as the task's outcome.
const GAVE_WAY_NOTE: &str = "queued at the peer past the preferred-quality wait";

/// What `downloads.enqueued` decided inside its transaction.
enum Journaled {
    Stored,
    AlreadyTerminal,
}

/// Precedence when multiple sources reject the same task: a source that did
/// not answer outweighs a copy blocked by settings (so a transient outage is
/// never masked by another source's disallowed copy), which outweighs a
/// track-specific album-path reason, which outweighs finding only non-upgrade
/// copies, which outweighs other source failures, which outweigh generic
/// absence.
fn rejection_precedence(reason: Reason) -> u8 {
    if reason == Reason::SourceUnanswered {
        5
    } else if reason == Reason::NothingAllowed {
        4
    } else if TrackReason::from_reason(reason).is_some() {
        3
    } else if reason == Reason::NoBetterCopy {
        2
    } else if reason == Reason::NoSource {
        0
    } else {
        1
    }
}

fn fold_rejection(reason: &mut Option<Reason>, refused: Reason) {
    if reason.is_none_or(|current| rejection_precedence(refused) > rejection_precedence(current)) {
        *reason = Some(refused);
    }
}

impl DownloadWorker {
    /// Enqueue queued tasks while under the concurrency cap, songs someone
    /// asked for first. With no source on, the queue is held as it is.
    /// Answers how many tasks now hold a transfer slot.
    pub(super) async fn enqueue_pass(self: &Arc<Self>, pass: &Pass) -> usize {
        if pass.sources.is_empty() {
            // No source is on: queued tasks wait untouched, with no look,
            // no enqueue key and no backoff spent, so the first pass after
            // one is turned on starts them.
            return 0;
        }
        // The same while the library folder cannot take files: the
        // download would only wait to land.
        if pass.library.is_some() {
            return 0;
        }
        let Some(live) = self
            .read_step("downloads.live", |store| {
                store.list_active(&[TaskStatus::Downloading, TaskStatus::Processing])
            })
            .await
        else {
            // Without the live count the cap cannot hold; skip this pass.
            return 0;
        };
        // A wake from here on means the queue changed (a song someone asked
        // for, say): it is read again before the next lookup starts.
        let mut wakes = self.journal.worker_wakes();
        let Some(queued) = self
            .read_step("downloads.queued", |store| store.queued_for_worker())
            .await
        else {
            return 0;
        };
        self.prune_queue_memory(&queued);
        let mut budget = pass
            .config
            .max_concurrent_downloads
            .saturating_sub(live.len());
        let mut queue = VecDeque::from(queued);
        let mut tried = HashSet::new();
        let mut pending = FuturesUnordered::new();
        // An album runs alone, in its place in the queue.
        let mut album = false;
        let mut enqueued = 0;
        loop {
            // An in-flight lookup reserves one available transfer slot until
            // it fails or journals a handle.
            let slots = budget.min(MAX_TRACK_LOOKUPS);
            if !album && pending.len() < slots && wakes.has_changed().unwrap_or(false) {
                wakes.mark_unchanged();
                if let Some(fresh) = self
                    .read_step("downloads.queued", |store| store.queued_for_worker())
                    .await
                {
                    queue = VecDeque::from(fresh);
                }
            }
            while !album && pending.len() < slots {
                let Some(task) = queue.pop_front() else {
                    break;
                };
                if tried.contains(&task.id) {
                    continue;
                }
                if task.download_type != "track" {
                    if !pending.is_empty() {
                        queue.push_front(task);
                        break;
                    }
                    album = true;
                }
                tried.insert(task.id.clone());
                pending.push(async move { self.enqueue_one(pass, &task).await });
            }
            let Some(started) = pending.next().await else {
                break;
            };
            album = false;
            if started {
                budget = budget.saturating_sub(1);
                enqueued += 1;
            }
        }
        enqueued
    }

    /// Forget backoff and warning marks for tasks that left the queue.
    fn prune_queue_memory(&self, queued: &[TaskRow]) {
        let ids: HashSet<&str> = queued.iter().map(|task| task.id.as_str()).collect();
        if let Ok(mut waits) = self.enqueue_wait.lock() {
            waits.retain(|task_id, _| ids.contains(task_id.as_str()));
        }
        if let Ok(mut warned) = self.unsearchable_warned.lock() {
            warned.retain(|task_id| ids.contains(task_id.as_str()));
        }
        if let Ok(mut looked) = self.reviews.looked.lock() {
            looked.retain(|task_id| ids.contains(task_id.as_str()));
        }
        if let Ok(mut held) = self.reviews.relook_after.lock() {
            held.retain(|task_id, _| ids.contains(task_id.as_str()));
        }
    }

    /// Enqueue one queued task. Answers whether the task holds a transfer
    /// slot.
    async fn enqueue_one(self: &Arc<Self>, pass: &Pass, task: &TaskRow) -> bool {
        let now = self.now_unix_f64();
        if self.landing_in_flight(&task.id) {
            return false;
        }
        if Self::parked(task) {
            if task.origin == DispatchOrigin::Upgrade {
                self.settle_upgrade(task, now).await;
            } else {
                // Any other parked task waits for its owner's pick, and is
                // looked at again when due.
                self.start_relook(pass, task);
            }
            return false;
        }
        if task.artist_name.trim().is_empty() && task.album_title.trim().is_empty() {
            // Edition asks carry no searchable names until the catalog
            // port lands; warn once per task and leave the row queued.
            let fresh = self
                .unsearchable_warned
                .lock()
                .map(|mut warned| warned.insert(task.id.clone()))
                .unwrap_or(false);
            if fresh {
                tracing::warn!(
                    task_id = %task.id,
                    "download task has no searchable names; leaving queued"
                );
            }
            return false;
        }
        if let Some(until) = self
            .enqueue_wait
            .lock()
            .ok()
            .and_then(|waits| waits.get(&task.id).map(|wait| wait.until))
            && now < until
        {
            return false;
        }
        let Some(attempts) = self.attempts(&task.id).await else {
            // Without the attempt list the next index is unknown; never
            // guess index 0 and re-post a transfer.
            return false;
        };
        if live_attempt(&attempts).is_some() {
            // A pollable attempt exists; the poll pass owns this task.
            // Queued rows in that state just missed their transition.
            let task_id = task.id.clone();
            // Its existing client job occupies a slot even if the state write needs retrying.
            self.step("downloads.resume_live", move |store| {
                store.transition_task(&task_id, TaskStatus::Downloading, now, None)
            })
            .await;
            return true;
        }
        if attempts.iter().any(|attempt| {
            attempt.row.state == AttemptState::CleanupPending && attempt.row.cleanup_failures == 0
        }) {
            // A copy that failed over is cleaned up before its successor is
            // added, so the client never holds both under one name. The
            // next pass's cleanup runs first; a cleanup that failed lets
            // the successor go ahead.
            return false;
        }
        let handled = handled_count(&attempts, None);
        if failover_exhausted(handled, pass.config.max_failover_attempts) {
            self.fail_unserved(task, &attempts, now, None).await;
            return false;
        }
        if handled == 0 && task.search_job_id.is_none() && self.start_review(pass, task) {
            // The look runs off the pass; the next pass picks up its link,
            // or leaves the task parked.
            return false;
        }
        // The key marks the window between the client add and the attempt
        // journal write. A repeat claim means a crash landed in it: the
        // enqueue below re-attaches (usenet probes queue and history by the
        // deterministic job name; slskd re-enqueues by content) instead of
        // starting a second transfer.
        let key = format!("enqueue:{}:{handled}", task.id);
        let task_id = task.id.clone();
        let Some(fresh) = self
            .step("downloads.enqueue_key", move |store| {
                store.claim_key(&key, &task_id, "enqueue", now)
            })
            .await
        else {
            return false;
        };
        if !fresh {
            tracing::info!(task_id = %task.id, attempt = handled, "resuming an interrupted enqueue");
        }
        let stamp = (task.updated_at, pass.settings_stamp);
        let prior = self
            .enqueue_wait
            .lock()
            .ok()
            .and_then(|waits| {
                waits
                    .get(&task.id)
                    .filter(|wait| wait.asked_under == stamp)
                    .map(|wait| wait.refused.clone())
            })
            .unwrap_or_default();
        let mut refused = HashMap::new();
        let mut every_source_refused = true;
        // The soonest retry a source asked for, timed from its answer: a
        // paced or unavailable source sets it, and the task's next try waits
        // it out instead of the flat backoff.
        let mut retry_at: Option<f64> = None;
        // A track's reason from the album path becomes the task's outcome
        // when nothing can serve it.
        let mut reason: Option<Reason> = None;
        let mut sources = pass.ordered_sources();
        // A task started from a manual pick tries the picked source first.
        if handled == 0
            && task.search_job_id.is_some()
            && task.candidate_index.is_some()
            && let Some(at) = sources
                .iter()
                .position(|source| source.tag() == task.source)
        {
            let picked = sources.remove(at);
            sources.insert(0, picked);
        }
        for source in sources {
            let tag = source.tag();
            if let Some(&(why, at)) = prior.get(&tag)
                && now >= at
                && now - at < REFUSAL_COOLDOWN_SECONDS
            {
                fold_rejection(&mut reason, why);
                refused.insert(tag, (why, at));
                continue;
            }
            // Re-check task status before calling the download client: a task
            // cancelled while waiting in this pass must never start a new job.
            match self.journal.read_task(&task.id).await {
                Ok(Some(fresh)) if fresh.status == TaskStatus::Queued => {}
                Ok(_) => return false,
                Err(error) => {
                    tracing::warn!(
                        task_id = %task.id,
                        %error,
                        "task re-read failed; enqueue skipped"
                    );
                    return false;
                }
            }
            // Each source walks its own candidate list: the index is the
            // number of attempts this source already handled.
            let source_index = handled_count(&attempts, Some(&tag));
            match source.enqueue(&task.id, source_index).await {
                Ok(handle) => {
                    return self
                        .journal_enqueued(task, source, handled, source_index, &handle, None)
                        .await;
                }
                Err(SourceError::Rejected {
                    reason: Reason::Cancelled,
                    ..
                }) => {
                    return false;
                }
                Err(SourceError::LocalFault(detail)) => {
                    // Our side is broken (disk, mount): back off without
                    // blocklisting a healthy release or trying the other
                    // side onto the same broken mount.
                    tracing::warn!(task_id = %task.id, %detail, "enqueue local fault");
                    self.backoff(&task.id, self.now_unix_f64());
                    return false;
                }
                Err(error) => {
                    match &error {
                        SourceError::Rejected { reason: why, .. } => {
                            fold_rejection(&mut reason, *why);
                            // A search nobody answered says nothing about
                            // the release: ask again at the next try.
                            if *why != Reason::SourceUnanswered {
                                refused.insert(tag, (*why, self.now_unix_f64()));
                            }
                        }
                        // A paced source named how long to wait; one that
                        // did not, and an unavailable one, fall back to
                        // the flat backoff.
                        SourceError::Paced { retry_after, .. } => {
                            every_source_refused = false;
                            let seconds = retry_after.map_or(ENQUEUE_BACKOFF_SECONDS, |seconds| {
                                (seconds as f64).clamp(1.0, 86_400.0)
                            });
                            let deadline = self.now_unix_f64() + seconds;
                            retry_at =
                                Some(retry_at.map_or(deadline, |current| current.min(deadline)));
                        }
                        SourceError::Unavailable(_) => {
                            every_source_refused = false;
                            let deadline = self.now_unix_f64() + ENQUEUE_BACKOFF_SECONDS;
                            retry_at =
                                Some(retry_at.map_or(deadline, |current| current.min(deadline)));
                            self.wake_probes();
                        }
                        // Handled above; a local fault never says the
                        // release is gone.
                        SourceError::LocalFault(_) => every_source_refused = false,
                    }
                    tracing::warn!(
                        task_id = %task.id,
                        source = %source.tag(),
                        %error,
                        "enqueue failed; trying the next source"
                    );
                }
            }
        }
        if every_source_refused && !pass.sources.is_empty() {
            // Every configured source answered that it has nothing for
            // this release: the candidate lists are spent.
            self.fail_unserved(task, &attempts, now, reason).await;
            return false;
        }
        let until = retry_at.unwrap_or_else(|| self.now_unix_f64() + ENQUEUE_BACKOFF_SECONDS);
        if let Ok(mut waits) = self.enqueue_wait.lock() {
            waits.insert(
                task.id.clone(),
                Waiting {
                    until,
                    asked_under: stamp,
                    refused,
                },
            );
        }
        false
    }

    /// Settle a parked upgrade: it never waits for a pick. Doing nothing
    /// keeps the library copy, so it ends as stopped with "no better copy",
    /// and the album rests under the upgrade back-off before the sweep
    /// looks again. A person's request that joined the upgrade keeps it
    /// waiting for their pick, as any request does.
    async fn settle_upgrade(&self, task: &TaskRow, now: f64) {
        self.settle_upgrade_now(&task.id, now).await;
    }

    /// Atomically settle an unserved, unpicked queued upgrade as cancelled
    /// with `Reason::NoBetterCopy`. Returns `true` when this call settled the
    /// task, or `false` when it was already picked, moved on, or joined by a
    /// user request.
    pub(super) async fn settle_upgrade_now(&self, task_id: &str, now: f64) -> bool {
        let task_id = task_id.to_owned();
        self.step("downloads.settle_upgrade", move |store| {
            // A person's pick since the pass read the queue stands.
            let still_parked = store.get_task(&task_id)?.is_some_and(|task| {
                task.status == TaskStatus::Queued && task.candidate_index.is_none()
            });
            if !still_parked {
                return Ok(false);
            }
            let serves_request: bool = store.conn().query_row(
                crate::downloads::sql::TASK_SERVES_REQUEST.text(),
                [&task_id],
                |row| row.get(0),
            )?;
            if serves_request {
                return Ok(false);
            }
            store.finalize_task_and_attempt(
                &task_id,
                TaskStatus::Cancelled,
                now,
                Some(TaskOutcome::new(
                    Reason::NoBetterCopy,
                    "no copy looked better than the library's",
                )),
                None,
                true,
            )?;
            Ok(true)
        })
        .await
        .unwrap_or(false)
    }

    /// Settle a task no source can serve any more, keeping its last
    /// attempt. Earlier landings decide how: tracks imported along the way
    /// make it partial, held files make it a failure held for review,
    /// else the track's reason from the album path or no source could
    /// serve it.
    async fn fail_unserved(
        &self,
        task: &TaskRow,
        attempts: &[Attempt],
        now: f64,
        reason: Option<Reason>,
    ) {
        let task_id = task.id.clone();
        let is_upgrade = task.origin == DispatchOrigin::Upgrade;
        let last_attempt = attempts.last().map(|attempt| attempt.row.id.clone());
        // The history and the settle share one transaction: a history that
        // cannot be read settles nothing and the next pass tries again, so
        // imported tracks never end as a plain failure.
        let settled = self
            .step("downloads.fail_unserved", move |store| {
                let history = store.landing_history(&task_id)?;
                let (status, outcome, text) = if history.files_imported > 0 {
                    (
                        TaskStatus::Partial,
                        Reason::TracksMissing,
                        "imported what was found; no source had the rest".to_owned(),
                    )
                } else if let Some(held) = history.held_reason {
                    (
                        TaskStatus::Failed,
                        held,
                        format!("Held for review: {}", held.message()),
                    )
                } else if is_upgrade
                    && let Some(r @ (Reason::NoBetterCopy | Reason::SourceUnanswered)) = reason
                {
                    let serves_request: bool = store.conn().query_row(
                        crate::downloads::sql::TASK_SERVES_REQUEST.text(),
                        [&task_id],
                        |row| row.get(0),
                    )?;
                    if serves_request {
                        (
                            TaskStatus::Failed,
                            r,
                            format!("{r}: {} {}", r.message(), r.action()),
                        )
                    } else {
                        (
                            TaskStatus::Cancelled,
                            Reason::NoBetterCopy,
                            "no copy looked better than the library's".to_owned(),
                        )
                    }
                } else {
                    let reason = reason.unwrap_or(Reason::NoSource);
                    let text = match reason {
                        Reason::NoSource => "no source could serve this release".to_owned(),
                        other => format!("{other}: {} {}", other.message(), other.action()),
                    };
                    (TaskStatus::Failed, reason, text)
                };
                store.finalize_task_and_attempt(
                    &task_id,
                    status,
                    now,
                    Some(TaskOutcome::new(outcome, &text)),
                    last_attempt.as_deref(),
                    true,
                )?;
                Ok(status)
            })
            .await;
        let Some(status) = settled else {
            return;
        };
        match status {
            TaskStatus::Partial => {
                crate::plugin_events::download_event(
                    &self.plugins,
                    droppedneedle_plugins::runtime::EventKind::DownloadCompleted,
                    task,
                    &task.source,
                    "partial",
                );
            }
            TaskStatus::Failed => {
                crate::plugin_events::download_event(
                    &self.plugins,
                    droppedneedle_plugins::runtime::EventKind::DownloadFailed,
                    task,
                    &task.source,
                    "failed",
                );
            }
            TaskStatus::Cancelled
            | TaskStatus::Queued
            | TaskStatus::Downloading
            | TaskStatus::Processing
            | TaskStatus::Completed => {}
        }
    }

    /// Journal one successful enqueue: the attempt row, the task's source
    /// and Soulseek peer moved to the attempt's and the Downloading
    /// transition in one write, then fresh poll memory. A copy that gives
    /// way names the live attempt it `replaces`: that attempt is handed to
    /// cleanup for discarding, and the task's outcome says why, in the same
    /// write. If the attempt id is already taken (another writer journaled
    /// this slot), the new client job is aborted so it never runs
    /// untracked. A journaled attempt wakes the poll job. Answers whether
    /// the attempt was journaled.
    pub(super) async fn journal_enqueued(
        &self,
        task: &TaskRow,
        source: &Arc<dyn DownloadSource>,
        attempt_number: i64,
        source_index: i64,
        handle: &SourceHandle,
        replaces: Option<&AttemptRow>,
    ) -> bool {
        let now = self.now_unix_f64();
        let handle_json = match serde_json::to_string(handle) {
            Ok(json) => json,
            Err(error) => {
                tracing::error!(task_id = %task.id, %error, "client handle encode failed");
                return false;
            }
        };
        let attempt_id = format!("{}-a{attempt_number}", task.id);
        let journaled_id = attempt_id.clone();
        let task_id = task.id.clone();
        let journal_source = source.tag().to_string();
        let peer = (source.tag() == SourceTag::Soulseek && !handle.username.is_empty())
            .then(|| handle.username.clone());
        let job_name = handle.job_name.clone();
        let replaced = replaces.map(|attempt| (attempt.id.clone(), attempt.row_revision));
        let journaled = self
            .step("downloads.enqueued", move |store| {
                if store
                    .get_task(&task_id)?
                    .is_some_and(|t| t.status.is_terminal())
                {
                    return Ok(Journaled::AlreadyTerminal);
                }
                let outcome = match &replaced {
                    Some((replaced_id, revision)) => {
                        // A copy that changed since it was polled is left
                        // alone: the write rolls back and the new job is
                        // aborted.
                        store
                            .transition_attempt(
                                replaced_id,
                                *revision,
                                AttemptState::CleanupPending,
                                now,
                                Some(AttemptDisposition::Discard),
                                None,
                                true,
                            )?
                            .ok_or_else(|| {
                                StoreError::InvalidTransition(format!(
                                    "attempt {replaced_id} changed before it could give way"
                                ))
                            })?;
                        Some(TaskOutcome::new(Reason::QueueGaveWay, GAVE_WAY_NOTE))
                    }
                    None => None,
                };
                store.insert_attempt(
                    &journaled_id,
                    &task_id,
                    &journal_source,
                    source_index,
                    &job_name,
                    &handle_json,
                    AttemptState::Acquiring,
                    now,
                )?;
                store.reset_task_progress(&task_id, now)?;
                store.set_task_source(&task_id, &journal_source, peer.as_deref(), now)?;
                store.transition_task(&task_id, TaskStatus::Downloading, now, outcome)?;
                Ok(Journaled::Stored)
            })
            .await;
        match journaled {
            Some(Journaled::Stored) => {}
            Some(Journaled::AlreadyTerminal) => {
                tracing::debug!(
                    task_id = %task.id,
                    "task became terminal during enqueue; aborting untracked client job"
                );
                if let Err(error) = source.abort(handle).await {
                    tracing::warn!(task_id = %task.id, %error, "untracked client job abort failed");
                }
                return false;
            }
            None => {
                if let Err(error) = source.abort(handle).await {
                    tracing::warn!(task_id = %task.id, %error, "untracked client job abort failed");
                }
                return false;
            }
        }
        crate::plugin_events::download_event(
            &self.plugins,
            droppedneedle_plugins::runtime::EventKind::DownloadStarted,
            task,
            &source.tag().to_string(),
            "started",
        );
        if let Ok(mut cache) = self.poll_cache.lock() {
            cache.insert(
                attempt_id,
                PollMemory::enqueued(&task.id, now, source.as_ref()),
            );
        }
        self.wake_poll();
        true
    }

    /// Push one task's next enqueue attempt out by the backoff window.
    fn backoff(&self, task_id: &str, now: f64) {
        self.wait_until(task_id, now + ENQUEUE_BACKOFF_SECONDS);
    }

    /// Leave one task alone until `at` (unix seconds).
    pub(super) fn wait_until(&self, task_id: &str, at: f64) {
        if let Ok(mut waits) = self.enqueue_wait.lock() {
            waits.entry(task_id.to_owned()).or_default().until = at;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejection_precedence_orders_settings_track_upgrade_and_absence() {
        let ordered = [
            Reason::SourceUnanswered,
            Reason::NothingAllowed,
            Reason::TrackNotFound,
            Reason::NoBetterCopy,
            Reason::DownloadFailed,
            Reason::NoSource,
        ];
        for pair in ordered.windows(2) {
            assert!(
                rejection_precedence(pair[0]) > rejection_precedence(pair[1]),
                "{} must outrank {}",
                pair[0],
                pair[1]
            );
        }
        assert_eq!(
            rejection_precedence(Reason::ClientDropped),
            rejection_precedence(Reason::DownloadFailed)
        );
        assert_eq!(
            rejection_precedence(Reason::AccountRefused),
            rejection_precedence(Reason::DownloadFailed)
        );
    }
}
