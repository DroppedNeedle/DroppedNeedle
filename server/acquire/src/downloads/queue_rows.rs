//! Journal rows behind the download queue view.
//!
//! Writes run on the writer lane through [`DownloadStore`]: live progress,
//! cancel and stop-retrying, retry successors, hiding settled rows and
//! removing quarantine entries. Reads run on the read pool through
//! [`super::journal::Journal`]: the scoped task list, the per-task attempt
//! and decision summaries the cards show, and the activity summary.
//!
//! "Scoped" means an admin sees every user's tasks, anyone
//! else only their own.

use std::collections::HashSet;

use droppedneedle_kernel::db::statement::ListLen;
use rusqlite::{OptionalExtension as _, Row, params};

use super::landing_rows::ImportOutcome;
use super::plan::TaskPlan;
use super::sql;
use super::state::TaskStatus;
use super::store::{DownloadStore, NewTask, StoreError, TaskRow};
use super::watchdog::RetryPolicy;
use crate::db::{ms_from_secs_f64 as ms, secs_f64_from_ms};
use crate::dispatch::DispatchOrigin;
use crate::edition::EditionMode;
use crate::held::store::{FileState, HeldEntryRef, HeldRows};
use crate::reason::Reason;
use crate::requests::settle::{
    clear_request_release, copy_is_short, land_library_copy, push_asked_events, relink,
};
use crate::requests::waits;

/// Tasks asked about held files or hidden per writer turn while clearing,
/// well under SQLite's limit on bound values and within the 500-row writer
/// chunk budget.
pub(super) const HELD_CHECK_CHUNK: usize = 500;

/// Why a failed task's retries stopped by themselves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetryStop {
    /// Another download, of any owner or origin, fetches the album: its id.
    Downloading(String),
    /// The library holds the album.
    InLibrary,
}

/// Who is looking at the queue.
#[derive(Debug, Clone)]
pub struct Viewer {
    pub user_id: String,
    /// Admins see and act on every user's tasks.
    pub admin: bool,
}

impl Viewer {
    /// `None` for admins (no owner filter), the user id otherwise.
    pub fn owner_filter(&self) -> Option<&str> {
        (!self.admin).then_some(self.user_id.as_str())
    }

    /// Whether this viewer may see and act on a task owned by `owner`.
    pub fn may_touch(&self, owner: &str) -> bool {
        self.admin || self.user_id == owner
    }
}

/// One poll's progress, as the task row stores it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProgressColumns {
    pub downloaded_bytes: i64,
    /// `None` keeps the stored total.
    pub total_bytes: Option<i64>,
    pub progress_percent: i64,
    pub files_total: i64,
    pub files_completed: i64,
    pub files_failed: i64,
    pub queue_position_start: Option<i64>,
    pub queue_position_end: Option<i64>,
    pub remote_queued: bool,
}

/// What stopping a task did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopped {
    /// A live task was cancelled; its transfer is aborted by the cleanup pass.
    Cancelled,
    /// A failed or short task will not be retried any more.
    RetriesStopped,
    /// Completed or already cancelled: nothing to stop.
    AlreadySettled,
}

/// What an album purge took out of the download journal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlbumPurge {
    /// Failed or short tasks that will no longer retry.
    pub retries_cancelled: usize,
    /// Held downloads discarded.
    pub held_removed: usize,
}

