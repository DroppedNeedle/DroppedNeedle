//! Attempt journal lifecycle, cleanup leasing, quarantine records, and retry sweeps.

use std::path::PathBuf;

use rusqlite::OptionalExtension;

use super::super::quarantine::{QUARANTINE_TTL_SECONDS, RejectedCopies};
use super::super::source_tag::SourceTag;
use super::super::sql;
use super::super::state::{AttemptDisposition, AttemptState, TaskStatus};
use super::{
    AttemptRow, DownloadStore, ItemHolder, PendingWork, QuarantineRow, RejectedCopiesFilter,
    RetryAnchor, StoreError, StoredAttempt, TaskOutcome, TaskRow, prefix_end,
};
use crate::db::{ms_from_secs_f64 as ms, secs_f64_from_ms as secs};
use crate::reason::Reason;
use droppedneedle_kernel::db::statement::ListLen;

impl<'conn> DownloadStore<'conn> {
    /// Insert an attempt-journal row for one candidate hand-off.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_attempt(
        &self,
        attempt_id: &str,
        task_id: &str,
        source: &str,
        candidate_index: i64,
        job_name: &str,
        handle_json: &str,
        state: AttemptState,
        now: f64,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            sql::INSERT_ATTEMPT.text(),
            rusqlite::params![
                attempt_id,
                task_id,
                source,
                candidate_index,
                job_name,
                handle_json,
                state.as_str(),
                ms(now),
            ],
        )?;
        Ok(())
    }

    /// Fetch one attempt row, if it exists.
    pub fn get_attempt(&self, attempt_id: &str) -> Result<Option<AttemptRow>, StoreError> {
        Ok(self
            .conn
            .query_row(
                sql::ATTEMPT_BY_ID.text(),
                rusqlite::params![attempt_id],
                AttemptRow::from_row,
            )
            .optional()?)
    }

    /// The journaled client handle for one attempt, if any. Empty means
    /// the attempt never reached the client (a crash between journaling
    /// and enqueue); the worker re-enqueues rather than polling it.
    pub fn attempt_handle_json(&self, attempt_id: &str) -> Result<Option<String>, StoreError> {
        let handle = self
            .conn
            .query_row(
                sql::ATTEMPT_HANDLE.text(),
                rusqlite::params![attempt_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        Ok(handle.filter(|text| !text.is_empty()))
    }

    /// Stored handles of a task's attempts on one source.
    pub fn source_handles(&self, task_id: &str, source: &str) -> Result<Vec<String>, StoreError> {
        self.rows(
            sql::SOURCE_HANDLES.text(),
            rusqlite::params![task_id, source],
            |row| row.get(0),
        )
    }

    /// Stored handles and materialized path lists of active or preserved
    /// Soulseek attempts excluding `exclude_job_name` (when non-empty).
    pub fn active_slskd_handles(
        &self,
        exclude_job_name: &str,
    ) -> Result<Vec<(String, String)>, StoreError> {
        let rows = self.rows(
            sql::ACTIVE_SLSKD_HANDLES.text(),
            rusqlite::params![exclude_job_name],
            sql::ActiveSlskdHandle::read,
        )?;
        Ok(rows
            .into_iter()
            .map(|row| (row.handle_json, row.materialized_paths_json))
            .collect())
    }

    /// Stored handles of active or preserved Soulseek attempts excluding
    /// attempt id `exclude_attempt_id`.
    pub fn active_slskd_handles_except_attempt(
        &self,
        exclude_attempt_id: &str,
    ) -> Result<Vec<String>, StoreError> {
        self.rows(
            sql::ACTIVE_SLSKD_HANDLES_EXCEPT_ATTEMPT.text(),
            rusqlite::params![exclude_attempt_id],
            |row| row.get(0),
        )
    }

    /// Count wait-spending deferred landing decisions for one attempt so
    /// landing wait budgets survive restarts without counting busy/outage rows.
    pub fn deferred_decision_count(
        &self,
        task_id: &str,
        attempt_id: &str,
    ) -> Result<u32, StoreError> {
        let refused =
            droppedneedle_library::identify::sources::AcoustIdUnavailable::Refused.to_string();
        let count: i64 = self.conn.query_row(
            sql::DEFERRED_DECISIONS_FOR_ATTEMPT.text(),
            rusqlite::params![task_id, attempt_id, refused],
            |row| row.get(0),
        )?;
        Ok(u32::try_from(count.max(0)).unwrap_or(u32::MAX))
    }

    /// Every attempt for a task, oldest first.
    pub fn list_attempts(&self, task_id: &str) -> Result<Vec<AttemptRow>, StoreError> {
        self.rows(
            sql::ATTEMPTS_FOR_TASK.text(),
            rusqlite::params![task_id],
            AttemptRow::from_row,
        )
    }

    /// [`Self::list_attempts`], each with its stored client handle.
    pub fn attempts_with_handles(&self, task_id: &str) -> Result<Vec<StoredAttempt>, StoreError> {
        self.rows(
            sql::ATTEMPTS_FOR_TASK.text(),
            rusqlite::params![task_id],
            StoredAttempt::from_row,
        )
    }

    /// The tasks in any of `statuses` and every attempt of theirs with its
    /// stored client handle, oldest first within each task. Both reads
    /// share one snapshot, so every listed task has all its attempts.
    pub fn live_with_attempts(
        &self,
        statuses: &[TaskStatus],
    ) -> Result<(Vec<TaskRow>, Vec<StoredAttempt>), StoreError> {
        let tasks = self.list_active(statuses)?;
        if tasks.is_empty() {
            return Ok((tasks, Vec::new()));
        }
        let text = sql::attempts_of_tasks_in(ListLen::new(statuses.len()));
        let wires = statuses.iter().map(|status| status.as_str());
        let attempts = self.rows(
            &text,
            rusqlite::params_from_iter(wires),
            StoredAttempt::from_row,
        )?;
        Ok((tasks, attempts))
    }

    /// Transition an attempt guarded by its revision (compare-and-swap).
    ///
    /// Returns the refreshed row, or `None` when the revision moved under
    /// the caller (another worker owns it now). The revision always bumps
    /// on success so a lost update is impossible.
    #[allow(clippy::too_many_arguments)]
    pub fn transition_attempt(
        &self,
        attempt_id: &str,
        expected_revision: i64,
        state: AttemptState,
        now: f64,
        disposition: Option<AttemptDisposition>,
        error_code: Option<&str>,
        clear_lease: bool,
    ) -> Result<Option<AttemptRow>, StoreError> {
        let changed = self.conn.execute(
            sql::TRANSITION_ATTEMPT.text(),
            rusqlite::params![
                state.as_str(),
                disposition,
                error_code,
                clear_lease,
                ms(now),
                attempt_id,
                expected_revision,
            ],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        self.get_attempt(attempt_id)
    }

    /// The attempts on `source` whose job name starts with `prefix` (one
    /// client item, any bitrate) that hold it against `caller_task_id`. An
    /// empty prefix names no item and finds none.
    ///
    /// The prefix is `album_<id>_` or `track_<id>_`, trailing underscore
    /// included: `album_1` would also match `album_12_`.
    pub fn item_holders(
        &self,
        source: &SourceTag,
        prefix: &str,
        caller_task_id: &str,
    ) -> Result<Vec<ItemHolder>, StoreError> {
        let Some(end) = prefix_end(prefix) else {
            return Ok(Vec::new());
        };
        debug_assert!(
            prefix.ends_with('_'),
            "item prefix {prefix} lacks its trailing _"
        );
        let rows = self.rows(
            sql::ITEM_ATTEMPTS.text(),
            rusqlite::params![source, prefix, end],
            sql::ItemAttemptRow::read,
        )?;
        let mut holders = Vec::new();
        for row in rows {
            let attempt = ItemHolder::from_row(row)?;
            if attempt.holds_against(caller_task_id) {
                holders.push(attempt);
            }
        }
        Ok(holders)
    }

    /// The landed paths stored on the attempt with `source` and
    /// `job_name`. `None` when there is no such attempt or it stores none.
    pub fn stored_paths(
        &self,
        source: &SourceTag,
        job_name: &str,
    ) -> Result<Option<Vec<PathBuf>>, StoreError> {
        let stored: Option<String> = self
            .conn
            .query_row(
                sql::STORED_PATHS.text(),
                rusqlite::params![source, job_name],
                |row| row.get(0),
            )
            .optional()?;
        let Some(json) = stored else {
            return Ok(None);
        };
        let paths: Vec<PathBuf> =
            serde_json::from_str(&json).map_err(|error| StoreError::StoredPaths {
                job_name: job_name.to_owned(),
                detail: error.to_string(),
            })?;
        Ok((!paths.is_empty()).then_some(paths))
    }

    /// Store the landed paths of the attempt with `source` and `job_name`,
    /// so a later landing reads the same files. False when no attempt has
    /// that name.
    pub fn store_paths(
        &self,
        source: &SourceTag,
        job_name: &str,
        paths: &[PathBuf],
        now: f64,
    ) -> Result<bool, StoreError> {
        let json = serde_json::to_string(paths).map_err(|error| StoreError::StoredPaths {
            job_name: job_name.to_owned(),
            detail: error.to_string(),
        })?;
        let changed = self.conn.execute(
            sql::SET_STORED_PATHS.text(),
            rusqlite::params![source, job_name, json, ms(now)],
        )?;
        Ok(changed > 0)
    }

    /// Point a live attempt at a new client job in place, guarded by its
    /// revision. The refreshed row, or `None` when the revision moved under
    /// the caller or the attempt is no longer live: then nothing changed.
    ///
    /// `job_name` must equal the `job_name` inside `handle_json`: polls and
    /// cleanup read the handle, the holder and path reads the column.
    pub fn rewrite_handle(
        &self,
        attempt_id: &str,
        expected_revision: i64,
        job_name: &str,
        handle_json: &str,
        now: f64,
    ) -> Result<Option<AttemptRow>, StoreError> {
        debug_assert_eq!(
            serde_json::from_str::<serde_json::Value>(handle_json)
                .ok()
                .as_ref()
                .and_then(|handle| handle.get("job_name"))
                .and_then(serde_json::Value::as_str),
            Some(job_name),
            "the handle names another job"
        );
        let changed = self.conn.execute(
            sql::REWRITE_HANDLE.text(),
            rusqlite::params![
                job_name,
                handle_json,
                ms(now),
                attempt_id,
                expected_revision
            ],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        self.get_attempt(attempt_id)
    }

    /// Read whether the download worker has any active task, due cleanup,
    /// upcoming cleanup retry, or cleanup warning. Runs on the read pool with
    /// indexed short-circuit lookups and zero writes.
    pub fn pending_work(&self, now: f64) -> Result<PendingWork, StoreError> {
        let row = self
            .conn
            .prepare_cached(sql::HAS_ACTIVE_OR_DUE_CLEANUP.text())?
            .query_row(rusqlite::params![ms(now)], sql::PendingWorkRow::read)?;
        Ok(PendingWork {
            has_active: row.has_active,
            has_due_cleanup: row.has_due_cleanup,
            next_cleanup_at: row.next_cleanup_at.map(secs),
            has_cleanup_warning: row.has_cleanup_warning,
        })
    }

    /// Claim due cleanup attempts for one worker.
    ///
    /// Claimable rows are
    /// `cleanup_pending`/`workspace_removed` (plus due `needs_attention`
    /// rechecks) whose retry time passed and whose lease is absent or
    /// expired. Claiming stamps owner plus expiry so a second worker -
    /// or a second orchestrator after failover - cannot take the same
    /// row until the lease lapses.
    pub fn claim_cleanup_attempts(
        &self,
        worker_id: &str,
        now: f64,
        limit: i64,
        lease_seconds: f64,
    ) -> Result<Vec<AttemptRow>, StoreError> {
        let expires = now + lease_seconds;
        let mut claimed = self.rows(
            sql::CLAIM_CLEANUP.text(),
            rusqlite::params![worker_id, ms(expires), ms(now), limit],
            AttemptRow::from_row,
        )?;
        claimed.sort_by(|a, b| {
            a.next_retry_at
                .total_cmp(&b.next_retry_at)
                .then_with(|| a.created_at.total_cmp(&b.created_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(claimed)
    }

    /// Record a deferred cleanup: bump failures, stamp the error, and push
    /// the next retry out with the cleanup backoff's growth.
    pub fn record_cleanup_failure(
        &self,
        attempt_id: &str,
        expected_revision: i64,
        error_code: &str,
        now: f64,
    ) -> Result<Option<AttemptRow>, StoreError> {
        let current = self.get_attempt(attempt_id)?;
        let Some(row) = current else {
            return Ok(None);
        };
        if row.row_revision != expected_revision {
            return Ok(None);
        }
        let backoff = 300.0 * 2_f64.powi(row.cleanup_failures.min(6) as i32);
        let changed = self.conn.execute(
            sql::RECORD_CLEANUP_FAILURE.text(),
            rusqlite::params![
                error_code,
                ms(now + backoff),
                ms(now),
                attempt_id,
                expected_revision,
            ],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        self.get_attempt(attempt_id)
    }

    /// Postpone a cleanup retry without incrementing `cleanup_failures`.
    pub fn postpone_cleanup(
        &self,
        attempt_id: &str,
        expected_revision: i64,
        next_retry_at: f64,
        now: f64,
    ) -> Result<Option<AttemptRow>, StoreError> {
        let changed = self.conn.execute(
            sql::POSTPONE_CLEANUP.text(),
            rusqlite::params![ms(next_retry_at), ms(now), attempt_id, expected_revision],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        self.get_attempt(attempt_id)
    }

    /// Downloads whose source files cleanup could not remove: tasks with a
    /// row needing attention or a retried cleanup that failed three times.
    /// Fewer failures are a blip the next retry usually clears.
    pub fn cleanup_warning_count(&self) -> Result<u64, StoreError> {
        let count: i64 = self
            .conn
            .query_row(sql::CLEANUP_WARNING_COUNT.text(), [], |row| row.get(0))?;
        Ok(u64::try_from(count).unwrap_or(0))
    }

    /// True when any journal row other than a completed one still
    /// references this job, kept files included. The orphan reconciler
    /// treats "any row" as owned; only a clean lookup with zero rows lets
    /// a folder be considered debris.
    pub fn has_cleanup_debt(
        &self,
        source: &str,
        task_id: &str,
        job_name: &str,
    ) -> Result<bool, StoreError> {
        let count: i64 = self.conn.query_row(
            sql::CLEANUP_DEBT.text(),
            rusqlite::params![source, task_id, job_name],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// Settle a task terminal while keeping its attempt for audit.
    ///
    /// The task goes terminal but
    /// the attempt row survives (marked preserved or cleanup-pending), so
    /// a reaped or failed download never loses its cleanup evidence.
    pub fn finalize_task_and_attempt(
        &self,
        task_id: &str,
        status: TaskStatus,
        now: f64,
        outcome: Option<TaskOutcome<'_>>,
        attempt_id: Option<&str>,
        preserve_attempt: bool,
    ) -> Result<(), StoreError> {
        if !status.is_terminal() {
            return Err(StoreError::InvalidTransition(format!(
                "finalize of {task_id} needs a terminal status, got {}",
                status.as_str()
            )));
        }
        self.transition_task(task_id, status, now, outcome)?;
        if let Some(id) = attempt_id
            && let Some(row) = self.get_attempt(id)?
        {
            let state = if preserve_attempt {
                AttemptState::Preserved
            } else {
                AttemptState::CleanupPending
            };
            let moved = self.transition_attempt(
                id,
                row.row_revision,
                state,
                now,
                Some(if preserve_attempt {
                    AttemptDisposition::Preserve
                } else {
                    AttemptDisposition::Discard
                }),
                None,
                true,
            )?;
            if moved.is_none() {
                // Another writer moved the attempt between the read and the
                // write. Refuse, so the caller's transaction rolls back the
                // task settle too instead of leaving a terminal task with an
                // in-use attempt.
                return Err(StoreError::InvalidTransition(format!(
                    "attempt {id} changed while settling task {task_id}"
                )));
            }
        }
        Ok(())
    }

    /// Cancel one task: a live task goes `cancelled` and every attempt still
    /// acquiring or in use moves to `cleanup_pending` with a discard
    /// disposition, so the cleanup pass aborts the client transfer and
    /// drops its records. A task that failed or fell short just before the
    /// cancel reached it is marked cancelled too, so its automatic retry
    /// never starts, and its kept files go to cleanup. Answers false when
    /// the task is missing, completed or already cancelled.
    pub fn cancel_task(&self, task_id: &str, now: f64) -> Result<bool, StoreError> {
        let changed = self
            .conn
            .execute(sql::CANCEL_TASK.text(), rusqlite::params![ms(now), task_id])?;
        if changed == 0 {
            let stopped = self.conn.execute(
                sql::STOP_RETRIES.text(),
                rusqlite::params![task_id, ms(now)],
            )?;
            if stopped == 0 {
                return Ok(false);
            }
            self.release_task_kept(task_id, now)?;
            self.settle_requests(task_id, TaskStatus::Cancelled, now)?;
            return Ok(true);
        }
        self.conn.execute(
            sql::CANCEL_ATTEMPTS.text(),
            rusqlite::params![ms(now), task_id],
        )?;
        self.settle_requests(task_id, TaskStatus::Cancelled, now)?;
        Ok(true)
    }

    /// Blocklist a release by source identity, pruning expired rows first,
    /// with the outcome that blocklisted it when there is one.
    ///
    /// The prune-on-write keeps the table small
    /// and the TTL self-heal lands on disk, not just filtered on read.
    #[allow(clippy::too_many_arguments)]
    pub fn record_quarantine(
        &self,
        source: &str,
        identity: &str,
        reason: &str,
        outcome: Option<TaskOutcome<'_>>,
        release_group_mbid: Option<&str>,
        now: f64,
        ttl_seconds: f64,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            sql::PRUNE_QUARANTINE.text(),
            rusqlite::params![ms(now - ttl_seconds)],
        )?;
        self.conn.execute(
            sql::INSERT_QUARANTINE.text(),
            rusqlite::params![
                source,
                identity,
                release_group_mbid,
                reason,
                ms(now),
                outcome.map(|outcome| outcome.reason.code()),
                outcome.map(|outcome| outcome.text),
            ],
        )?;
        Ok(())
    }

    /// Live `(source, identity)` blocklist pairs for fast scorer lookup.
    pub fn load_quarantine_set(
        &self,
        now: f64,
        ttl_seconds: f64,
    ) -> Result<Vec<(String, String)>, StoreError> {
        self.rows(
            sql::QUARANTINE_SET.text(),
            rusqlite::params![ms(now - ttl_seconds)],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
    }

    /// The copies a landing turned down for one album: as the wrong track,
    /// and with `not_better` also as not better than the library's copy.
    pub fn album_rejected_copies(
        &self,
        release_group_mbid: &str,
        not_better: bool,
    ) -> Result<RejectedCopies, StoreError> {
        self.album_rejected_copies_filtered(
            release_group_mbid,
            RejectedCopiesFilter {
                not_better,
                ..RejectedCopiesFilter::default()
            },
        )
    }

    /// Policy-gated version of [`Self::album_rejected_copies`], also covering
    /// active forensic/DR rejections and discarded held copies.
    pub fn album_rejected_copies_filtered(
        &self,
        release_group_mbid: &str,
        filter: RejectedCopiesFilter,
    ) -> Result<RejectedCopies, StoreError> {
        if release_group_mbid.trim().is_empty() {
            return Ok(RejectedCopies::default());
        }
        let rows = self.rows(
            sql::ALBUM_REJECTED_COPIES.text(),
            rusqlite::params![
                release_group_mbid.trim(),
                filter.not_better,
                filter.suspect_transcode,
                filter.lower_dynamic_range,
                filter.corrupt,
            ],
            sql::RejectedCopyRow::read,
        )?;
        Ok(RejectedCopies::from_handles(rows.into_iter().filter_map(
            |row| {
                let reason = Reason::from_stored(&row.reason_code);
                if reason == Reason::LowerDynamicRange
                    && let Some(active_threshold) = filter.dr_threshold
                    && let Some(recorded) = parse_recorded_dr_threshold(&row.detail)
                    && active_threshold > recorded
                {
                    return None;
                }
                Some((row.handle_json, reason))
            },
        )))
    }

    /// The stored handles of Soulseek copies a landing turned down as the
    /// wrong album for one album.
    pub fn album_wrong_album_copies(
        &self,
        release_group_mbid: &str,
    ) -> Result<Vec<String>, StoreError> {
        if release_group_mbid.trim().is_empty() {
            return Ok(Vec::new());
        }
        self.rows(
            sql::ALBUM_WRONG_ALBUM_COPIES.text(),
            [release_group_mbid.trim()],
            |row| row.get(0),
        )
    }

    /// The stored handles of Soulseek copies the landings of one task held
    /// as a weak match.
    pub fn task_weak_match_copies(&self, task_id: &str) -> Result<Vec<String>, StoreError> {
        self.rows(sql::TASK_WEAK_MATCH_COPIES.text(), [task_id], |row| {
            row.get(0)
        })
    }

    /// Stored handles of Soulseek attempts whose files are cleaned up (at or
    /// before `completed_before`, seconds) and whose landing decided on them
    /// (not one that never started) that the leftover sweep has not checked
    /// through, with their row ids, in row order after `after`, at most
    /// `limit`.
    pub fn slskd_settled_handles(
        &self,
        after: i64,
        limit: i64,
        completed_before: f64,
    ) -> Result<Vec<(i64, String)>, StoreError> {
        let rows = self.rows(
            sql::SLSKD_SETTLED_HANDLES.text(),
            rusqlite::params![after, limit, ms(completed_before)],
            sql::SettledHandleRow::read,
        )?;
        Ok(rows
            .into_iter()
            .map(|row| (row.rowid, row.handle_json))
            .collect())
    }

    /// Mark the finished Soulseek attempts at `rows` as checked by the
    /// leftover sweep, so it never reads their files again. Sets one key in
    /// each stored handle and leaves the others as they are.
    pub fn mark_leftovers_checked(&self, rows: &[i64]) -> Result<(), StoreError> {
        let mut mark = self
            .conn
            .prepare_cached(sql::MARK_LEFTOVERS_CHECKED.text())?;
        for row in rows {
            mark.execute(rusqlite::params![row])?;
        }
        Ok(())
    }

    /// Stored handles and materialized path lists of the Soulseek attempts
    /// that are not cleaned up.
    pub fn slskd_claiming_handles(&self) -> Result<Vec<(String, String)>, StoreError> {
        let rows = self.rows(
            sql::SLSKD_CLAIMING_HANDLES.text(),
            [],
            sql::ClaimingHandleRow::read,
        )?;
        Ok(rows
            .into_iter()
            .map(|row| (row.handle_json, row.materialized_paths_json))
            .collect())
    }

    /// One page of live quarantine groups inside the 7-day blocklist window,
    /// newest first, after keyset cursor `(quarantined_at_ms, id)`, fetching up
    /// to `limit + 1` rows for `Page::cut`, plus the total count of live
    /// groups from the same pass.
    pub fn quarantine_page(
        &self,
        now: f64,
        after: Option<(i64, i64)>,
        limit: usize,
    ) -> Result<(Vec<QuarantineRow>, u64), StoreError> {
        let cutoff = ms(now - QUARANTINE_TTL_SECONDS);
        let (before_ms, before_id) = after.unwrap_or((i64::MAX, i64::MAX));
        let fetch = i64::try_from(limit.max(1)).unwrap_or(200).saturating_add(1);
        let raw = self.rows(
            sql::QUARANTINE_PAGE.text(),
            rusqlite::params![cutoff, before_ms, before_id, fetch],
            sql::QuarantinePageRow::read,
        )?;
        let total: i64 = if let Some(first) = raw.first() {
            first.total_groups
        } else if after.is_some() {
            self.conn.query_row(
                sql::QUARANTINE_GROUP_COUNT.text(),
                rusqlite::params![cutoff],
                |row| row.get(0),
            )?
        } else {
            0
        };
        let rows = raw.into_iter().map(QuarantineRow::from).collect();
        Ok((rows, u64::try_from(total).unwrap_or(0)))
    }

    /// Clear an album's blocklist on manual retry: an explicit "try again"
    /// reconsiders releases the failed attempt quarantined. Album scope
    /// only - a per-track retry must not wipe the album's blocklist, and
    /// auto-retry never clears it.
    pub fn delete_quarantine_for_album(&self, release_group_mbid: &str) -> Result<i64, StoreError> {
        let removed = self.conn.execute(
            sql::DELETE_QUARANTINE_FOR_ALBUM.text(),
            rusqlite::params![release_group_mbid],
        )?;
        Ok(removed as i64)
    }

    /// Clear rejected and forensic-held `download_import_decisions` rows for
    /// `release_group_mbid` on explicit manual Retry so previously rejected
    /// copies in `ALBUM_REJECTED_COPIES` can be reconsidered. Never deletes
    /// `download_tasks` rows.
    pub fn clear_rejected_decisions_for_album(
        &self,
        release_group_mbid: &str,
    ) -> Result<i64, StoreError> {
        let trimmed = release_group_mbid.trim();
        if trimmed.is_empty() {
            return Ok(0);
        }
        let ids: Vec<i64> = self.rows(
            sql::RETRY_CLEARABLE_DECISIONS_FOR_ALBUM.text(),
            rusqlite::params![
                trimmed,
                trimmed.to_ascii_lowercase(),
                trimmed.to_ascii_uppercase(),
            ],
            |row| row.get(0),
        )?;
        if ids.is_empty() {
            return Ok(0);
        }
        let mut del = self
            .conn
            .prepare_cached(sql::DELETE_IMPORT_DECISION_BY_ID.text())?;
        let mut removed = 0i64;
        for id in ids {
            removed += del.execute(rusqlite::params![id])? as i64;
        }
        Ok(removed)
    }

    /// Lift the album's blocklist entries for another edition (a song may
    /// be taken from any edition of its album) and for a quality outside the
    /// range (the person may have widened it).
    pub fn delete_refusals_for_album(&self, release_group_mbid: &str) -> Result<i64, StoreError> {
        let removed = self.conn.execute(
            sql::DELETE_REFUSALS_FOR_ALBUM.text(),
            rusqlite::params![release_group_mbid],
        )?;
        Ok(removed as i64)
    }

    /// Every distinct reason spelling the journal stores.
    pub fn stored_reason_spellings(&self) -> Result<Vec<String>, StoreError> {
        self.rows(sql::STORED_REASONS.text(), [], |row| row.get(0))
    }

    /// Retryable tasks: the newest task per target (album, or track plus
    /// user) when that newest task is terminal `failed`/`partial` under
    /// the retry ceiling and not hidden by Clear; a hidden newer task still
    /// counts as the newest. Oldest first so the most overdue retry goes
    /// first. Upgrades are excluded on both sides: a failed upgrade never
    /// auto-retries, and a newer upgrade cannot suppress a user task's
    /// legitimate retry.
    pub fn list_retryable(&self, max_retry_count: i64) -> Result<Vec<TaskRow>, StoreError> {
        self.rows(
            sql::RETRYABLE.text(),
            rusqlite::params![max_retry_count],
            TaskRow::from_row,
        )
    }

    /// Failed album tasks the retry pass never looks at again: past the retry
    /// ceiling, or superseded by a newer task for the same ask. Upgrades are
    /// excluded, as in [`Self::list_retryable`].
    pub fn list_settleable(&self, max_retry_count: i64) -> Result<Vec<TaskRow>, StoreError> {
        self.rows(
            sql::SETTLEABLE.text(),
            rusqlite::params![max_retry_count],
            TaskRow::from_row,
        )
    }

    /// The retry anchor of one task while it is still the newest task for
    /// its target, so the wanted view can show when its retry is due.
    /// `None` once a successor exists or for an upgrade.
    pub fn retry_anchor(&self, task_id: &str) -> Result<Option<RetryAnchor>, StoreError> {
        Ok(self
            .conn
            .query_row(
                sql::RETRY_ANCHOR.text(),
                rusqlite::params![task_id],
                |row| {
                    Ok(RetryAnchor {
                        status: row.get(0)?,
                        retry_count: row.get(1)?,
                        completed_at: row.get::<_, Option<i64>>(2)?.map(secs),
                        updated_at: secs(row.get(3)?),
                        outcome_code: row
                            .get::<_, Option<String>>(4)?
                            .map(|code| Reason::from_stored(&code)),
                        origin: row.get(5)?,
                    })
                },
            )
            .optional()?)
    }

    /// Newest task one owner started for an album or recording since a
    /// time (epoch seconds).
    pub fn task_since(
        &self,
        owner: &str,
        kind: &str,
        key: &str,
        since: f64,
    ) -> Result<Option<String>, StoreError> {
        Ok(self
            .conn
            .query_row(
                sql::TASK_SINCE.text(),
                rusqlite::params![owner, kind, key, ms(since)],
                |row| row.get(0),
            )
            .optional()?)
    }
}

/// Extract the DR drop threshold recorded in a `lower_dynamic_range` decision
/// detail string (e.g. `"... threshold 3 DR)"` or `"... drop >= 3 DR"`).
fn parse_recorded_dr_threshold(detail: &str) -> Option<u8> {
    for marker in ["threshold ", ">= "] {
        if let Some(rest) = detail.split(marker).nth(1) {
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(val) = digits.parse::<u8>()
                && (1..=10).contains(&val)
            {
                return Some(val);
            }
        }
    }
    None
}
