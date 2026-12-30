//! The statements of `library_operation_jobs` and `library_operation_work`.
//! The five lease statements follow the named-parameter contract of the
//! kernel's lease core. Every time is integer milliseconds.

/// A condition on `job` (a `library_operation_jobs` row) that holds while
/// the job still has work coming on its albums: queued, running, paused,
/// or ready and not past its expiry. A ready preview past its expiry can
/// never be applied, so it holds nothing back; one with no expiry stored
/// still does. A dry run for turning automatic management on is never
/// applied either, so it holds nothing back while ready. `$now` is the SQL
/// parameter holding the current time in milliseconds.
macro_rules! live_job {
    ($now:literal) => {
        concat!(
            "(job.state IN ('queued','running','paused') OR (job.state = 'ready' \
             AND NOT EXISTS(SELECT 1 FROM library_management_job_snapshots expiry \
             WHERE expiry.job_id = job.id AND (expiry.preview_expires_at <= ",
            $now,
            " OR expiry.proposed_settings_revision IS NOT NULL))))"
        )
    };
}
pub(crate) use live_job;

/// A condition on `job` (a `library_operation_jobs` row) that holds once a
/// management preview that was never applied is done with: still planning
/// or ready, not queued, running or paused, at least a day past its stored
/// expiry (one with no expiry stored never is), and no live job (as
/// [`live_job!`] says) was made from it. A duplicate resolution made from a
/// preview reads that preview's plan while it plans. `$now` is the SQL
/// parameter holding the current time in milliseconds.
macro_rules! dead_preview {
    ($now:literal) => {
        concat!(
            "(job.state NOT IN ('queued','running','paused') AND EXISTS(SELECT 1 \
             FROM library_management_job_snapshots dead WHERE dead.job_id = job.id \
             AND dead.phase IN ('planning','ready') AND dead.preview_expires_at IS NOT NULL \
             AND dead.preview_expires_at <= ",
            $now,
            " - 86400000 AND NOT EXISTS(SELECT 1 FROM library_management_job_snapshots link \
             JOIN library_operation_jobs job ON job.id = link.job_id \
             WHERE link.linked_operation_job_id = dead.job_id AND ",
            $crate::jobs::sql::live_job!($now),
            ")))"
        )
    };
}
pub(crate) use dead_preview;

use super::WorkState;
use droppedneedle_kernel::db::time::Millis;

use super::states::{ControlRequest, OperationState};