impl DownloadStore<'_> {
    /// Failed and short task ids of an album made at or before `removed_at`
    /// (unix seconds), read on the long pool before cancelling them by key.
    pub fn purge_album_task_ids(
        &self,
        release_group_mbid: &str,
        removed_at: f64,
    ) -> Result<Vec<String>, StoreError> {
        let mut stmt = self.conn.prepare_cached(sql::PURGE_ALBUM_TASK_IDS.text())?;
        let ids = stmt
            .query_map(params![release_group_mbid, ms(removed_at)], |row| {
                row.get(0)
            })?
            .collect::<Result<Vec<String>, _>>()?;
        Ok(ids)
    }

    /// Stop retrying each candidate in `task_ids` that is still failed or
    /// partial and made at or before `removed_at`, releasing kept files only
    /// for tasks this call transitioned to `cancelled`.
    pub fn cancel_purged_tasks(
        &self,
        task_ids: &[String],
        removed_at: f64,
        now: f64,
    ) -> Result<usize, StoreError> {
        if task_ids.is_empty() {
            return Ok(0);
        }
        let now_ms = ms(now);
        let removed_ms = ms(removed_at);
        let mut cancelled = Vec::new();
        {
            let mut cancel = self
                .conn
                .prepare_cached(sql::PURGE_ALBUM_TASK_BY_ID.text())?;
            for task_id in task_ids {
                if cancel.execute(params![task_id, now_ms, removed_ms])? > 0 {
                    cancelled.push(task_id.as_str());
                }
            }
        }
        // Files kept for "Retry import" go with the tasks that kept them.
        for task_id in &cancelled {
            self.release_task_kept(task_id, now)?;
        }
        Ok(cancelled.len())
    }

    /// Download-side cleanup after an album left the library at
    /// `removed_at` (unix seconds): its failed or short tasks in `task_ids`
    /// (pre-read via [`Self::purge_album_task_ids`] and bounded to a single
    /// chunk) stop retrying, the held files `gone` names (their copies already
    /// removed) are discarded, the entries in `claimed` are given
    /// back, and its blocklist entries go. Only rows made at or before the
    /// removal are touched, so a request made since keeps its own. Live
    /// tasks are left alone; they are cancelled per task so their
    /// transfers are torn down. The caller claims the entries first
    /// ([`HeldRows::claim_removed_album`]) and only then deletes their
    /// copies, so an entry a person took up is never touched.
    pub fn purge_album(
        &self,
        release_group_mbid: &str,
        removed_at: f64,
        task_ids: &[String],
        gone: &[i64],
        claimed: &[i64],
        now: f64,
    ) -> Result<AlbumPurge, StoreError> {
        let retries_cancelled = self.cancel_purged_tasks(task_ids, removed_at, now)?;
        let rows = HeldRows::new(self.conn);
        let now_ms = ms(now);
        let mut held_removed = 0;
        for &file in gone {
            held_removed += rows.resolve_claimed(file, FileState::Discarded, now_ms)?;
        }
        for &entry in claimed {
            rows.release(entry, now_ms)?;
        }
        self.conn.execute(
            sql::PURGE_ALBUM_QUARANTINE.text(),
            params![release_group_mbid, ms(removed_at)],
        )?;
        Ok(AlbumPurge {
            retries_cancelled,
            held_removed,
        })
    }

    /// The open held entry task `task_id` waits on, its own file's or
    /// another task's for the same ask
    /// ([`HeldRows::asks_holding_entries`]).
    pub fn task_held_entry(&self, task_id: &str) -> Result<Option<HeldEntryRef>, StoreError> {
        Ok(HeldRows::new(self.conn)
            .asks_holding_entries(&[task_id.to_owned()])?
            .remove(task_id))
    }

    /// The open held entry each of `task_ids` waits on, their own or
    /// another task's for the same ask, in one query.
    pub fn tasks_held_entries(
        &self,
        task_ids: &[String],
    ) -> Result<std::collections::HashMap<String, HeldEntryRef>, StoreError> {
        Ok(HeldRows::new(self.conn).asks_holding_entries(task_ids)?)
    }

    /// Store one poll's progress on a live task and stamp the poll.
    pub fn record_progress(
        &self,
        task_id: &str,
        progress: &ProgressColumns,
        now: f64,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            sql::RECORD_PROGRESS.text(),
            params![
                task_id,
                progress.downloaded_bytes,
                progress.total_bytes,
                progress.progress_percent,
                progress.files_total,
                progress.files_completed,
                progress.files_failed,
                progress.queue_position_start,
                progress.queue_position_end,
                progress.remote_queued,
                ms(now),
            ],
        )?;
        Ok(())
    }

    /// Stop one task. A live task is cancelled (its attempts go to cleanup
    /// with a discard disposition). A failed or short task is marked
    /// cancelled so the retry sweep skips it, and files kept for "Retry
    /// import" go to cleanup. Either way the owner no longer waits for the
    /// album, and their wanted watch on it stops too, so it cannot start the
    /// task again (issue #255: one action, no hidden second switch).
    pub fn stop_task(&self, task: &TaskRow, now: f64) -> Result<Stopped, StoreError> {
        let outcome = match task.status {
            TaskStatus::Queued | TaskStatus::Downloading | TaskStatus::Processing => {
                if self.cancel_task(&task.id, now)? {
                    Stopped::Cancelled
                } else {
                    Stopped::AlreadySettled
                }
            }
            TaskStatus::Failed | TaskStatus::Partial => {
                let changed = self
                    .conn
                    .execute(sql::STOP_RETRIES.text(), params![task.id, ms(now)])?;
                if changed == 0 {
                    Stopped::AlreadySettled
                } else {
                    self.release_task_kept(&task.id, now)?;
                    Stopped::RetriesStopped
                }
            }
            TaskStatus::Completed | TaskStatus::Cancelled => Stopped::AlreadySettled,
        };
        if outcome != Stopped::AlreadySettled {
            waits::end_for_owner(self, task)?;
            if !task.release_group_mbid.is_empty() {
                self.conn.execute(
                    sql::STOP_WATCH.text(),
                    params![task.release_group_mbid, task.user_id],
                )?;
                if task.download_type == "album"
                    && !matches!(
                        task.origin,
                        DispatchOrigin::Upgrade | DispatchOrigin::Edition
                    )
                {
                    self.conn.execute(
                        sql::NOTE_WATCH_REMOVED.text(),
                        params![task.release_group_mbid],
                    )?;
                }
            }
        }
        Ok(outcome)
    }

    /// A live task of any owner or origin fetching what `task` asks for
    /// (its album, or its recording for a track), if one runs.
    pub fn live_twin(&self, task_id: &str) -> Result<Option<String>, StoreError> {
        Ok(self
            .conn
            .query_row(sql::LIVE_TWIN.text(), params![task_id], |row| row.get(0))
            .optional()?)
    }

    /// Whether the library now holds the album a failed `task` was after,
    /// so its retries would only fetch what the library has. Only a whole
    /// album counts: a task asking for chosen tracks or for a library copy
    /// it was fetched for, one that landed part, and one whose ask landed
    /// part before (the library then holds that part) keep retrying.
    pub fn retry_already_held(&self, task: &TaskRow) -> Result<bool, StoreError> {
        if task.download_type != "album"
            || task.status != TaskStatus::Failed
            || task.release_group_mbid.trim().is_empty()
        {
            return Ok(false);
        }
        let plan = self.task_plan(&task.id)?;
        if !plan.album_wanted.is_empty() || plan.planned_album.is_some() {
            return Ok(false);
        }
        let landed_short: bool =
            self.conn
                .query_row(sql::ASK_LANDED_SHORT.text(), params![task.id], |row| {
                    row.get(0)
                })?;
        if landed_short {
            return Ok(false);
        }
        // A copy holding only some songs of the album is not what it asks for.
        let group = task.release_group_mbid.trim();
        Ok(
            droppedneedle_library::identity::reads::group_owned(self.conn, group)?
                && !copy_is_short(self.conn, group)?,
        )
    }

    /// Stop the retries of a failed or short task by itself because
    /// another download or the library already has its album. With a live
    /// download, the requests that followed `task` follow that one, as a
    /// new ask for the album would (a cancelled task's rows too: only a
    /// person's retry asks for that). An album the library holds lands for
    /// the people waiting for it. Answers whether the task stopped; a task
    /// already cancelled stays as it is.
    pub fn stop_retries(
        &self,
        task: &TaskRow,
        why: &RetryStop,
        now: f64,
    ) -> Result<bool, StoreError> {
        // An upgrade means the library holds the album, and it may place
        // nothing: that copy lands now rather than waiting for it.
        let held = match why {
            RetryStop::InLibrary => true,
            RetryStop::Downloading(live) => {
                let live = self.get_task(live)?;
                live.is_some_and(|live| live.origin == DispatchOrigin::Upgrade)
                    || self.retry_already_held(task)?
            }
        };
        let (outcome, log) = match why {
            RetryStop::Downloading(live) => {
                relink(self.conn, &task.id, live)?;
                (
                    Reason::AlreadyDownloading,
                    format!("retries stopped: download {live} already fetches this album"),
                )
            }
            RetryStop::InLibrary => (
                Reason::AlreadyInLibrary,
                "retries stopped: the library holds this album".to_owned(),
            ),
        };
        let changed = self.conn.execute(
            sql::STOP_RETRIES_BECAUSE.text(),
            params![task.id, ms(now), outcome.code(), log],
        )?;
        if held && let Some(key) = task.request_key() {
            let at_ms = ms(now);
            let (_, asked) = land_library_copy(self.conn, &key, &task.release_group_mbid, at_ms)?;
            push_asked_events(
                &mut self.notifications.borrow_mut(),
                asked,
                &key,
                at_ms,
                self.notify_mask,
            );
        }
        Ok(changed > 0)
    }

    /// Insert a retry successor of `source` unless it already exists. The
    /// edition pin, track identity and the plan's release, wanted tracks,
    /// planned copy and "Get it from the album" ride along, so a retry
    /// fetches and files the same, and the requests that followed `source`
    /// follow the successor and read downloading again. Answers whether a
    /// row was created.
    pub fn spawn_successor(
        &self,
        source: &TaskRow,
        successor: &NewTask,
        now: f64,
        drop_edition_pin: bool,
    ) -> Result<bool, StoreError> {
        if self.get_task(&successor.id)?.is_some() {
            return Ok(false);
        }
        let mut details = self.task_details(&source.id)?;
        let mut plan = self.task_plan(&source.id)?.for_successor();
        if drop_edition_pin {
            details.release_mbid = None;
            plan.release_mbid = None;
            plan.redirected_from = None;
            plan.planned_album = None;
            plan.album_wanted.clear();
            plan.health_replace = None;
            plan.edition_mode = Some(EditionMode::AnyOfGroup);
            plan.release_preferred = true;
        }
        if source.download_type == "track" {
            let recording = source.recording_mbid.clone().unwrap_or_default();
            self.insert_track_task(successor, &recording, now)?;
        } else {
            self.insert_task(successor, now)?;
        }
        self.set_task_details(&successor.id, &details, now)?;
        self.set_task_plan(&successor.id, &plan, now)?;
        relink(self.conn, &source.id, &successor.id)?;
        waits::follow_retry(self.conn, &source.id, &successor.id)?;
        if drop_edition_pin {
            clear_request_release(self.conn, &successor.id)?;
        }
        Ok(true)
    }

    /// Settled tasks currently shown on the Downloads page for one owner (or
    /// everyone when `owner` is `None`), optionally narrowed to one album.
    pub fn shown_settled_task_ids(
        &self,
        owner: Option<&str>,
        release_group_mbid: Option<&str>,
    ) -> Result<Vec<String>, StoreError> {
        let shown: Vec<String> = match release_group_mbid {
            Some(mbid) => self
                .conn
                .prepare_cached(sql::SHOWN_SETTLED_TASK_IDS_FOR_ALBUM.text())?
                .query_map(params![mbid, owner], |row| row.get(0))?
                .collect::<Result<_, _>>()?,
            None => self
                .conn
                .prepare_cached(sql::SHOWN_SETTLED_TASK_IDS.text())?
                .query_map(params![owner], |row| row.get(0))?
                .collect::<Result<_, _>>()?,
        };
        Ok(shown)
    }

    /// Subset of `task_ids` that will still auto-retry under `policy`,
    /// checked by primary key without scanning `download_tasks`.
    fn auto_retrying_in(
        &self,
        task_ids: &[String],
        policy: &RetryPolicy,
    ) -> Result<HashSet<String>, StoreError> {
        let retry_max = i64::from(policy.auto_retry_max());
        if retry_max <= 0 || task_ids.is_empty() {
            return Ok(HashSet::new());
        }
        let ids_json = serde_json::to_string(task_ids)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        let mut stmt = self.conn.prepare_cached(sql::RETRYABLE_IN.text())?;
        let rows = stmt
            .query_map(params![ids_json, retry_max], sql::RetryableCandidate::read)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows
            .into_iter()
            .filter(|row| {
                let anchor = row
                    .completed_at
                    .map_or_else(|| secs_f64_from_ms(row.updated_at), secs_f64_from_ms);
                let retries = u32::try_from(row.retry_count.max(0)).unwrap_or(u32::MAX);
                let outcome = row.outcome_code.as_deref().map(Reason::from_stored);
                let origin = DispatchOrigin::parse(&row.origin).unwrap_or(DispatchOrigin::User);
                policy
                    .next_retry_at(retries, anchor, &row.status, outcome, origin)
                    .is_some()
            })
            .map(|row| row.id)
            .collect())
    }

    /// Read-phase candidate selection for Clear history (run on `read_long`
    /// before taking the writer lane): shown settled tasks for `owner` and
    /// optional `release_group_mbid`, pre-filtered to drop tasks currently
    /// waiting on a held file or scheduled to auto-retry under `policy`.
    pub fn clear_history_candidates(
        &self,
        owner: Option<&str>,
        release_group_mbid: Option<&str>,
        policy: &RetryPolicy,
    ) -> Result<Vec<String>, StoreError> {
        let shown = self.shown_settled_task_ids(owner, release_group_mbid)?;
        if shown.is_empty() {
            return Ok(Vec::new());
        }
        let rows = HeldRows::new(self.conn);
        let mut stays = HashSet::new();
        for chunk in shown.chunks(HELD_CHECK_CHUNK) {
            stays.extend(rows.asks_holding(chunk)?);
            stays.extend(self.auto_retrying_in(chunk, policy)?);
        }
        Ok(shown.into_iter().filter(|id| !stays.contains(id)).collect())
    }

    /// Write-phase hiding for Clear history: re-checks each candidate in
    /// `candidates` by primary key against held files and `policy` (catching
    /// any held file or retry state change between the read phase and this
    /// write turn) and hides surviving settled tasks at `now` in set-based
    /// `json_each` batches. Nothing is deleted: `HIDE_TASKS_BATCH` stamps
    /// `cleared_at` only while `cleared_at IS NULL` and the status is still
    /// settled.
    pub fn hide_cleared_candidates(
        &self,
        candidates: &[String],
        policy: &RetryPolicy,
        now: f64,
    ) -> Result<i64, StoreError> {
        if candidates.is_empty() {
            return Ok(0);
        }
        let rows = HeldRows::new(self.conn);
        let mut stays = HashSet::new();
        for chunk in candidates.chunks(HELD_CHECK_CHUNK) {
            stays.extend(rows.asks_holding(chunk)?);
            stays.extend(self.auto_retrying_in(chunk, policy)?);
        }
        let hide_ids: Vec<&str> = candidates
            .iter()
            .filter(|id| !stays.contains(*id))
            .map(String::as_str)
            .collect();
        if hide_ids.is_empty() {
            return Ok(0);
        }
        let mut hide = self.conn.prepare_cached(sql::HIDE_TASKS_BATCH.text())?;
        let now_ms = ms(now);
        let mut hidden = 0i64;
        for chunk in hide_ids.chunks(HELD_CHECK_CHUNK) {
            let ids_json = serde_json::to_string(chunk)
                .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
            hidden += hide.execute(params![ids_json, now_ms])? as i64;
        }
        Ok(hidden)
    }

    /// Remove every quarantine row in the group of `id` (older rows included)
    /// and clear matching rejected `download_import_decisions` rows so the
    /// whole blocked copy may be tried again. Answers false when no row with
    /// `id` exists.
    pub fn delete_quarantine(&self, id: i64) -> Result<bool, StoreError> {
        let Some(key) = self
            .conn
            .query_row(
                sql::QUARANTINE_GROUP_KEY.text(),
                params![id],
                sql::QuarantineGroupKey::read,
            )
            .optional()?
        else {
            return Ok(false);
        };
        let deleted = if key.group_key.starts_with("row:") {
            let mut stmt = self
                .conn
                .prepare_cached(sql::DELETE_QUARANTINE_BY_ID.text())?;
            stmt.query_map(params![id], sql::DeletedQuarantineRow::read)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        } else if let Some(rg) = key
            .release_group_mbid
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            let mut stmt = self
                .conn
                .prepare_cached(sql::DELETE_QUARANTINE_GROUP_BY_RG.text())?;
            stmt.query_map(params![rg, key.group_key], sql::DeletedQuarantineRow::read)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            let mut stmt = self
                .conn
                .prepare_cached(sql::DELETE_QUARANTINE_GROUP_NO_RG.text())?;
            stmt.query_map(params![key.group_key], sql::DeletedQuarantineRow::read)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        if !deleted.is_empty() {
            self.clear_rejected_decisions_for(&deleted)?;
        }
        Ok(!deleted.is_empty())
    }

    /// Remove every quarantine entry and clear matching rejected
    /// `download_import_decisions` rows so every blocked release may be tried
    /// again. Answers the quarantine entries removed.
    pub fn clear_quarantine(&self) -> Result<i64, StoreError> {
        let deleted = {
            let mut stmt = self.conn.prepare_cached(sql::CLEAR_QUARANTINE.text())?;
            stmt.query_map([], sql::DeletedQuarantineRow::read)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        if !deleted.is_empty() {
            self.clear_rejected_decisions_for(&deleted)?;
        }
        Ok(deleted.len() as i64)
    }

    /// Clear `download_import_decisions` rejection rows whose album and source
    /// identity match any of `deleted`. Never deletes `download_tasks` rows.
    fn clear_rejected_decisions_for(
        &self,
        deleted: &[sql::DeletedQuarantineRow],
    ) -> Result<(), StoreError> {
        use std::collections::{BTreeMap, HashSet};

        use super::quarantine::{
            canonical_soulseek_identity, failover_identities, soulseek_display,
        };
        use super::source_tag::SourceTag;
        use super::sources::SourceHandle;

        struct AlbumDeleted {
            identities: HashSet<(String, String)>,
            soulseek_users: HashSet<String>,
        }

        let mut by_album: BTreeMap<&str, AlbumDeleted> = BTreeMap::new();
        for row in deleted {
            let Some(rg) = row
                .release_group_mbid
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            else {
                continue;
            };
            let entry = by_album.entry(rg).or_insert_with(|| AlbumDeleted {
                identities: HashSet::new(),
                soulseek_users: HashSet::new(),
            });
            if SourceTag::Soulseek == row.source {
                entry.identities.insert((
                    row.source.clone(),
                    canonical_soulseek_identity(&row.identity),
                ));
                if let (Some(user), _) = soulseek_display(&row.identity) {
                    entry.soulseek_users.insert(user.to_lowercase());
                }
            } else {
                entry
                    .identities
                    .insert((row.source.clone(), row.identity.clone()));
            }
        }
        if by_album.is_empty() {
            return Ok(());
        }

        let mut find = self
            .conn
            .prepare_cached(sql::REJECTED_DECISIONS_FOR_ALBUM.text())?;
        let mut drop_decision = self
            .conn
            .prepare_cached(sql::DELETE_IMPORT_DECISION_BY_ID.text())?;
        for (rg, targets) in by_album {
            let rg_lower = rg.to_ascii_lowercase();
            let rg_upper = rg.to_ascii_uppercase();
            let candidates = find
                .query_map(
                    params![rg, rg_lower, rg_upper],
                    sql::RejectedDecisionRow::read,
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for decision in candidates {
                let handle = match serde_json::from_str::<SourceHandle>(&decision.handle_json) {
                    Ok(handle) => handle,
                    Err(error) => {
                        tracing::warn!(
                            decision_id = decision.id,
                            %error,
                            "rejected import decision handle did not decode while clearing quarantine"
                        );
                        continue;
                    }
                };
                let source = handle.source.to_string();
                let matches_identity = failover_identities(&handle)
                    .into_iter()
                    .any(|identity| targets.identities.contains(&(source.clone(), identity)));
                let matches_slsk_user = handle.source == SourceTag::Soulseek
                    && !handle.username.trim().is_empty()
                    && targets
                        .soulseek_users
                        .contains(&handle.username.trim().to_lowercase());
                if matches_identity || matches_slsk_user {
                    drop_decision.execute(params![decision.id])?;
                }
            }
        }
        Ok(())
    }
}

/// Columns of a task the queue view shows beyond [`TaskRow`].
#[derive(Debug, Clone, Default)]
pub struct TaskExtras {
    pub release_mbid: Option<String>,
    pub edition_pinned: bool,
    pub release_track_mbid: Option<String>,
    pub artist_mbid: Option<String>,
    pub track_title: Option<String>,
    pub year: Option<i64>,
    pub files_total: i64,
    pub files_completed: i64,
    pub files_failed: i64,
    pub queue_position_start: Option<i64>,
    pub queue_position_end: Option<i64>,
    pub remote_queued: bool,
    pub quality_bitrate: Option<i64>,
    pub quality_bit_depth: Option<i64>,
    pub quality_sample_rate: Option<i64>,
    pub advertised_queue_depth: Option<i64>,
    pub wrong_product_verdict_at: Option<f64>,
    pub wrong_product_detail: Option<String>,
}

/// A task row as the queue view reads it.
#[derive(Debug, Clone)]
pub struct QueueTask {
    pub task: TaskRow,
    pub extras: TaskExtras,
}

impl QueueTask {
    /// Decode one `download_tasks` row with the queue view's extras, over
    /// the table's one mapper.
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        let task = TaskRow::from_row(row)?;
        let release_mbid: Option<String> = row.get("release_mbid")?;
        let plan_json: Option<String> = row.get("plan_json")?;
        let has_details_release = release_mbid
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let edition_pinned = if task.download_type == "album" {
            match plan_json
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(json) => match TaskPlan::decode(json) {
                    Ok(plan) => {
                        let has_plan_release = plan
                            .release_mbid
                            .as_deref()
                            .is_some_and(|s| !s.trim().is_empty());
                        plan.edition_mode(release_mbid.as_deref()) == EditionMode::Pinned
                            && (has_details_release || has_plan_release)
                    }
                    Err(error) => {
                        tracing::warn!(
                            task_id = %task.id,
                            %error,
                            "download task plan_json unreadable when deriving edition_pinned"
                        );
                        has_details_release
                    }
                },
                None => has_details_release,
            }
        } else {
            false
        };
        Ok(Self {
            task,
            extras: TaskExtras {
                release_mbid,
                edition_pinned,
                release_track_mbid: row.get("release_track_mbid")?,
                artist_mbid: row.get("artist_mbid")?,
                track_title: row.get("track_title")?,
                year: row.get("year")?,
                files_total: row.get("files_total")?,
                files_completed: row.get("files_completed")?,
                files_failed: row.get("files_failed")?,
                queue_position_start: row.get("queue_position_start")?,
                queue_position_end: row.get("queue_position_end")?,
                remote_queued: row.get::<_, i64>("remote_queued")? != 0,
                quality_bitrate: row.get("quality_bitrate")?,
                quality_bit_depth: row.get("quality_bit_depth")?,
                quality_sample_rate: row.get("quality_sample_rate")?,
                advertised_queue_depth: row.get("advertised_queue_depth")?,
                wrong_product_verdict_at: row
                    .get::<_, Option<i64>>("wrong_product_verdict_at")?
                    .map(secs_f64_from_ms),
                wrong_product_detail: row.get("wrong_product_detail")?,
            },
        })
    }
}

