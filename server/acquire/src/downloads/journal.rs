//! The download journal's one way in: reads on the read pool, writes on the
//! shared writer lane, both through [`DownloadStore`] and failing with
//! [`StoreError`].

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use droppedneedle_kernel::db::Lane;
use droppedneedle_kernel::runtime_config::{Live, sections::DownloadPolicy};

use super::quarantine::{Blocklist, QUARANTINE_TTL_SECONDS};
use super::queue_rows::{ActivitySummary, ListFilter, QueueTask, TaskFacts, Viewer};
use super::source_tag::SourceTag;
use super::sources::SourceHandle;
use super::state::TaskStatus;
use super::store::{
    AttemptRow, DownloadStore, ItemHolder, QuarantineRow, RejectedCopiesFilter, RetryAnchor,
    StoreError, TaskRow,
};
use crate::db::AcquireDb;
use crate::dispatch::DispatchOrigin;
use crate::flows::seams::TickSink;
use crate::held::store::HeldRows;
use crate::requests::settle::announce_fulfilled;

/// The download journal. Every write is one transaction on the shared
/// writer lane, so multi-statement steps (claim a key and insert its task,
/// settle a task and its attempt and the requests it served) commit
/// together or not at all. Every read runs on the read pool and never
/// waits for a write. Requests a write brought to the library are
/// announced on `ticks` once it commits.
#[derive(Clone)]
enum RetryLimitSource {
    Live(Live<DownloadPolicy>),
    Unset,
}

impl RetryLimitSource {
    fn policy(&self) -> Option<DownloadPolicy> {
        let Self::Live(live) = self else {
            return None;
        };
        live.read().map(|policy| (**policy).clone())
    }

    fn retry_policy(&self) -> Option<super::watchdog::RetryPolicy> {
        self.policy()
            .map(|policy| super::watchdog::RetryPolicy::from_policy(&policy))
    }
}

#[derive(Clone)]
pub struct Journal {
    db: AcquireDb,
    ticks: Arc<dyn TickSink>,
    /// Live download policy for reading [`super::watchdog::RetryPolicy`] on terminal failures.
    retry_limit: RetryLimitSource,
    /// Wakes the download worker when its queue changes.
    wake: tokio::sync::watch::Sender<u64>,
}

impl Journal {
    /// Journal over the application database, announcing fulfilled
    /// requests on `ticks`.
    pub fn new(db: AcquireDb, ticks: Arc<dyn TickSink>) -> Self {
        Self {
            db,
            ticks,
            retry_limit: RetryLimitSource::Unset,
            wake: tokio::sync::watch::Sender::new(0),
        }
    }

    /// Production constructor with a live download policy handle so terminal
    /// failures respect the effective retry policy.
    pub fn open(db: AcquireDb, ticks: Arc<dyn TickSink>, policy: Live<DownloadPolicy>) -> Self {
        Self {
            db,
            ticks,
            retry_limit: RetryLimitSource::Live(policy),
            wake: tokio::sync::watch::Sender::new(0),
        }
    }

    /// Run the download worker's next pass now. A pass under way reads the
    /// queue again before its next lookup.
    pub(crate) fn wake_worker(&self) {
        self.wake
            .send_modify(|count| *count = count.wrapping_add(1));
    }