droppedneedle_kernel::sql! {
/// One job row, as [`JobRow`] reads it.
pub(super) fragment JOB_ROW = "SELECT id, kind, state, requested_by_user_id, \
         expected_work_count, completed_count, succeeded_count, failed_count, skipped_count, \
         control_request, terminal_code, reidentification_attempt_count, row_revision, \
         event_revision, created_at, updated_at FROM library_operation_jobs";
/// One job by id (`?1`).
pub(super) JOB_BY_ID = JOB_ROW + " WHERE id = ?1";
/// One job by its row number (`?1`), after a claim.
pub(super) JOB_BY_ROWID = JOB_ROW + " WHERE rowid = ?1";
/// The job an idempotency key (`?1`) made.
pub(super) JOB_BY_KEY = JOB_ROW + " WHERE idempotency_key = ?1";
/// A job's row number (`?1` is its id), for the lease core.
pub(super) ROWID = "SELECT rowid FROM library_operation_jobs WHERE id = ?1";
/// Bump the operation event stream revision so SSE followers emit `activity.changed`.
pub(super) BUMP_OPERATION_STREAM = "INSERT INTO library_event_stream_revisions (stream_kind, value) \
         VALUES ('operation', 1) \
         ON CONFLICT (stream_kind) DO UPDATE SET value = value + 1";
/// A new queued job.
pub(super) INSERT_JOB = "INSERT INTO library_operation_jobs (id, kind, state, \
         requested_by_user_id, input_catalog_revision, expected_work_count, idempotency_key, \
         created_at, updated_at) \
         VALUES (:id, :kind, 'queued', :requested_by, :catalog_revision, :work_count, :key, \
         :now, :now)";
/// A new job that is already planned and ready for apply.
pub(super) INSERT_READY_JOB = "INSERT INTO library_operation_jobs (id, kind, state, \
         requested_by_user_id, input_catalog_revision, expected_work_count, idempotency_key, \
         created_at, updated_at) \
         VALUES (:id, :kind, 'ready', :requested_by, :catalog_revision, :work_count, :key, \
         :now, :now)";
/// A new job staged in `queued` while multi-chunk plan items are written.
/// Its snapshot stays at `phase = 'ready'` so workers never claim it and its
/// `idempotency_key` stays NULL until [`FINALIZE_STAGED_JOB`] commits.
pub(super) INSERT_STAGED_JOB = "INSERT INTO library_operation_jobs (id, kind, state, \
         requested_by_user_id, input_catalog_revision, expected_work_count, idempotency_key, \
         created_at, updated_at) \
         VALUES (:id, :kind, 'queued', :requested_by, :catalog_revision, :work_count, NULL, \
         :now, :now)";
/// Publish a fully staged ready job and attach its idempotency key.
pub(super) FINALIZE_STAGED_JOB = "UPDATE library_operation_jobs \
         SET state = 'ready', idempotency_key = :key, updated_at = :now, \
         row_revision = row_revision + 1, event_revision = event_revision + 1 \
         WHERE id = :id AND state = 'queued'";
/// Hold an existing ready preview out of `ready` while multi-chunk replan
/// items are staged beside the old bundle rows.
pub(super) HOLD_READY_FOR_REPLAN = "UPDATE library_operation_jobs \
         SET state = 'queued', updated_at = :now, \
             row_revision = row_revision + 1, event_revision = event_revision + 1 \
         WHERE id = :id AND state = 'ready' \
           AND EXISTS (SELECT 1 FROM library_management_job_snapshots \
               WHERE job_id = :id AND phase = 'ready' AND staging_cursor IS NULL)";
/// Restore a preview held by [`HOLD_READY_FOR_REPLAN`] back to `ready`.
pub(super) RESTORE_READY_AFTER_REPLAN = "UPDATE library_operation_jobs \
         SET state = 'ready', updated_at = :now, \
             row_revision = row_revision + 1, event_revision = event_revision + 1 \
         WHERE id = :id AND state = 'queued' \
           AND EXISTS (SELECT 1 FROM library_management_job_snapshots \
               WHERE job_id = :id AND phase = 'ready' AND staging_cursor = :cursor)";
/// Remove an unpublished staging job (cascading its snapshot and plan items).
pub(super) DELETE_STAGED_JOB = "DELETE FROM library_operation_jobs \
         WHERE id = ?1 AND state = 'queued' \
           AND EXISTS (SELECT 1 FROM library_management_job_snapshots \
               WHERE job_id = ?1 AND phase = 'ready' AND staging_cursor = ?2)";
/// A new job that is already completed (single-pass import bookkeeping).
pub(super) INSERT_COMPLETED_JOB = "INSERT INTO library_operation_jobs (id, kind, state, \
         requested_by_user_id, input_catalog_revision, expected_work_count, completed_count, \
         succeeded_count, terminal_code, idempotency_key, created_at, updated_at, terminal_at) \
         VALUES (:id, :kind, 'succeeded', :requested_by, :catalog_revision, :work_count, \
         :work_count, :work_count, :code, :key, :now, :now, :now)";
/// A job of a kind that is already done, under an idempotency key;
/// nothing when the key is taken.
pub(super) INSERT_DONE = "INSERT INTO library_operation_jobs (id, kind, state, \
         terminal_code, idempotency_key, created_at, updated_at, terminal_at) \
         VALUES (:id, :kind, 'succeeded', :code, :key, :now, :now, :now) \
         ON CONFLICT DO NOTHING";
/// The running job of a kind an owner holds.
pub(super) HELD_JOB = JOB_ROW + " WHERE kind = ?1 AND state = 'running' AND lease_owner = ?2";
/// The jobs of a kind (`?1`) still to finish, or that ended at or after
/// `?2`, the running one first and then newest first, at most `?3`.
pub(super) RECENT_JOBS = JOB_ROW + " WHERE kind = ?1 \
         AND (state IN ('queued', 'running', 'paused') OR terminal_at >= ?2) \
         AND NOT (kind = 'library_management' AND state = 'queued' \
             AND EXISTS (SELECT 1 FROM library_management_job_snapshots s \
                 WHERE s.job_id = library_operation_jobs.id \
                   AND s.phase = 'ready' AND s.staging_cursor IS NOT NULL)) \
         ORDER BY state = 'running' DESC, created_at DESC, id LIMIT ?3";
/// A new pending work item.
pub(super) INSERT_WORK = "INSERT INTO library_operation_work (job_id, ordinal, \
         local_album_id, local_track_id, expected_subject_revision, expected_input_revision, \
         action, idempotency_key, state, updated_at) \
         VALUES (:job, :ordinal, :album, :track, :subject_revision, :input_revision, :action, \
         :key, 'pending', :now)";

/// A new pending work item with its input.
pub(super) INSERT_WORK_WITH_INPUT = "INSERT INTO library_operation_work (job_id, ordinal, \
         local_album_id, local_track_id, expected_subject_revision, expected_input_revision, \
         action, idempotency_key, state, checkpoint_json, updated_at) \
         VALUES (:job, :ordinal, :album, :track, :subject_revision, :input_revision, :action, \
         :key, 'pending', :input, :now)";
/// One work item's subject, expectations, action and input.
pub(super) WORK_ITEM = "SELECT local_album_id, expected_subject_revision, \
         expected_input_revision, action, checkpoint_json FROM library_operation_work \
         WHERE job_id = :job AND ordinal = :ordinal";
/// The work item a job left running, if any.
pub(super) RUNNING_WORK = "SELECT ordinal FROM library_operation_work \
         WHERE job_id = :job AND state = 'running' ORDER BY ordinal LIMIT 1";
/// A job's skipped work, counted by why.
pub(super) SKIPPED_BY_CODE = "SELECT COALESCE(failure_code, '') AS failure_code, COUNT(*) AS total \
         FROM library_operation_work WHERE job_id = :job AND state = 'skipped' \
         GROUP BY failure_code ORDER BY COUNT(*) DESC, failure_code";

/// Take the next due queued job of a kind. A management job waits in
/// the queue only while it has files to plan or write.
pub(super) CLAIM = "UPDATE library_operation_jobs SET state = 'running', \
         started_at = COALESCE(started_at, :now), lease_owner = :owner, \
         lease_expires_at = :lease_until, heartbeat_at = :now, \
         updated_at = :now, next_attempt_at = NULL, \
         row_revision = row_revision + 1, event_revision = event_revision + 1 \
         WHERE id = (SELECT j.id FROM library_operation_jobs j \
             WHERE j.kind = :scope AND j.state = 'queued' \
             AND (j.next_attempt_at IS NULL OR j.next_attempt_at <= :now) \
             AND (j.kind <> 'library_management' OR EXISTS (SELECT 1 \
                 FROM library_management_job_snapshots s WHERE s.job_id = j.id \
                 AND s.phase IN ('planning', 'applying', 'undoing', 'restoring'))) \
             ORDER BY j.updated_at, j.created_at, j.id LIMIT 1) \
         RETURNING rowid";
/// Extend a lease, for its owner only.
pub(super) HEARTBEAT = "UPDATE library_operation_jobs \
         SET lease_expires_at = :lease_until, heartbeat_at = :now \
         WHERE rowid = :id AND state = 'running' AND lease_owner = :owner";
/// Put a running job back in the queue, for its owner only.
pub(super) RELEASE = "UPDATE library_operation_jobs SET state = 'queued', \
         lease_owner = NULL, lease_expires_at = NULL, heartbeat_at = NULL, \
         updated_at = :now, row_revision = row_revision + 1, \
         event_revision = event_revision + 1 \
         WHERE rowid = :id AND state = 'running' AND lease_owner = :owner";
/// Requeue the jobs of a kind whose lease ran out.
pub(super) RECOVER_EXPIRED = "UPDATE library_operation_jobs SET state = 'queued', \
         lease_owner = NULL, lease_expires_at = NULL, heartbeat_at = NULL, \
         updated_at = :now, row_revision = row_revision + 1, \
         event_revision = event_revision + 1 \
         WHERE kind = :scope AND state = 'running' AND lease_expires_at <= :now";
/// Requeue every running job of a kind: an earlier process held them.
pub(super) RECOVER_AT_START = "UPDATE library_operation_jobs SET state = 'queued', \
         lease_owner = NULL, lease_expires_at = NULL, heartbeat_at = NULL, \
         updated_at = :now, row_revision = row_revision + 1, \
         event_revision = event_revision + 1 \
         WHERE kind = :scope AND state = 'running'";
/// The running work of the jobs [`RECOVER_EXPIRED`] is about to
/// requeue goes back to pending.
pub(super) WORK_RECOVER_EXPIRED = "UPDATE library_operation_work SET state = 'pending', \
         updated_at = :now, row_revision = row_revision + 1 \
         WHERE state = 'running' AND job_id IN (SELECT id FROM library_operation_jobs \
             WHERE kind = :kind AND state = 'running' AND lease_expires_at <= :now)";
/// The running work of the jobs [`RECOVER_AT_START`] is about to
/// requeue goes back to pending.
pub(super) WORK_RECOVER_AT_START = "UPDATE library_operation_work SET state = 'pending', \
         updated_at = :now, row_revision = row_revision + 1 \
         WHERE state = 'running' AND job_id IN (SELECT id FROM library_operation_jobs \
             WHERE kind = :kind AND state = 'running')";

/// Whether an owner holds a running job.
pub(super) HOLDS = "SELECT EXISTS (SELECT 1 FROM library_operation_jobs \
         WHERE id = :id AND state = 'running' AND lease_owner = :owner)";
/// The control an owner's running job carries.
pub(super) HELD_CONTROL = "SELECT control_request FROM library_operation_jobs \
         WHERE id = :id AND state = 'running' AND lease_owner = :owner";
/// Honour a pause or a stop: the job leaves `running` and its lease.
pub(super) HALT = "UPDATE library_operation_jobs SET state = :state, \
         control_request = 'none', terminal_code = COALESCE(terminal_code, :code), \
         lease_owner = NULL, lease_expires_at = NULL, heartbeat_at = NULL, updated_at = :now, \
         terminal_at = CASE WHEN :state = 'stopped' THEN :now ELSE terminal_at END, \
         row_revision = row_revision + 1, event_revision = event_revision + 1 \
         WHERE id = :id";
/// A job's running work goes back to pending, with `:code` as its
/// reason when one is given.
pub(super) WORK_BACK_TO_PENDING = "UPDATE library_operation_work SET state = 'pending', \
         failure_code = COALESCE(:code, failure_code), updated_at = :now, \
         row_revision = row_revision + 1 \
         WHERE job_id = :job AND state = 'running'";
/// End an owner's running job.
pub(super) FINISH = "UPDATE library_operation_jobs SET state = :state, \
         terminal_code = :code, terminal_at = :now, updated_at = :now, \
         lease_owner = NULL, lease_expires_at = NULL, heartbeat_at = NULL, \
         completed_count = CASE WHEN :tally = 0 THEN completed_count \
             ELSE expected_work_count END, \
         succeeded_count = CASE WHEN :tally = 2 THEN expected_work_count \
             ELSE succeeded_count END, \
         failed_count = CASE WHEN :tally = 1 THEN expected_work_count ELSE failed_count END, \
         row_revision = row_revision + 1, event_revision = event_revision + 1 \
         WHERE id = :id AND state = 'running' AND lease_owner = :owner";
/// An owner's running job has planned its work and waits for a person.
pub(super) PARK_READY = "UPDATE library_operation_jobs SET state = 'ready', \
         lease_owner = NULL, lease_expires_at = NULL, heartbeat_at = NULL, \
         updated_at = :now, expected_work_count = 0, completed_count = 0, \
         row_revision = row_revision + 1, event_revision = event_revision + 1 \
         WHERE id = :id AND state = 'running' AND lease_owner = :owner";
/// Set the total album count for a running preview's planning phase without
/// bumping `row_revision` (so pause/stop controls keep their revision).
pub(super) SET_PLANNING_TOTAL = "UPDATE library_operation_jobs \
         SET expected_work_count = :expected, completed_count = 0, updated_at = :now, \
         event_revision = event_revision + 1 \
         WHERE id = :id AND state = 'running' AND lease_owner = :owner";
/// Update how many albums a running preview has planned so far without
/// bumping `row_revision`.
pub(super) UPDATE_PLANNING_PROGRESS = "UPDATE library_operation_jobs \
         SET completed_count = :completed, updated_at = :now, \
         event_revision = event_revision + 1 \
         WHERE id = :id AND state = 'running' AND lease_owner = :owner";
/// An owner's running job has checked its work and waits for a
/// person, its counts and code kept.
pub(super) REPORT_READY = "UPDATE library_operation_jobs SET state = 'ready', \
         terminal_code = :code, terminal_at = NULL, lease_owner = NULL, \
         lease_expires_at = NULL, heartbeat_at = NULL, updated_at = :now, \
         row_revision = row_revision + 1, event_revision = event_revision + 1 \
         WHERE id = :id AND state = 'running' AND lease_owner = :owner";
/// A released job waits until `:at` before a claim takes it again.
pub(super) RETRY_AT = "UPDATE library_operation_jobs SET next_attempt_at = :at \
         WHERE id = :id AND state = 'queued'";
/// Clear backoff on queued management jobs waiting on publish recovery so
/// they claim immediately once a bundle settles.
pub(super) WAKE_WAITING_ON_RECOVERY = "UPDATE library_operation_jobs SET next_attempt_at = NULL \
         WHERE kind = 'library_management' AND state = 'queued' \
         AND next_attempt_at IS NOT NULL \
         AND id IN (SELECT job_id FROM library_operation_work \
             WHERE state = 'pending' AND failure_code = :reason)";
/// End a ready job that has nothing to write, as done.
pub(super) COMPLETE_READY = "UPDATE library_operation_jobs SET state = 'succeeded', \
         terminal_code = :code, terminal_at = :now, expected_work_count = 0, \
         updated_at = :now, row_revision = row_revision + 1, \
         event_revision = event_revision + 1 \
         WHERE id = :id AND state = 'ready'";
/// Queue a job again with fresh counts for `:work_count` items.
pub(super) QUEUE_WORK = "UPDATE library_operation_jobs SET state = 'queued', \
         expected_work_count = :work_count, completed_count = 0, succeeded_count = 0, \
         failed_count = 0, skipped_count = 0, terminal_code = NULL, terminal_at = NULL, \
         updated_at = :now, row_revision = row_revision + 1, \
         event_revision = event_revision + 1 \
         WHERE id = :id";
/// Set a management preview aside: one still planning or waiting to be
/// applied, under the revision the caller saw.
pub(super) DISCARD_PREVIEW = "UPDATE library_operation_jobs SET state = 'cancelled', \
         terminal_code = :code, terminal_at = :now, updated_at = :now, \
         row_revision = row_revision + 1, event_revision = event_revision + 1 \
         WHERE id = :id AND kind = 'library_management' AND row_revision = :revision \
         AND state IN ('ready', 'queued', 'paused', 'stopped', 'failed') \
         AND id IN (SELECT job_id FROM library_management_job_snapshots \
             WHERE phase IN ('planning', 'ready') AND staging_cursor IS NULL)";
/// A job whose plan items changed while nothing ran it (`?1`): its
/// revisions move, so a page or a request that read the old plan sees it.
pub(crate) PLAN_CHANGED = "UPDATE library_operation_jobs \
         SET row_revision = row_revision + 1, event_revision = event_revision + 1 WHERE id = ?1";

/// Ask the running worker to pause or stop.
pub(super) CONTROL_REQUEST = "UPDATE library_operation_jobs SET control_request = :request, \
         updated_at = :now, row_revision = row_revision + 1, \
         event_revision = event_revision + 1 \
         WHERE id = :id AND row_revision = :revision";
/// Stop a job nothing is running.
pub(super) CONTROL_STOP_NOW = "UPDATE library_operation_jobs SET state = 'stopped', \
         control_request = 'none', terminal_code = 'STOPPED', terminal_at = :now, \
         lease_owner = NULL, lease_expires_at = NULL, heartbeat_at = NULL, updated_at = :now, \
         row_revision = row_revision + 1, event_revision = event_revision + 1 \
         WHERE id = :id AND row_revision = :revision";
/// Cancel and discard a ready management preview so it can never be resumed.
pub(super) CONTROL_DISCARD_PREVIEW = "UPDATE library_operation_jobs SET state = 'cancelled', \
         control_request = 'none', terminal_code = 'PREVIEW_STOPPED', terminal_at = :now, \
         lease_owner = NULL, lease_expires_at = NULL, heartbeat_at = NULL, updated_at = :now, \
         row_revision = row_revision + 1, event_revision = event_revision + 1 \
         WHERE id = :id AND row_revision = :revision";
/// Current phase of a management job snapshot, if any.
pub(super) MANAGEMENT_PHASE = "SELECT phase FROM library_management_job_snapshots WHERE job_id = ?1";
/// Active staging cursor of a management job snapshot, if any.
pub(super) MANAGEMENT_STAGING_CURSOR = "SELECT staging_cursor FROM library_management_job_snapshots WHERE job_id = ?1";
/// Queue a job again from the start.
pub(super) CONTROL_RESTART = "UPDATE library_operation_jobs SET state = 'queued', \
         control_request = 'none', terminal_code = NULL, terminal_at = NULL, \
         next_attempt_at = NULL, completed_count = 0, succeeded_count = 0, failed_count = 0, \
         skipped_count = 0, updated_at = :now, row_revision = row_revision + 1, \
         event_revision = event_revision + 1 \
         WHERE id = :id AND row_revision = :revision";
/// Queue a job again for its failed work.
pub(super) CONTROL_RETRY_FAILED = "UPDATE library_operation_jobs SET state = 'queued', \
         control_request = 'none', terminal_code = NULL, terminal_at = NULL, \
         next_attempt_at = NULL, reidentification_attempt_count = 0, completed_count = 0, \
         failed_count = 0, updated_at = :now, row_revision = row_revision + 1, \
         event_revision = event_revision + 1 \
         WHERE id = :id AND row_revision = :revision";
/// Queue a job again where it left off.
pub(super) CONTROL_CONTINUE = "UPDATE library_operation_jobs SET state = 'queued', \
         control_request = 'none', terminal_code = NULL, terminal_at = NULL, \
         next_attempt_at = NULL, updated_at = :now, row_revision = row_revision + 1, \
         event_revision = event_revision + 1 \
         WHERE id = :id AND row_revision = :revision";
/// Every work item of a job back to pending, its outcome and bundle
/// cleared.
pub(super) WORK_RESET_ALL = "UPDATE library_operation_work SET state = 'pending', \
         failure_code = NULL, result_json = NULL, bundle_id = NULL, updated_at = :now, \
         row_revision = row_revision + 1 WHERE job_id = :job";
/// A job's failed and running work back to pending, its outcome and
/// bundle cleared.
pub(super) WORK_RESET_FAILED = "UPDATE library_operation_work SET state = 'pending', \
         failure_code = NULL, result_json = NULL, bundle_id = NULL, updated_at = :now, \
         row_revision = row_revision + 1 \
         WHERE job_id = :job AND state IN ('failed', 'running')";

/// A job's next pending work item.
pub(super) NEXT_WORK = "SELECT ordinal FROM library_operation_work \
         WHERE job_id = :job AND state = 'pending' ORDER BY ordinal LIMIT 1";
/// A job's next pending work item at or after `:min_ordinal`.
pub(super) NEXT_WORK_FROM = "SELECT ordinal FROM library_operation_work \
         WHERE job_id = :job AND state = 'pending' AND ordinal >= :min_ordinal \
         ORDER BY ordinal LIMIT 1";
/// Start one work item.
pub(super) START_WORK = "UPDATE library_operation_work SET state = 'running', \
         failure_code = NULL, updated_at = :now, row_revision = row_revision + 1 \
         WHERE job_id = :job AND ordinal = :ordinal";
/// Record one work item's outcome.
pub(super) FINISH_WORK = "UPDATE library_operation_work SET state = :state, \
         failure_code = :code, result_json = :result, updated_at = :now, \
         row_revision = row_revision + 1 WHERE job_id = :job AND ordinal = :ordinal";
/// Count one finished work item on its job.
pub(super) COUNT_WORK = "UPDATE library_operation_jobs \
         SET completed_count = completed_count + 1, \
         succeeded_count = succeeded_count + (:state = 'succeeded'), \
         failed_count = failed_count + (:state = 'failed'), \
         skipped_count = skipped_count + (:state = 'skipped'), updated_at = :now, \
         row_revision = row_revision + 1, event_revision = event_revision + 1 \
         WHERE id = :job";
/// Record the outcome of a job's running work.
pub(super) FINISH_RUNNING_WORK = "UPDATE library_operation_work SET state = :state, \
         failure_code = :code, result_json = COALESCE(:result, result_json), \
         updated_at = :now, row_revision = row_revision + 1 \
         WHERE job_id = :job AND state = 'running'";

/// The publish bundle a work item writes under, once it has one.
pub(super) WORK_BUNDLE = "SELECT bundle_id FROM library_operation_work \
         WHERE job_id = :job AND ordinal = :ordinal";
/// Record the publish bundle a work item is about to write under.
pub(super) SET_WORK_BUNDLE = "UPDATE library_operation_work SET bundle_id = :bundle, \
         row_revision = row_revision + 1 WHERE job_id = :job AND ordinal = :ordinal";
/// The work item (job, ordinal) that wrote under a bundle.
pub(super) WORK_OF_BUNDLE = "SELECT job_id, ordinal FROM library_operation_work \
         WHERE bundle_id = :bundle";

pub(super) WORK_RESULTS = "SELECT ordinal, local_album_id, local_track_id, action, state, failure_code, \
     result_json, bundle_id FROM library_operation_work WHERE job_id = ?1 ORDER BY ordinal LIMIT ?2";
pub(super) CONTROL_OF_IDEMPOTENCY_KEY = "SELECT job_id, control FROM library_operation_control_idempotency \
             WHERE idempotency_key = ?1";
pub(super) RECORD_CONTROL_REQUEST = "INSERT INTO library_operation_control_idempotency \
         (idempotency_key, job_id, control, requested_at) VALUES (?1, ?2, ?3, ?4)";
pub(super) CLEAR_REIDENTIFICATION_RESULT = "UPDATE library_reidentification_snapshots SET result_json = NULL, \
             selected_candidate_key = NULL WHERE job_id = ?1";
pub(super) row JobRow for [JOB_BY_ID, JOB_BY_ROWID, JOB_BY_KEY, HELD_JOB, RECENT_JOBS] {
    id: String,
    kind: String,
    state: OperationState,
    requested_by_user_id: Option<String>,
    expected_work_count: i64,
    completed_count: i64,
    succeeded_count: i64,
    failed_count: i64,
    skipped_count: i64,
    control_request: ControlRequest,
    terminal_code: Option<String>,
    reidentification_attempt_count: i64,
    row_revision: i64,
    event_revision: i64,
    created_at: Millis,
    updated_at: Millis,
}
pub(super) row WorkItemRow for [WORK_ITEM] {
    local_album_id: Option<String>,
    expected_subject_revision: i64,
    expected_input_revision: String,
    action: String,
    checkpoint_json: Option<String>,
}
pub(super) row SkippedCount for [SKIPPED_BY_CODE] {
    failure_code: String,
    total: i64,
}
pub(super) row BundleWork for [WORK_OF_BUNDLE] {
    job_id: String,
    ordinal: i64,
}
pub(super) row WorkResultRow for [WORK_RESULTS] {
    ordinal: i64,
    local_album_id: Option<String>,
    local_track_id: Option<String>,
    action: String,
    state: WorkState,
    failure_code: Option<String>,
    result_json: Option<String>,
    bundle_id: Option<String>,
}
pub(super) row ControlKey for [CONTROL_OF_IDEMPOTENCY_KEY] {
    job_id: String,
    control: String,
}}
