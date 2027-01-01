//! Download task CRUD, queue lookups, status transitions, reimport starts, and idempotency keys.

use rusqlite::OptionalExtension;

use super::super::plan::TaskPlan;
use super::super::sql;
use super::super::state::TaskStatus;
use super::{
    DownloadStore, NarrowHealthReplaceOutcome, NewTask, ReimportStart, StoreError, TaskDetails,
    TaskOutcome, TaskRow, TrackAlbumColumns,
};
use crate::db::ms_from_secs_f64 as ms;
use droppedneedle_kernel::db::statement::ListLen;

impl<'conn> DownloadStore<'conn> {
    /// Insert a queued task row.
    pub fn insert_task(&self, task: &NewTask, now: f64) -> Result<(), StoreError> {
        self.conn.execute(
            sql::INSERT_TASK.text(),
            rusqlite::params![
                task.id,
                task.user_id,
                task.artist_name,
                task.album_title,
                task.release_group_mbid,
                task.origin,
                task.retry_count,
                ms(now),
            ],
        )?;
        Ok(())
    }

    /// Insert a queued exact-track task row. The release-group column keeps
    /// the containing group when known (else empty); the recording MBID is
    /// the lookup key and `download_type` reads `track`.
    pub fn insert_track_task(
        &self,
        task: &NewTask,
        recording_mbid: &str,
        now: f64,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            sql::INSERT_TRACK_TASK.text(),
            rusqlite::params![
                task.id,
                task.user_id,
                task.artist_name,
                task.album_title,
                task.release_group_mbid,
                recording_mbid,
                task.origin,
                task.retry_count,
                ms(now),
            ],
        )?;
        Ok(())
    }

    /// Newest still-active task for one album. Queued rows count as active: a queued task is a live
    /// download-in-progress from the request's view.
    pub fn newest_active_for_album(
        &self,
        release_group_mbid: &str,
    ) -> Result<Option<TaskRow>, StoreError> {
        Ok(self
            .conn
            .query_row(
                sql::NEWEST_ACTIVE_FOR_ALBUM.text(),
                rusqlite::params![release_group_mbid],
                TaskRow::from_row,
            )
            .optional()?)
    }

    /// Any live task, album or track, in one release group.
    pub fn live_task_in_group(
        &self,
        release_group_mbid: &str,
    ) -> Result<Option<String>, StoreError> {
        Ok(self
            .conn
            .query_row(
                sql::LIVE_IN_GROUP.text(),
                rusqlite::params![release_group_mbid.to_ascii_lowercase()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Stamp optional task detail columns after insert (edition pins,
    /// artist identity, track titles). `None` leaves the column as-is.
    pub fn set_task_details(
        &self,
        task_id: &str,
        details: &TaskDetails,
        now: f64,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            sql::SET_TASK_DETAILS.text(),
            rusqlite::params![
                details.release_mbid,
                details.artist_mbid,
                details.year,
                details.track_title,
                ms(now),
                task_id,
            ],
        )?;
        Ok(())
    }

    /// Record the album a single-track task was resolved to: the release
    /// group and edition it is fetched as part of, the album title, and
    /// the track's place on that edition. The landing reads these to check
    /// the file against the album's tracklist.
    pub fn set_track_album(
        &self,
        task_id: &str,
        album: &TrackAlbumColumns,
        now: f64,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            sql::SET_TRACK_ALBUM.text(),
            rusqlite::params![
                album.release_group_mbid,
                album.release_mbid,
                album.album_title,
                album.release_track_mbid,
                album.track_number,
                album.disc_number,
                album.track_count,
                album.duration_seconds,
                album.year,
                ms(now),
                task_id,
            ],
        )?;
        Ok(())
    }

    /// Optional detail columns for one task (edition pins, artist
    /// identity, track titles). Missing rows read as all-`None` so a retry
    /// successor copies whatever the original carried.
    pub fn task_details(&self, task_id: &str) -> Result<TaskDetails, StoreError> {
        type DetailColumns = (Option<String>, Option<String>, Option<i32>, Option<String>);
        let row: Option<DetailColumns> = self
            .conn
            .query_row(
                sql::TASK_DETAILS.text(),
                rusqlite::params![task_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let (release_mbid, artist_mbid, year, track_title) =
            row.unwrap_or((None, None, None, None));
        Ok(TaskDetails {
            release_mbid,
            artist_mbid,
            year,
            track_title,
        })
    }

    /// One task's plan. A task with no row reads as the empty plan; a
    /// stored plan that does not decode is an error, never an empty plan.
    pub fn task_plan(&self, task_id: &str) -> Result<TaskPlan, StoreError> {
        let stored: Option<String> = self
            .conn
            .query_row(sql::TASK_PLAN.text(), rusqlite::params![task_id], |row| {
                row.get(0)
            })
            .optional()?;
        let Some(json) = stored else {
            return Ok(TaskPlan::default());
        };
        TaskPlan::decode(&json).map_err(|error| StoreError::Plan {
            task_id: task_id.to_owned(),
            detail: error.to_string(),
        })
    }

    /// Replace one task's plan.
    pub fn set_task_plan(
        &self,
        task_id: &str,
        plan: &TaskPlan,
        now: f64,
    ) -> Result<(), StoreError> {
        let json = plan.encode().map_err(|error| StoreError::Plan {
            task_id: task_id.to_owned(),
            detail: error.to_string(),
        })?;
        self.conn.execute(
            sql::SET_TASK_PLAN.text(),
            rusqlite::params![json, ms(now), task_id],
        )?;
        Ok(())
    }

    /// Surgically cancel one Audio Health replacement target: remove it from
    /// the live task's plan, rebuild `album_wanted` from the remaining
    /// targets, and cancel the task when no targets remain. A plan-only
    /// narrowing bumps the global activity revision so SSE tabs refresh.
    pub fn narrow_health_replace_target(
        &self,
        track_id: &str,
        now: f64,
    ) -> Result<NarrowHealthReplaceOutcome, StoreError> {
        let rows = self.rows(
            sql::ACTIVE_TASKS_OVERLAY.text(),
            [],
            sql::ActiveTaskOverlayRow::read,
        )?;
        for row in rows {
            let mut plan = TaskPlan::decode(&row.plan_json).map_err(|error| StoreError::Plan {
                task_id: row.id.clone(),
                detail: error.to_string(),
            })?;
            let Some(health) = plan.health_replace.as_mut() else {
                continue;
            };
            let Some(index) = health
                .targets
                .iter()
                .position(|target| target.local_track_id == track_id)
            else {
                continue;
            };
            if TaskStatus::parse(&row.status) == Some(TaskStatus::Processing) {
                return Ok(NarrowHealthReplaceOutcome::Importing);
            }
            health.targets.remove(index);
            let remaining = health.targets.len();
            if remaining == 0 {
                self.cancel_task(&row.id, now)?;
                return Ok(NarrowHealthReplaceOutcome::TaskCancelled {
                    task_id: row.id,
                    search_job_id: row.search_job_id,
                });
            }
            plan.album_wanted = health.wanted_positions();
            self.set_task_plan(&row.id, &plan, now)?;
            self.conn
                .execute(sql::BUMP_DOWNLOAD_ACTIVITY_GLOBAL_REVISION.text(), [])?;
            return Ok(NarrowHealthReplaceOutcome::Narrowed {
                task_id: row.id,
                remaining_tracks: remaining,
            });
        }
        Ok(NarrowHealthReplaceOutcome::NotFound)
    }

    /// Fetch one task row, if it exists.
    pub fn get_task(&self, task_id: &str) -> Result<Option<TaskRow>, StoreError> {
        Ok(self
            .conn
            .query_row(
                sql::TASK_BY_ID.text(),
                rusqlite::params![task_id],
                TaskRow::from_row,
            )
            .optional()?)
    }

    /// Tasks matching any id in `task_ids` (caller chunks to <= 200).
    /// Uses `prepare` instead of `prepare_cached` because `IN (?, ...)`
    /// length varies across calls.
    pub fn get_tasks_by_ids(&self, task_ids: &[String]) -> Result<Vec<TaskRow>, StoreError> {
        if task_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut statement = self
            .conn
            .prepare(&sql::tasks_by_ids(ListLen::new(task_ids.len())))?;
        let rows = statement
            .query_map(rusqlite::params_from_iter(task_ids), TaskRow::from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The worker's admission order. Other queue views keep their own sort.
    pub(in crate::downloads) fn queued_for_worker(&self) -> Result<Vec<TaskRow>, StoreError> {
        self.rows(sql::QUEUED_FOR_WORKER.text(), [], TaskRow::from_row)
    }

    /// Every task currently in one of the given statuses.
    pub fn list_active(&self, statuses: &[TaskStatus]) -> Result<Vec<TaskRow>, StoreError> {
        if statuses.is_empty() {
            return Ok(Vec::new());
        }
        let text = sql::tasks_in(ListLen::new(statuses.len()));
        let wires = statuses.iter().map(|status| status.as_str());
        self.rows(&text, rusqlite::params_from_iter(wires), TaskRow::from_row)
    }

    /// Move a task to a new status, stamping poll and terminal times.
    ///
    /// Terminal statuses also set `completed_at`; every transition bumps
    /// `updated_at` so the landed projection and activity revisions fire.
    pub fn transition_task(
        &self,
        task_id: &str,
        status: TaskStatus,
        now: f64,
        outcome: Option<TaskOutcome<'_>>,
    ) -> Result<(), StoreError> {
        // Terminal rows never move: a retry spawns a successor task while
        // the original stays settled for audit.
        let changed = self.conn.execute(
            sql::TRANSITION_TASK.text(),
            rusqlite::params![
                status.as_str(),
                outcome.map(|outcome| outcome.text),
                ms(now),
                status.is_terminal(),
                task_id,
                outcome.map(|outcome| outcome.reason.code()),
            ],
        )?;
        if changed > 0 && status.is_terminal() {
            self.settle_requests_with_outcome(task_id, status, now, outcome)?;
            self.record_upgrade_notification(task_id, status)?;
        }
        if changed > 0 && matches!(status, TaskStatus::Completed | TaskStatus::Partial) {
            self.conn
                .execute(sql::SETTLE_FILE_COUNTS.text(), rusqlite::params![task_id])?;
        }
        if changed == 0
            && self
                .get_task(task_id)?
                .is_some_and(|row| row.status.is_terminal())
        {
            return Err(StoreError::InvalidTransition(format!(
                "task {task_id} is terminal"
            )));
        }
        Ok(())
    }

    /// Record a watchdog poll without changing status.
    pub fn touch_poll(&self, task_id: &str, now: f64) -> Result<(), StoreError> {
        self.conn
            .execute(sql::TOUCH_POLL.text(), rusqlite::params![ms(now), task_id])?;
        Ok(())
    }

    /// Zero a live task's progress and remote-queue counters on failover or
    /// fresh enqueue so stale numbers never bleed across attempts.
    pub fn reset_task_progress(&self, task_id: &str, now: f64) -> Result<(), StoreError> {
        self.conn.execute(
            sql::RESET_TASK_PROGRESS.text(),
            rusqlite::params![ms(now), task_id],
        )?;
        Ok(())
    }

    /// Link one task to the candidate picked from a search, by a person or
    /// by the automatic search review (`picked_by_person` says which): the
    /// source, the peer, the search job and the position in its list. The
    /// worker fetches exactly that candidate first; the reimport guard
    /// reads these columns back to tell linked tasks from never-started
    /// ones.
    #[allow(clippy::too_many_arguments)]
    pub fn link_candidate(
        &self,
        task_id: &str,
        source: &str,
        source_username: Option<&str>,
        search_job_id: &str,
        candidate_index: i64,
        picked_by_person: bool,
        now: f64,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            sql::LINK_CANDIDATE.text(),
            rusqlite::params![
                source,
                source_username,
                search_job_id,
                candidate_index,
                ms(now),
                task_id,
                picked_by_person
            ],
        )?;
        Ok(())
    }

    /// Name the source the task's newest attempt is on and that attempt's
    /// Soulseek peer (`None` on any other source), so the task reads what
    /// it is really fetching from.
    pub fn set_task_source(
        &self,
        task_id: &str,
        source: &str,
        peer: Option<&str>,
        now: f64,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            sql::SET_TASK_SOURCE.text(),
            rusqlite::params![source, peer, ms(now), task_id],
        )?;
        Ok(())
    }

    /// Whether one task can be reimported: failed or short-landed, with
    /// an attempt whose client handle still names its files (kept on a
    /// failure, or settled without removing the files). Keyed on the
    /// attempt journal, not on the never-written candidate link.
    pub fn is_reimportable(&self, task_id: &str) -> Result<bool, StoreError> {
        Ok(self.conn.query_row(
            sql::REIMPORTABLE.text(),
            rusqlite::params![task_id],
            |row| row.get(0),
        )?)
    }

    /// Start a reimport: the attempt whose files it reads (`attempt_id`)
    /// is taken back from cleanup, then a failed or
    /// short-landed task goes back to `processing` with its error and
    /// completion cleared, so the import can run against the files already
    /// on disk. This is the one write out of a terminal status;
    /// `transition_task` still refuses all others. Both moves compare and
    /// set in one transaction, so cleanup and a reimport never both act
    /// on one attempt.
    pub fn begin_reimport(
        &self,
        task_id: &str,
        attempt_id: &str,
        now: f64,
    ) -> Result<ReimportStart, StoreError> {
        self.begin_reimport_with(task_id, attempt_id, now, sql::BEGIN_REIMPORT.text())
    }

    /// Start an automatic retry reimport: same atomic claim as
    /// [`Self::begin_reimport`], while advancing `retry_count` so automatic
    /// reimports stay bounded by the retry ceiling.
    pub fn begin_auto_reimport(
        &self,
        task_id: &str,
        attempt_id: &str,
        now: f64,
    ) -> Result<ReimportStart, StoreError> {
        self.begin_reimport_with(task_id, attempt_id, now, sql::BEGIN_AUTO_REIMPORT.text())
    }

    fn begin_reimport_with(
        &self,
        task_id: &str,
        attempt_id: &str,
        now: f64,
        update_sql: &str,
    ) -> Result<ReimportStart, StoreError> {
        let Some(pre_task) = self.get_task(task_id)? else {
            return Ok(ReimportStart::NotReimportable);
        };
        if !matches!(pre_task.status, TaskStatus::Failed | TaskStatus::Partial) {
            return Ok(ReimportStart::NotReimportable);
        }
        let was_partial = pre_task.status == TaskStatus::Partial;
        let claimed = self.conn.execute(
            sql::CLAIM_REIMPORT.text(),
            rusqlite::params![ms(now), attempt_id],
        )?;
        if claimed == 0 {
            return Ok(ReimportStart::FilesGone);
        }
        self.conn
            .execute(update_sql, rusqlite::params![ms(now), task_id])?;
        let task = self.get_task(task_id)?.ok_or_else(|| {
            StoreError::InvalidTransition(format!("task {task_id} disappeared during reimport"))
        })?;
        let attempt = self.get_attempt(attempt_id)?.ok_or_else(|| {
            StoreError::InvalidTransition(format!(
                "attempt {attempt_id} disappeared during reimport"
            ))
        })?;
        Ok(ReimportStart::Begun {
            task: Box::new(task),
            attempt: Box::new(attempt),
            was_partial,
        })
    }

    /// Hand one task's kept files to cleanup (discard): the task was
    /// stopped or its album removed.
    pub fn release_task_kept(&self, task_id: &str, now: f64) -> Result<(), StoreError> {
        self.conn.execute(
            sql::RELEASE_TASK_KEPT.text(),
            rusqlite::params![ms(now), task_id],
        )?;
        Ok(())
    }

    /// Hand kept files to cleanup (discard): those of cancelled or removed
    /// tasks, and those kept since before `kept_before` whose task is not
    /// running. Answers each moved attempt as (attempt id, task id).
    pub fn release_kept(
        &self,
        now: f64,
        kept_before: f64,
    ) -> Result<Vec<(String, String)>, StoreError> {
        self.rows(
            sql::RELEASE_KEPT.text(),
            rusqlite::params![ms(now), ms(kept_before)],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
    }

    /// Claim an idempotency key. Returns true on first claim; a repeat
    /// claim returns false and must not trigger a second fetch.
    pub fn claim_key(
        &self,
        key: &str,
        task_id: &str,
        operation: &str,
        now: f64,
    ) -> Result<bool, StoreError> {
        let changed = self.conn.execute(
            sql::CLAIM_KEY.text(),
            rusqlite::params![key, task_id, operation, ms(now)],
        )?;
        Ok(changed == 1)
    }

    /// Task id behind an idempotency key, if the key was claimed before.
    /// Lets a repeat dispatch answer the original task instead of minting
    /// a duplicate.
    pub fn task_id_for_key(&self, key: &str) -> Result<Option<String>, StoreError> {
        Ok(self
            .conn
            .query_row(sql::TASK_FOR_KEY.text(), rusqlite::params![key], |row| {
                row.get::<_, String>(0)
            })
            .optional()?)
    }

    /// Release an idempotency key claimed by a dispatch whose insert then
    /// failed. Without this the key would dangle, pointing a repeat at a
    /// task id that was never written.
    pub fn release_key(&self, key: &str) -> Result<(), StoreError> {
        self.conn
            .execute(sql::RELEASE_KEY.text(), rusqlite::params![key])?;
        Ok(())
    }
}