/// Filters for the queue list.
#[derive(Debug, Clone, Default)]
pub struct ListFilter {
    pub status: Option<TaskStatus>,
    pub release_group_mbid: Option<String>,
    /// 1-based page.
    pub page: i64,
    pub page_size: i64,
}

/// Per-task facts drawn from the attempt journal, held files and import
/// decisions.
#[derive(Debug, Clone, Default)]
pub struct TaskFacts {
    /// Attempts that reached a download client.
    pub attempts: i64,
    /// The cleanup-state summary of the attempts.
    pub cleanup_state: Option<String>,
    /// The task waits on a file in the held list, its own or another
    /// task's for the same ask.
    pub held_for_review: bool,
    /// The newest import decision.
    pub decision: Option<DecisionFacts>,
    /// A library album, id and title, whose guess is this task's album
    /// but whose files name another: the person may have it already.
    pub doubted_guess: Option<(String, String)>,
}

/// The newest import decision of a task.
#[derive(Debug, Clone, Default)]
pub struct DecisionFacts {
    pub outcome: ImportOutcome,
    pub reason_code: Option<Reason>,
    pub detail: Option<String>,
    pub files_total: i64,
    pub files_imported: i64,
    pub files_held: i64,
    pub decided_at: f64,
}

/// Queue counters for the nav badge and the activity refresh.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivitySummary {
    pub revision: i64,
    pub active_count: i64,
    pub held_count: i64,
    pub failed_count: i64,
    pub landed_release_group_mbids: Vec<String>,
}