    /// Follow the worker wakes from now on.
    pub(crate) fn worker_wakes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.wake.subscribe()
    }

    /// The database, for the stores beside the journal that share it.
    pub fn db(&self) -> &AcquireDb {
        &self.db
    }

    /// Snapshot of the live download policy, when wired with one.
    pub(crate) fn policy(&self) -> Option<DownloadPolicy> {
        self.retry_limit.policy()
    }

    /// Run one closure against the download store inside one background
    /// write transaction. A store error rolls the whole closure back.
    pub async fn run<R, F>(&self, name: &'static str, op: F) -> Result<R, StoreError>
    where
        R: Send + 'static,
        F: for<'a, 'b> FnOnce(&'a DownloadStore<'b>) -> Result<R, StoreError> + Send + 'static,
    {
        self.write(Lane::Background, name, op).await
    }

    /// Same as [`Self::run`] on the request-path lane.
    pub async fn run_foreground<R, F>(&self, name: &'static str, op: F) -> Result<R, StoreError>
    where
        R: Send + 'static,
        F: for<'a, 'b> FnOnce(&'a DownloadStore<'b>) -> Result<R, StoreError> + Send + 'static,
    {
        self.write(Lane::Foreground, name, op).await
    }

    async fn write<R, F>(&self, lane: Lane, name: &'static str, op: F) -> Result<R, StoreError>
    where
        R: Send + 'static,
        F: for<'a, 'b> FnOnce(&'a DownloadStore<'b>) -> Result<R, StoreError> + Send + 'static,
    {
        let notifications = self.db.notifications().clone();
        let retry_policy = self.retry_limit.retry_policy();
        let notify_mask = super::store::compute_notify_mask(notifications.as_ref());
        let (result, fulfilled) = self
            .db
            .db()
            .write(lane, name, move |tx| {
                let store = DownloadStore::for_write(tx, notify_mask, retry_policy);
                let result = op(&store)?;
                for event in store.take_notifications() {
                    notifications.record(tx, event)?;
                }
                Ok::<_, StoreError>((result, store.take_fulfilled()))
            })
            .await?;
        announce_fulfilled(
            self.ticks.as_ref(),
            fulfilled,
            crate::db::to_i64(self.db.now_epoch()),
        );
        Ok(result)
    }

    /// Run one closure against the download store on a read-pool
    /// connection, in one snapshot. Writes fail there: reads only.
    pub async fn read<R, F>(&self, name: &'static str, op: F) -> Result<R, StoreError>
    where
        R: Send + 'static,
        F: for<'a, 'b> FnOnce(&'a DownloadStore<'b>) -> Result<R, StoreError> + Send + 'static,
    {
        self.db
            .db()
            .read(name, move |conn| op(&DownloadStore::new(conn)))
            .await
    }

    /// Run one long-running closure against the download store on the long
    /// read pool, in one snapshot. Writes fail there: reads only.
    pub async fn read_long<R, F>(&self, name: &'static str, op: F) -> Result<R, StoreError>
    where
        R: Send + 'static,
        F: for<'a, 'b> FnOnce(&'a DownloadStore<'b>) -> Result<R, StoreError> + Send + 'static,
    {
        self.db
            .db()
            .read_long_async(name, move |conn| op(&DownloadStore::new(conn)))
            .await
    }

    /// One task, if it exists.
    pub async fn read_task(&self, task_id: &str) -> Result<Option<TaskRow>, StoreError> {
        let task_id = task_id.to_owned();
        self.read("downloads.task", move |store| store.get_task(&task_id))
            .await
    }

    /// Every task in one of `statuses`.
    pub async fn read_tasks_in(&self, statuses: &[TaskStatus]) -> Result<Vec<TaskRow>, StoreError> {
        let statuses = statuses.to_vec();
        self.read("downloads.tasks_in", move |store| {
            store.list_active(&statuses)
        })
        .await
    }

    /// The newest live task for one album.
    pub async fn read_active_for_album(
        &self,
        release_group_mbid: &str,
    ) -> Result<Option<TaskRow>, StoreError> {
        let key = release_group_mbid.to_owned();
        self.read("downloads.active_for_album", move |store| {
            store.newest_active_for_album(&key)
        })
        .await
    }

    /// Retryable tasks (see [`DownloadStore::list_retryable`]) that wait on
    /// no held file. A held task stays due until a person decides, so it is
    /// left out here rather than costing every pass a turn on the writer;
    /// the write that starts a retry asks again.
    pub async fn read_retryable(&self, max_retry_count: i64) -> Result<Vec<TaskRow>, StoreError> {
        self.read("downloads.retryable", move |store| {
            // Share one WAL snapshot so list_retryable and asks_holding agree
            // on which failed tasks are held right now.
            let mut tasks = store.list_retryable(max_retry_count)?;
            if tasks.is_empty() {
                return Ok(tasks);
            }
            let ids: Vec<String> = tasks.iter().map(|task| task.id.clone()).collect();
            let held = HeldRows::new(store.conn()).asks_holding(&ids)?;
            tasks.retain(|task| !held.contains(&task.id));
            Ok(tasks)
        })
        .await
    }

    /// Failed tasks no retry will touch again (see
    /// [`DownloadStore::list_settleable`]).
    pub async fn read_settleable(&self, max_retry_count: i64) -> Result<Vec<TaskRow>, StoreError> {
        self.read("downloads.settleable", move |store| {
            store.list_settleable(max_retry_count)
        })
        .await
    }

    /// Every attempt for a task, oldest first.
    pub async fn read_attempts(&self, task_id: &str) -> Result<Vec<AttemptRow>, StoreError> {
        let task_id = task_id.to_owned();
        self.read("downloads.attempts", move |store| {
            store.list_attempts(&task_id)
        })
        .await
    }

    /// One attempt's stored client handle, if any.
    pub async fn read_attempt_handle(
        &self,
        attempt_id: &str,
    ) -> Result<Option<String>, StoreError> {
        let attempt_id = attempt_id.to_owned();
        self.read("downloads.attempt_handle", move |store| {
            store.attempt_handle_json(&attempt_id)
        })
        .await
    }

    /// Stored handles of a task's attempts on one source.
    pub async fn read_source_handles(
        &self,
        task_id: &str,
        source: &SourceTag,
    ) -> Result<Vec<String>, StoreError> {
        let (task_id, source) = (task_id.to_owned(), source.to_string());
        self.read("downloads.source_handles", move |store| {
            store.source_handles(&task_id, &source)
        })
        .await
    }

    /// Stored handles and materialized path lists of active or preserved
    /// Soulseek attempts excluding `exclude_job_name` (when non-empty).
    pub async fn read_active_slskd_handles(
        &self,
        exclude_job_name: &str,
    ) -> Result<Vec<(String, String)>, StoreError> {
        let exclude = exclude_job_name.to_owned();
        self.read("downloads.active_slskd_handles", move |store| {
            store.active_slskd_handles(&exclude)
        })
        .await
    }

    /// Stored handles of active or preserved Soulseek attempts excluding
    /// `exclude_attempt_id`.
    pub async fn read_active_slskd_handles_except_attempt(
        &self,
        exclude_attempt_id: &str,
    ) -> Result<Vec<String>, StoreError> {
        let exclude = exclude_attempt_id.to_owned();
        self.read(
            "downloads.active_slskd_handles_except_attempt",
            move |store| store.active_slskd_handles_except_attempt(&exclude),
        )
        .await
    }

    /// Wait-spending deferred landing decision count for one attempt.
    pub async fn read_deferred_decision_count(
        &self,
        task_id: &str,
        attempt_id: &str,
    ) -> Result<u32, StoreError> {
        let (task_id, attempt_id) = (task_id.to_owned(), attempt_id.to_owned());
        self.read("downloads.deferred_decisions", move |store| {
            store.deferred_decision_count(&task_id, &attempt_id)
        })
        .await
    }

    /// Stored handles of Soulseek copies a landing turned down as the wrong
    /// album for one album (see [`DownloadStore::album_wrong_album_copies`]).
    pub async fn read_wrong_album_copies(
        &self,
        release_group_mbid: &str,
    ) -> Result<Vec<String>, StoreError> {
        let group = release_group_mbid.to_owned();
        self.read("downloads.wrong_album_copies", move |store| {
            store.album_wrong_album_copies(&group)
        })
        .await
    }

    /// Stored handles of Soulseek copies one task's landings held as a weak
    /// match (see [`DownloadStore::task_weak_match_copies`]).
    pub async fn read_weak_match_copies(&self, task_id: &str) -> Result<Vec<String>, StoreError> {
        let task_id = task_id.to_owned();
        self.read("downloads.weak_match_copies", move |store| {
            store.task_weak_match_copies(&task_id)
        })
        .await
    }

    /// Snapshot of finished Soulseek attempts awaiting a leftover sweep and
    /// every claiming Soulseek attempt (`handle_json`, `materialized_paths_json`).
    ///
    /// Both queries share one `read_long` WAL snapshot so a settled attempt
    /// cannot race past a newly-started claiming attempt between reads, and
    /// the hourly scan stays off the short request-path read pool. When no
    /// settled attempts wait in the batch, the claiming query is skipped.
    pub async fn read_slskd_leftover_snapshot(
        &self,
        after: i64,
        limit: i64,
        completed_before: f64,
    ) -> Result<(Vec<(i64, String)>, Vec<(String, String)>), StoreError> {
        self.read_long("downloads.slskd_leftover_snapshot", move |store| {
            let settled = store.slskd_settled_handles(after, limit, completed_before)?;
            if settled.is_empty() {
                return Ok((settled, Vec::new()));
            }
            let claiming = store.slskd_claiming_handles()?;
            Ok((settled, claiming))
        })
        .await
    }

    /// Mark finished Soulseek attempts as checked by the leftover sweep (see
    /// [`DownloadStore::mark_leftovers_checked`]).
    pub async fn mark_leftovers_checked(&self, rows: Vec<i64>) -> Result<(), StoreError> {
        self.run("downloads.mark_leftovers_checked", move |store| {
            store.mark_leftovers_checked(&rows)
        })
        .await
    }

    /// The attempts holding one client item against a caller's task (see
    /// [`DownloadStore::item_holders`]).
    pub async fn read_item_holders(
        &self,
        source: &SourceTag,
        prefix: &str,
        caller_task_id: &str,
    ) -> Result<Vec<ItemHolder>, StoreError> {
        let (source, prefix, caller) =
            (source.clone(), prefix.to_owned(), caller_task_id.to_owned());
        self.read("downloads.item_holders", move |store| {
            store.item_holders(&source, &prefix, &caller)
        })
        .await
    }

    /// The landed paths stored on one attempt, by source and job name.
    pub async fn read_stored_paths(
        &self,
        source: &SourceTag,
        job_name: &str,
    ) -> Result<Option<Vec<PathBuf>>, StoreError> {
        let (source, job_name) = (source.clone(), job_name.to_owned());
        self.read("downloads.stored_paths", move |store| {
            store.stored_paths(&source, &job_name)
        })
        .await
    }

    /// The release identities a task's attempts on one source already
    /// fetched, so its next attempt walks on to an untried release.
    pub async fn read_tried_releases(
        &self,
        task_id: &str,
        source: &SourceTag,
    ) -> Result<HashSet<String>, StoreError> {
        let mut tried = HashSet::new();
        for json in self.read_source_handles(task_id, source).await? {
            match serde_json::from_str::<SourceHandle>(&json) {
                Ok(handle) if !handle.release_identity.is_empty() => {
                    tried.insert(handle.release_identity);
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(task_id, %error, "stored handle does not decode");
                }
            }
        }
        Ok(tried)
    }

    /// One source's live blocklist.
    pub async fn read_blocklist(
        &self,
        source: &SourceTag,
        now: f64,
    ) -> Result<Blocklist, StoreError> {
        let live = self
            .read_quarantine_set(now, QUARANTINE_TTL_SECONDS)
            .await?;
        Ok(Blocklist::for_source(source, live))
    }

    /// What an automatic pick for `task` skips on one source: the live
    /// blocklist, plus the copies a landing turned down for the task's
    /// album (as not better only when the task is an upgrade, the one
    /// download that compares with the library's copy).
    pub async fn read_automatic_blocklist(
        &self,
        task: &TaskRow,
        source: &SourceTag,
        now: f64,
    ) -> Result<Blocklist, StoreError> {
        let group = task.release_group_mbid.clone();
        let task_id = task.id.clone();
        let not_better = task.origin == DispatchOrigin::Upgrade;
        let policy = self.policy().unwrap_or_default();
        let mut filter = RejectedCopiesFilter::from_policy(&policy, not_better);
        let live = self
            .read("downloads.automatic_blocklist", move |store| {
                // One WAL snapshot so the plan and rejected copies agree.
                if store.task_plan(&task_id)?.is_health_replace() {
                    filter.corrupt = true;
                    filter.suspect_transcode = true;
                }
                let mut live = store.load_quarantine_set(now, QUARANTINE_TTL_SECONDS)?;
                live.extend(
                    store
                        .album_rejected_copies_filtered(&group, filter)?
                        .pairs(),
                );
                Ok(live)
            })
            .await?;
        Ok(Blocklist::for_source(source, live))
    }

    /// Whether a client job still carries cleanup debt.
    pub async fn read_cleanup_debt(
        &self,
        source: &str,
        task_id: &str,
        job_name: &str,
    ) -> Result<bool, StoreError> {
        let (source, task_id, job_name) =
            (source.to_owned(), task_id.to_owned(), job_name.to_owned());
        self.read("downloads.cleanup_debt", move |store| {
            store.has_cleanup_debt(&source, &task_id, &job_name)
        })
        .await
    }

    /// Whether one task can be reimported.
    pub async fn read_reimportable(&self, task_id: &str) -> Result<bool, StoreError> {
        let task_id = task_id.to_owned();
        self.read("downloads.reimportable", move |store| {
            store.is_reimportable(&task_id)
        })
        .await
    }

    /// Whether a single's task held its file because only the album's
    /// track was found: its newest landing says so, or its file waits in
    /// the held list for that reason (the hold is written before the
    /// landing's decision, which may not have been recorded).
    pub async fn read_album_version_only(&self, task_id: &str) -> Result<bool, StoreError> {
        use crate::reason::Reason;
        let task_id = task_id.to_owned();
        self.read("downloads.album_version_only", move |store| {
            let decided = store
                .latest_import_decision(&task_id)?
                .filter(|row| row.outcome == crate::downloads::landing_rows::ImportOutcome::Held)
                .and_then(|row| row.reason_code);
            if decided == Some(Reason::AlbumVersionOnly) {
                return Ok(true);
            }
            let Some(task) = store.get_task(&task_id)? else {
                return Ok(false);
            };
            let Some(recording) = task.recording_mbid.as_deref() else {
                return Ok(false);
            };
            let held = crate::held::store::HeldRows::new(store.conn()).album_version_files(
                &task.user_id,
                recording,
                "",
            )?;
            Ok(held
                .iter()
                .any(|file| file.source_task_id.as_deref() == Some(task_id.as_str())))
        })
        .await
    }

    /// The retry anchor of one task while it is the newest for its target.
    pub async fn read_retry_anchor(
        &self,
        task_id: &str,
    ) -> Result<Option<RetryAnchor>, StoreError> {
        let task_id = task_id.to_owned();
        self.read("downloads.retry_anchor", move |store| {
            store.retry_anchor(&task_id)
        })
        .await
    }

    /// Newest task one owner started for an album or recording since a
    /// time (epoch seconds).
    pub async fn read_task_since(
        &self,
        owner: &str,
        kind: &str,
        key: &str,
        since: f64,
    ) -> Result<Option<String>, StoreError> {
        let (owner, kind, key) = (owner.to_owned(), kind.to_owned(), key.to_owned());
        self.read("downloads.task_since", move |store| {
            store.task_since(&owner, &kind, &key, since)
        })
        .await
    }

    /// Live `(source, identity)` quarantine pairs.
    pub async fn read_quarantine_set(
        &self,
        now: f64,
        ttl_seconds: f64,
    ) -> Result<Vec<(String, String)>, StoreError> {
        self.read("downloads.quarantine_set", move |store| {
            store.load_quarantine_set(now, ttl_seconds)
        })
        .await
    }

    /// One page of live quarantine groups, newest first, after keyset cursor
    /// `(quarantined_at_ms, id)`, plus the total count of live groups (both
    /// read on one WAL snapshot so page and total agree).
    pub async fn read_quarantine_page(
        &self,
        after: Option<(i64, i64)>,
        limit: usize,
    ) -> Result<(Vec<QuarantineRow>, u64), StoreError> {
        let now = self.db.now_unix_f64();
        self.read("downloads.quarantine_page", move |store| {
            store.quarantine_page(now, after, limit)
        })
        .await
    }

    /// The viewer's tasks, active first then newest first, plus the total
    /// count of matching visible tasks (the page and empty-offset count
    /// fallback share one WAL snapshot so page and total agree).
    pub async fn read_queue(
        &self,
        viewer: &Viewer,
        filter: &ListFilter,
    ) -> Result<(Vec<QueueTask>, i64), StoreError> {
        let (viewer, filter) = (viewer.clone(), filter.clone());
        self.read("downloads.queue", move |store| {
            store.queue_page(&viewer, &filter)
        })
        .await
    }

    /// One task as the queue view reads it, unscoped.
    pub async fn read_queue_task(&self, task_id: &str) -> Result<Option<QueueTask>, StoreError> {
        let task_id = task_id.to_owned();
        self.read("downloads.queue_task", move |store| {
            store.queue_task(&task_id)
        })
        .await
    }

    /// Facts for every task id given, keyed by task id.
    pub async fn read_task_facts(
        &self,
        task_ids: &[String],
    ) -> Result<std::collections::HashMap<String, TaskFacts>, StoreError> {
        let task_ids = task_ids.to_vec();
        self.read("downloads.task_facts", move |store| {
            store.task_facts(&task_ids)
        })
        .await
    }

    /// The viewer's activity summary.
    pub async fn read_activity_summary(
        &self,
        viewer: &Viewer,
    ) -> Result<ActivitySummary, StoreError> {
        let viewer = viewer.clone();
        self.read("downloads.activity_summary", move |store| {
            store.activity_summary(&viewer)
        })
        .await
    }

    /// The viewer's failed and short tasks still newest for their target.
    pub async fn read_newest_unsettled(&self, viewer: &Viewer) -> Result<Vec<TaskRow>, StoreError> {
        let viewer = viewer.clone();
        self.read("downloads.newest_unsettled", move |store| {
            store.newest_unsettled(&viewer)
        })
        .await
    }
}