impl DownloadStore<'_> {
    /// The viewer's tasks, active first then newest first, plus the total
    /// count of matching visible tasks read on the same WAL snapshot.
    pub fn queue_page(
        &self,
        viewer: &Viewer,
        filter: &ListFilter,
    ) -> Result<(Vec<QueueTask>, i64), StoreError> {
        let offset = (filter.page.max(1) - 1).saturating_mul(filter.page_size);
        let owner = viewer.owner_filter();
        let status = filter.status.map(TaskStatus::as_str);
        let release_group = filter.release_group_mbid.as_deref();
        let mut stmt = self.conn.prepare_cached(sql::QUEUE_PAGE.text())?;
        let mut rows = stmt.query(params![
            owner,
            status,
            release_group,
            filter.page_size,
            offset,
        ])?;
        let mut tasks = Vec::new();
        let mut total: Option<i64> = None;
        while let Some(row) = rows.next()? {
            if total.is_none() {
                total = Some(row.get::<_, i64>("total_count")?);
            }
            tasks.push(QueueTask::from_row(row)?);
        }
        let total = match total {
            Some(count) => count,
            None if offset > 0 => self.conn.query_row(
                sql::QUEUE_COUNT.text(),
                params![owner, status, release_group],
                |row| row.get(0),
            )?,
            None => 0,
        };
        Ok((tasks, total))
    }

    /// One task as the queue view reads it, unscoped (the caller checks
    /// ownership).
    pub fn queue_task(&self, task_id: &str) -> Result<Option<QueueTask>, StoreError> {
        Ok(self
            .conn
            .query_row(
                sql::TASK_BY_ID.text(),
                params![task_id],
                QueueTask::from_row,
            )
            .optional()?)
    }

    /// Facts for every task id given, keyed by task id.
    pub fn task_facts(
        &self,
        task_ids: &[String],
    ) -> Result<std::collections::HashMap<String, TaskFacts>, StoreError> {
        let mut facts: std::collections::HashMap<String, TaskFacts> = task_ids
            .iter()
            .map(|id| (id.clone(), TaskFacts::default()))
            .collect();
        if task_ids.is_empty() {
            return Ok(facts);
        }
        let len = ListLen::new(task_ids.len());
        let ids = || rusqlite::params_from_iter(task_ids.iter());

        let mut stmt = self.conn.prepare_cached(&sql::attempt_facts(len))?;
        let mut rows = stmt.query(ids())?;
        while let Some(row) = rows.next()? {
            let task_id: String = row.get(0)?;
            if let Some(entry) = facts.get_mut(&task_id) {
                entry.attempts = row.get::<_, Option<i64>>(1)?.unwrap_or(0);
                entry.cleanup_state = row.get(2)?;
            }
        }

        for task_id in HeldRows::new(self.conn).asks_holding(task_ids)? {
            if let Some(entry) = facts.get_mut(&task_id) {
                entry.held_for_review = true;
            }
        }

        let mut stmt = self.conn.prepare_cached(&sql::doubted_guess_facts(len))?;
        let mut rows = stmt.query(ids())?;
        while let Some(row) = rows.next()? {
            let task_id: String = row.get(0)?;
            if let Some(entry) = facts.get_mut(&task_id)
                && entry.doubted_guess.is_none()
            {
                entry.doubted_guess = Some((row.get(1)?, row.get(2)?));
            }
        }

        let mut stmt = self.conn.prepare_cached(&sql::decision_facts(len))?;
        let mut rows = stmt.query(ids())?;
        while let Some(row) = rows.next()? {
            let task_id: String = row.get(0)?;
            if let Some(entry) = facts.get_mut(&task_id) {
                entry.decision = Some(DecisionFacts {
                    outcome: row.get(1)?,
                    reason_code: row
                        .get::<_, Option<String>>(2)?
                        .map(|code| Reason::from_stored(&code)),
                    detail: row.get(3)?,
                    files_total: row.get(4)?,
                    files_imported: row.get(5)?,
                    files_held: row.get(6)?,
                    decided_at: secs_f64_from_ms(row.get(7)?),
                });
            }
        }
        Ok(facts)
    }

    /// The viewer's activity summary: the revision the triggers keep (global
    /// for admins, per user otherwise), live and failed counts, the held count
    /// the Downloads page lists, and the 20 albums that landed most recently.
    pub fn activity_summary(&self, viewer: &Viewer) -> Result<ActivitySummary, StoreError> {
        let owner = viewer.owner_filter();
        let revision: Option<i64> = if viewer.admin {
            self.conn
                .query_row(sql::GLOBAL_REVISION.text(), [], |row| row.get(0))
                .optional()?
        } else {
            self.conn
                .query_row(sql::USER_REVISION.text(), params![viewer.user_id], |row| {
                    row.get(0)
                })
                .optional()?
        };
        let (active_count, failed_count): (i64, i64) =
            self.conn
                .query_row(sql::ACTIVITY_COUNTS.text(), params![owner], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?;
        // What the Downloads page lists: every user's open held entries (and
        // owner-less import-folder ones) for an admin, or the viewer's own.
        let held_count = HeldRows::new(self.conn).count_open(owner, viewer.admin)?;
        let mut stmt = self.conn.prepare_cached(sql::LANDED_ALBUMS.text())?;
        let mut rows = stmt.query(params![owner])?;
        let mut seen = std::collections::HashSet::with_capacity(20);
        let mut landed = Vec::with_capacity(20);
        while let Some(row) = rows.next()? {
            let mbid: String = row.get(0)?;
            if seen.insert(mbid.clone()) {
                landed.push(mbid);
                if landed.len() == 20 {
                    break;
                }
            }
        }
        Ok(ActivitySummary {
            revision: revision.unwrap_or(0),
            active_count,
            held_count,
            failed_count,
            landed_release_group_mbids: landed,
        })
    }

    /// The viewer's failed and short tasks that are still the newest task
    /// for their album or track, oldest first. Feeds both bulk actions:
    /// "stop all retries" and "retry all failed" decide per task from its
    /// schedule.
    pub fn newest_unsettled(&self, viewer: &Viewer) -> Result<Vec<TaskRow>, StoreError> {
        let mut stmt = self.conn.prepare_cached(sql::NEWEST_UNSETTLED.text())?;
        let rows = stmt.query_map(params![viewer.owner_filter()], TaskRow::from_row)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }
}
