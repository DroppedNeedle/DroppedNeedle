//! The statements of the download journal (`download_tasks`,
//! `download_attempts`, `download_idempotency_keys`, `download_quarantine`)
//! and of the queue reads built on it.

use droppedneedle_kernel::db::statement::ListLen;

droppedneedle_kernel::sql! {
    /// Every task column, for `TaskRow::from_row` and the
    /// queue view's extras.
    pub(super) fragment TASK_ROW = "SELECT * FROM download_tasks";
    /// One task by id (`?1`).
    pub(super) TASK_BY_ID = TASK_ROW + " WHERE id = ?1";
    /// Tasks by a list of ids.
    family TASKS_BY_IDS = tasks_by_ids;
    /// The three columns needed to settle a finished task's album waits (`?1`).
    pub(super) TASK_SETTLE_KEY = "SELECT download_type, release_group_mbid, recording_mbid \
             FROM download_tasks WHERE id = ?1";
    /// The settle-key columns of one task.
    pub(crate) row TaskSettleKey for [TASK_SETTLE_KEY] {
        download_type: String,
        release_group_mbid: String,
        recording_mbid: Option<String>,
    }
    /// Queued tasks in the worker's order: songs a person asked for first,
    /// by when they asked, then everything else oldest first. Only the
    /// request a task serves counts.
    pub(super) QUEUED_FOR_WORKER = "SELECT t.* FROM download_tasks t \
         LEFT JOIN request_history r ON r.musicbrainz_id_lower = t.request_history_mbid \
              AND r.download_task_id = t.id \
         WHERE t.status = 'queued' ORDER BY r.direct_at NULLS LAST, t.created_at, t.rowid";
    /// A new queued album task.
    pub(super) INSERT_TASK = "INSERT INTO download_tasks \
             (id, user_id, artist_name, album_title, release_group_mbid, origin, \
              retry_count, status, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'queued', ?8, ?8)";
    /// A new queued exact-track task.
    pub(super) INSERT_TRACK_TASK = "INSERT INTO download_tasks \
             (id, user_id, artist_name, album_title, release_group_mbid, recording_mbid, \
              download_type, origin, retry_count, status, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'track', ?7, ?8, 'queued', ?9, ?9)";
    /// The newest live task for one album (`?1`).
    pub(super) NEWEST_ACTIVE_FOR_ALBUM = TASK_ROW + " WHERE release_group_mbid = ?1 \
             AND download_type = 'album' AND status IN ('queued', 'downloading', 'processing') \
             ORDER BY created_at DESC, rowid DESC LIMIT 1";
    /// A live task of any owner or origin fetching what task `?1` asks for:
    /// the same album (release group, any case) for an album task, the
    /// same recording for a track task.
    pub(super) LIVE_TWIN = "SELECT n.id FROM download_tasks t JOIN download_tasks n \
             ON n.id != t.id AND n.download_type = t.download_type \
             AND ((t.download_type = 'album' AND t.release_group_mbid != '' \
                   AND lower(n.release_group_mbid) = lower(t.release_group_mbid)) \
               OR (t.download_type = 'track' AND COALESCE(t.recording_mbid, '') != '' \
                   AND n.recording_mbid = t.recording_mbid)) \
             WHERE t.id = ?1 AND n.status IN ('queued', 'downloading', 'processing') \
             ORDER BY n.created_at DESC, n.rowid DESC LIMIT 1";
    /// Whether an album task of the same ask as task `?1` (owner, album,
    /// not an upgrade) landed short: the library then holds the album in
    /// part, from this ask itself.
    pub(super) ASK_LANDED_SHORT = "SELECT EXISTS (SELECT 1 FROM download_tasks t \
             JOIN download_tasks n ON n.user_id = t.user_id AND n.download_type = 'album' \
              AND n.release_group_mbid != '' \
              AND lower(n.release_group_mbid) = lower(t.release_group_mbid) \
              AND n.origin != 'upgrade' AND n.status = 'partial' \
             WHERE t.id = ?1)";
    /// Copies a landing turned down for album `?1` (any case): as the wrong
    /// track, with `?2` as not better than the library's copy, and with
    /// `?3`/`?4`/`?5` for active forensic/DR policies (`suspect_transcode`,
    /// `lower_dynamic_range`, `corrupt`), covering both permanent rejections
    /// and held batches where at least one file was discarded and none remain
    /// held. Each as the handle of the attempt that fetched it, its reason,
    /// and detail text for threshold checks.
    pub(super) ALBUM_REJECTED_COPIES = "SELECT DISTINCT a.handle_json, d.reason_code, \
             COALESCE(d.detail, '') AS detail \
             FROM download_tasks t \
             JOIN download_import_decisions d ON d.task_id = t.id \
             JOIN download_attempts a ON a.id = d.attempt_id \
             WHERE t.release_group_mbid != '' AND lower(t.release_group_mbid) = lower(?1) \
               AND a.handle_json != '' \
               AND ((d.outcome = 'rejected' \
                     AND (d.reason_code = 'wrong_track' \
                          OR (?2 AND d.reason_code = 'not_an_upgrade') \
                          OR (?3 AND d.reason_code = 'suspect_transcode') \
                          OR (?4 AND d.reason_code = 'lower_dynamic_range') \
                          OR (?5 AND d.reason_code = 'corrupt'))) \
                    OR (d.outcome = 'held' \
                        AND ((?3 AND d.reason_code = 'suspect_transcode') \
                             OR (?4 AND d.reason_code = 'lower_dynamic_range') \
                             OR (?5 AND d.reason_code = 'corrupt')) \
                        AND EXISTS ( \
                          SELECT 1 FROM acquire_held_files f \
                          WHERE f.source_task_id IS NOT NULL \
                            AND f.source_task_id = t.id \
                            AND f.state = 'discarded') \
                        AND NOT EXISTS ( \
                          SELECT 1 FROM acquire_held_files f \
                          WHERE f.source_task_id IS NOT NULL \
                            AND f.source_task_id = t.id \
                            AND f.state = 'held')))";
    /// Soulseek copies a landing turned down as the wrong album for album
    /// `?1` (any case), each as the handle of the attempt that fetched it.
    pub(super) ALBUM_WRONG_ALBUM_COPIES = "SELECT DISTINCT a.handle_json \
             FROM download_tasks t \
             JOIN download_import_decisions d ON d.task_id = t.id \
             JOIN download_attempts a ON a.id = d.attempt_id \
             WHERE t.release_group_mbid != '' AND lower(t.release_group_mbid) = lower(?1) \
               AND d.outcome = 'rejected' AND d.reason_code = 'wrong_album' \
               AND a.source = 'soulseek' AND a.handle_json != ''";
    /// Soulseek copies the landings of task `?1` held as a weak match, each
    /// as the handle of the attempt that fetched it.
    pub(super) TASK_WEAK_MATCH_COPIES = "SELECT DISTINCT a.handle_json \
             FROM download_import_decisions d \
             JOIN download_attempts a ON a.id = d.attempt_id \
             WHERE d.task_id = ?1 AND d.outcome = 'held' AND d.reason_code = 'weak_match' \
               AND a.source = 'soulseek' AND a.handle_json != ''";
    /// Stored handles of Soulseek attempts whose cleanup is paid, whose
    /// files went (`disposition` discard), that reached that state at or
    /// before `?3` (milliseconds) and whose landing read files and decided
    /// on them (an import decision), that the leftover sweep has not checked
    /// through yet (no `leftovers_checked` in the handle), in row order
    /// after row `?1`, at most `?2`. An attempt cleaned up with no decision
    /// (one that never started, `never_started`) left nothing of its own to
    /// sweep. The age keeps the sweep from looking at a copy the download
    /// itself only just made.
    pub(super) SLSKD_SETTLED_HANDLES = "SELECT rowid, handle_json FROM download_attempts \
             WHERE source = 'soulseek' AND state = 'complete' AND disposition = 'discard' \
               AND handle_json != '' AND rowid > ?1 \
               AND COALESCE(completed_at, updated_at) <= ?3 \
               AND instr(handle_json, '\"leftovers_checked\"') = 0 \
               AND EXISTS (SELECT 1 FROM download_import_decisions d \
                           WHERE d.attempt_id = download_attempts.id) \
             ORDER BY rowid LIMIT ?2";
    /// Mark the finished Soulseek attempt at row `?1` as checked by the
    /// leftover sweep: one key in its stored handle, every other key
    /// untouched. The revision and the update time stay: the mark moves no
    /// state.
    pub(super) MARK_LEFTOVERS_CHECKED = "UPDATE download_attempts \
             SET handle_json = json_set(handle_json, '$.leftovers_checked', json('true')) \
             WHERE rowid = ?1 AND source = 'soulseek' \
               AND state = 'complete' AND disposition = 'discard' \
               AND CASE WHEN json_valid(handle_json) THEN json_type(handle_json) END = 'object'";
    /// One attempt `SLSKD_SETTLED_HANDLES` reads.
    pub(super) row SettledHandleRow for [SLSKD_SETTLED_HANDLES] {
        rowid: i64,
        handle_json: String,
    }
    /// Stored handles and materialized paths of every other Soulseek attempt:
    /// one still fetching, cleaning up or holding files, whose files an
    /// attempt of the same name or resolved path may be about to read or
    /// remove. A paid attempt (`complete`) has none left.
    pub(super) SLSKD_CLAIMING_HANDLES = "SELECT handle_json, materialized_paths_json \
             FROM download_attempts \
             WHERE source = 'soulseek' AND handle_json != '' \
               AND state IN ('acquiring', 'in_use', 'cleanup_pending', \
                             'workspace_removed', 'preserved', 'needs_attention')";
    /// One attempt `SLSKD_CLAIMING_HANDLES` reads.
    pub(super) row ClaimingHandleRow for [SLSKD_CLAIMING_HANDLES] {
        handle_json: String,
        materialized_paths_json: String,
    }
    /// One copy `ALBUM_REJECTED_COPIES` reads.
    pub(super) row RejectedCopyRow for [ALBUM_REJECTED_COPIES] {
        handle_json: String,
        reason_code: String,
        detail: String,
    }
    /// Any live task, album or track, in release group `?1` (lowercase).
    pub(super) LIVE_IN_GROUP = "SELECT id FROM download_tasks \
             WHERE release_group_mbid != '' AND lower(release_group_mbid) = ?1 \
             AND status IN ('queued', 'downloading', 'processing') LIMIT 1";
    /// Stamp the optional detail columns; NULL keeps a column.
    pub(super) SET_TASK_DETAILS = "UPDATE download_tasks \
             SET release_mbid = COALESCE(?1, release_mbid), \
                 artist_mbid = COALESCE(?2, artist_mbid), \
                 year = COALESCE(?3, year), \
                 track_title = COALESCE(?4, track_title), \
                 updated_at = ?5 \
             WHERE id = ?6";
    /// The album a single-track task resolved to. The year is the album's,
    /// so an undated album clears the year the request carried.
    pub(super) SET_TRACK_ALBUM = "UPDATE download_tasks \
             SET release_group_mbid = ?1, release_mbid = ?2, album_title = ?3, \
                 release_track_mbid = ?4, track_number = ?5, disc_number = ?6, \
                 track_count = ?7, track_duration_seconds = COALESCE(?8, track_duration_seconds), \
                 year = ?9, updated_at = ?10 \
             WHERE id = ?11 AND download_type = 'track'";
    /// The optional detail columns of one task (`?1`).
    pub(super) TASK_DETAILS = "SELECT release_mbid, artist_mbid, year, track_title \
             FROM download_tasks WHERE id = ?1";
    /// One task's stored plan (`?1`).
    pub(super) TASK_PLAN = "SELECT plan_json FROM download_tasks WHERE id = ?1";
    /// Replace one task's plan.
    pub(super) SET_TASK_PLAN = "UPDATE download_tasks SET plan_json = ?1, updated_at = ?2 \
             WHERE id = ?3";
    /// Every live task, bounded by open queue work through the status index.
    pub(super) ACTIVE_TASKS_OVERLAY = "SELECT t.id, t.download_type, t.status, \
             t.release_group_mbid, t.recording_mbid, t.plan_json, t.search_job_id, \
             t.candidate_index, t.updated_at \
             FROM download_tasks t INDEXED BY idx_download_tasks_status \
             WHERE t.status IN ('queued', 'downloading', 'processing')";
    /// One live task `ACTIVE_TASKS_OVERLAY` reads.
    pub(super) row ActiveTaskOverlayRow for [ACTIVE_TASKS_OVERLAY] {
        id: String,
        download_type: String,
        status: String,
        release_group_mbid: String,
        recording_mbid: Option<String>,
        plan_json: String,
        search_job_id: Option<String>,
        candidate_index: Option<i64>,
        updated_at: i64,
    }
    /// Bump the admins' activity revision after a plan-only narrowing so
    /// `downloads.changed` reaches open tabs.
    pub(super) BUMP_DOWNLOAD_ACTIVITY_GLOBAL_REVISION = "UPDATE download_activity_global_revision \
             SET revision = revision + 1 \
             WHERE singleton = 1";
    /// Tasks in any of the given statuses.
    family TASKS_IN = tasks_in;
    /// Every attempt of the tasks in any of the given statuses.
    family ATTEMPTS_OF_TASKS_IN = attempts_of_tasks_in;
    /// Move a live task to a status. Terminal rows never move: the guard is
    /// in the WHERE clause so a concurrent settle cannot slip in between.
    /// Moving to `downloading` or `completed` with no explicit outcome clears
    /// stale prior-attempt errors; `completed` finalizes 100% progress and
    /// byte/file counts; terminal and processing transitions clear remote
    /// queue flags.
    pub(super) TRANSITION_TASK = "UPDATE download_tasks \
             SET status = ?1, \
                 error_message = CASE \
                   WHEN ?2 IS NOT NULL THEN ?2 \
                   WHEN ?1 IN ('downloading', 'completed') THEN NULL \
                   ELSE error_message \
                 END, \
                 outcome_code = CASE \
                   WHEN ?2 IS NOT NULL THEN ?6 \
                   WHEN ?1 IN ('downloading', 'completed') THEN NULL \
                   ELSE outcome_code \
                 END, \
                 progress_percent = CASE WHEN ?1 = 'completed' THEN 100 ELSE progress_percent END, \
                 downloaded_bytes = CASE \
                   WHEN ?1 = 'completed' THEN COALESCE(total_size_bytes, downloaded_bytes) \
                   ELSE downloaded_bytes \
                 END, \
                 files_failed = CASE WHEN ?1 = 'completed' THEN 0 ELSE files_failed END, \
                 remote_queued = CASE \
                   WHEN ?1 IN ('completed', 'partial', 'failed', 'cancelled', 'processing') THEN 0 \
                   ELSE remote_queued \
                 END, \
                 queue_position_start = CASE \
                   WHEN ?1 IN ('completed', 'partial', 'failed', 'cancelled', 'processing') THEN NULL \
                   ELSE queue_position_start \
                 END, \
                 queue_position_end = CASE \
                   WHEN ?1 IN ('completed', 'partial', 'failed', 'cancelled', 'processing') THEN NULL \
                   ELSE queue_position_end \
                 END, \
                 last_polled_at = ?3, \
                 completed_at = CASE WHEN ?4 THEN ?3 ELSE completed_at END, \
                 updated_at = ?3 \
             WHERE id = ?5 AND status NOT IN ('completed', 'partial', 'failed', 'cancelled')";
    /// Zero a live task's progress and remote-queue counters on failover or
    /// fresh enqueue so stale numbers never bleed across attempts.
    pub(super) RESET_TASK_PROGRESS = "UPDATE download_tasks \
             SET downloaded_bytes = 0, total_size_bytes = NULL, progress_percent = 0, \
                 files_total = 0, files_completed = 0, files_failed = 0, \
                 queue_position_start = NULL, queue_position_end = NULL, remote_queued = 0, \
                 updated_at = ?1 \
             WHERE id = ?2 AND status NOT IN ('completed', 'partial', 'failed', 'cancelled')";
    /// A settled task's (`?1`) counts from its landings, not its last poll:
    /// the files imported, out of those plus what the newest import found
    /// still missing. Left alone when nothing was imported.
    pub(super) SETTLE_FILE_COUNTS = "UPDATE download_tasks SET \
                 files_completed = (SELECT SUM(files_imported) \
                     FROM download_import_decisions WHERE task_id = ?1), \
                 files_total = (SELECT SUM(files_imported) \
                     FROM download_import_decisions WHERE task_id = ?1) \
                   + COALESCE((SELECT json_array_length(missing_positions) \
                     FROM download_import_decisions WHERE task_id = ?1 \
                       AND outcome IN ('imported', 'partial') \
                     ORDER BY decided_at DESC, id DESC LIMIT 1), 0) \
             WHERE id = ?1 AND (SELECT SUM(files_imported) \
                     FROM download_import_decisions WHERE task_id = ?1) > 0";
    /// Record a poll without a status change.
    pub(super) TOUCH_POLL = "UPDATE download_tasks SET last_polled_at = ?1, updated_at = ?1 \
             WHERE id = ?2";
    /// Link a task to a picked candidate, saying whether a person picked it.
    pub(super) LINK_CANDIDATE = "UPDATE download_tasks SET source = ?1, source_username = ?2, \
             search_job_id = ?3, candidate_index = ?4, updated_at = ?5, \
             picked_by_person = ?7 WHERE id = ?6";
    /// Name the source a task's newest attempt (`?1`) is on and that
    /// attempt's Soulseek peer (`?2`, NULL on any other source).
    pub(super) SET_TASK_SOURCE = "UPDATE download_tasks \
             SET source = ?1, source_username = ?2, updated_at = ?3 WHERE id = ?4";
    /// Reimport guard: a failed or partial task with an attempt whose handle
    /// still names its files and whose cleanup has not run.
    /// The request history's `reimportable` filter repeats this test.
    pub(super) REIMPORTABLE = "SELECT EXISTS (SELECT 1 FROM download_tasks t \
             WHERE t.id = ?1 AND t.status IN ('failed', 'partial') \
               AND EXISTS (SELECT 1 FROM download_attempts a WHERE a.task_id = t.id \
                 AND a.handle_json != '' \
                 AND a.state IN ('preserved', 'cleanup_pending')))";
    /// Take a reimport's attempt (`?2`) back from cleanup: kept files
    /// stay kept while the reimport reads them. Nothing when cleanup holds
    /// its lease or moved it on.
    pub(super) CLAIM_REIMPORT = "UPDATE download_attempts \
             SET state = 'preserved', disposition = 'preserve', \
                 lease_owner = NULL, lease_expires_at = NULL, \
                 updated_at = ?1, row_revision = row_revision + 1 \
             WHERE id = ?2 \
               AND state IN ('preserved', 'cleanup_pending') \
               AND (lease_owner IS NULL OR lease_expires_at IS NULL \
                    OR lease_expires_at <= ?1)";
    /// Hand kept files to cleanup: those of a cancelled or removed task,
    /// and those kept since before `?2` whose task is not running. Each
    /// moved attempt as (id, task id).
    pub(super) RELEASE_KEPT = "UPDATE download_attempts \
             SET state = 'cleanup_pending', disposition = 'discard', \
                 lease_owner = NULL, lease_expires_at = NULL, next_retry_at = ?1, \
                 updated_at = ?1, row_revision = row_revision + 1 \
             WHERE state = 'preserved' \
               AND (NOT EXISTS (SELECT 1 FROM download_tasks t \
                      WHERE t.id = download_attempts.task_id AND t.status != 'cancelled') \
                    OR (COALESCE(completed_at, updated_at) < ?2 \
                        AND NOT EXISTS (SELECT 1 FROM download_tasks t \
                          WHERE t.id = download_attempts.task_id \
                            AND t.status IN ('queued', 'downloading', 'processing')))) \
             RETURNING id, task_id";
    /// Hand one task's (`?2`) kept files to cleanup.
    pub(super) RELEASE_TASK_KEPT = "UPDATE download_attempts \
             SET state = 'cleanup_pending', disposition = 'discard', \
                 lease_owner = NULL, lease_expires_at = NULL, next_retry_at = ?1, \
                 updated_at = ?1, row_revision = row_revision + 1 \
             WHERE task_id = ?2 AND state = 'preserved'";
    /// A failed or partial task back to processing for a reimport.
    pub(super) BEGIN_REIMPORT = "UPDATE download_tasks SET status = 'processing', \
             error_message = NULL, outcome_code = NULL, completed_at = NULL, last_polled_at = ?1, \
             cleared_at = NULL, updated_at = ?1 WHERE id = ?2 AND status IN ('failed', 'partial')";
    /// A failed or partial task back to processing for an automatic retry
    /// reimport, advancing `retry_count` so auto-reimports stay bounded by
    /// the retry ceiling.
    pub(super) BEGIN_AUTO_REIMPORT = "UPDATE download_tasks SET status = 'processing', \
             retry_count = retry_count + 1, \
             error_message = NULL, outcome_code = NULL, completed_at = NULL, \
             last_polled_at = ?1, cleared_at = NULL, updated_at = ?1 \
             WHERE id = ?2 AND status IN ('failed', 'partial')";
    /// Claim an idempotency key; nothing when it is taken.
    pub(super) CLAIM_KEY = "INSERT OR IGNORE INTO download_idempotency_keys \
             (key, task_id, operation, created_at) VALUES (?1, ?2, ?3, ?4)";
    /// The task behind a claimed key (`?1`).
    pub(super) TASK_FOR_KEY = "SELECT task_id FROM download_idempotency_keys WHERE key = ?1";
    /// Release a key whose task was never written.
    pub(super) RELEASE_KEY = "DELETE FROM download_idempotency_keys WHERE key = ?1";
    /// A new attempt-journal row.
    pub(super) INSERT_ATTEMPT = "INSERT INTO download_attempts \
             (id, task_id, source, candidate_index, job_name, handle_json, \
              state, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)";
    /// Every attempt column, for `AttemptRow::from_row`.
    pub(super) fragment ATTEMPT_ROW = "SELECT * FROM download_attempts";
    /// One attempt by id (`?1`).
    pub(super) ATTEMPT_BY_ID = ATTEMPT_ROW + " WHERE id = ?1";
    /// One attempt's stored client handle (`?1`).
    pub(super) ATTEMPT_HANDLE = "SELECT handle_json FROM download_attempts WHERE id = ?1";
    /// A task's attempts (`?1`), oldest first.
    pub(super) ATTEMPTS_FOR_TASK = ATTEMPT_ROW + " WHERE task_id = ?1 \
             ORDER BY candidate_index, created_at";
    /// Stored handles of a task's (`?1`) attempts on one source (`?2`).
    pub(super) SOURCE_HANDLES = "SELECT handle_json FROM download_attempts \
             WHERE task_id = ?1 AND source = ?2 AND handle_json != ''";
    /// Stored handles and materialized paths of active or preserved Soulseek
    /// attempts other than job name `?1` (an empty `?1` matches none to
    /// exclude, protecting legacy empty-job handles from deleting each other's
    /// files). Pinned to `idx_download_attempts_cleanup` (plus unary `+source`)
    /// so SQLite uses the cleanup index both with and without `sqlite_stat1`
    /// even when historical `complete` rows dominate the table.
    pub(super) ACTIVE_SLSKD_HANDLES = "SELECT handle_json, materialized_paths_json \
             FROM download_attempts \
             INDEXED BY idx_download_attempts_cleanup \
             WHERE +source = 'soulseek' \
               AND state IN ('acquiring', 'in_use', 'preserved') \
               AND handle_json != '' \
               AND (?1 = '' OR job_name != ?1)";
    /// One attempt `ACTIVE_SLSKD_HANDLES` reads.
    pub(super) row ActiveSlskdHandle for [ACTIVE_SLSKD_HANDLES] {
        handle_json: String,
        materialized_paths_json: String,
    }
    /// Stored handles of active or preserved Soulseek attempts other than
    /// attempt id `?1`. Pinned to `idx_download_attempts_cleanup` (plus unary
    /// `+source`) so SQLite uses the cleanup index both with and without
    /// `sqlite_stat1`.
    pub(super) ACTIVE_SLSKD_HANDLES_EXCEPT_ATTEMPT = "SELECT handle_json FROM download_attempts \
             INDEXED BY idx_download_attempts_cleanup \
             WHERE +source = 'soulseek' \
               AND state IN ('acquiring', 'in_use', 'preserved') \
               AND handle_json != '' \
               AND id != ?1";
    /// Every attempt on one source (`?1`) whose job name is at least `?2`
    /// and below `?3`, read as a range on `idx_download_attempts_job`: the
    /// attempts on one client item, whatever bitrate each asked for, each
    /// with its task's status (NULL once the task row is gone).
    pub(super) ITEM_ATTEMPTS = "SELECT a.job_name AS job_name, a.state AS state, \
             a.task_id AS task_id, t.status AS task_status \
             FROM download_attempts a LEFT JOIN download_tasks t ON t.id = a.task_id \
             WHERE a.source = ?1 AND a.job_name >= ?2 AND a.job_name < ?3";
    /// One attempt `ITEM_ATTEMPTS` reads.
    pub(super) row ItemAttemptRow for [ITEM_ATTEMPTS] {
        job_name: String,
        state: String,
        task_id: String,
        task_status: Option<String>,
    }
    /// The landed paths stored on the attempt with source `?1` and job
    /// name `?2`, as a JSON list. One row per job name, here and below: a
    /// job name `<uuid>:<task_id>:<index>` is unique per attempt.
    pub(super) STORED_PATHS = "SELECT materialized_paths_json FROM download_attempts \
             WHERE source = ?1 AND job_name = ?2 LIMIT 1";
    /// Store landed paths (`?3`) on the attempt with source `?1` and job
    /// name `?2`. The revision stays: the paths move no state, so a worker
    /// holding the row's revision still moves it.
    pub(super) SET_STORED_PATHS = "UPDATE download_attempts \
             SET materialized_paths_json = ?3, updated_at = ?4 \
             WHERE source = ?1 AND job_name = ?2";
    /// Store the stamps (`?3`, a JSON object of path to identity) of the
    /// files on the attempt with source `?1` and job name `?2`.
    pub(super) SET_STORED_STAMPS = "UPDATE download_attempts \
             SET materialized_fingerprints_json = ?3, updated_at = ?4 \
             WHERE source = ?1 AND job_name = ?2";
    /// One Deezer attempt's state, disposition, error code, landed paths and
    /// their stamps, by job name `?1`.
    pub(super) DEEZER_OWN_FILES = "SELECT state, disposition, error_code, \
             materialized_paths_json AS paths_json, \
             materialized_fingerprints_json AS stamps_json \
             FROM download_attempts WHERE source = 'deezer' AND job_name = ?1 LIMIT 1";
    /// One attempt `DEEZER_OWN_FILES` reads.
    pub(super) row DeezerOwnFilesRow for [DEEZER_OWN_FILES] {
        state: String,
        disposition: String,
        error_code: Option<String>,
        paths_json: String,
        stamps_json: String,
    }
    /// The landed paths of every other Deezer attempt (job name not `?1`)
    /// that still needs its files: live, kept or waiting on an operator,
    /// or owed cleanup while its task is landing. Read by state on
    /// `idx_download_attempts_cleanup`: the unary `+` keeps SQLite off the
    /// source index, a range over every Deezer attempt ever made.
    pub(super) DEEZER_KEPT_FILES = "SELECT a.materialized_paths_json \
             FROM download_attempts a LEFT JOIN download_tasks t ON t.id = a.task_id \
             WHERE a.state IN ('acquiring', 'in_use', 'preserved', 'needs_attention', \
                               'cleanup_pending') \
               AND +a.source = 'deezer' AND a.job_name != ?1 \
               AND a.materialized_paths_json != '[]' \
               AND (a.state != 'cleanup_pending' OR t.status = 'processing')";
    /// Point a live attempt (`?4`) at a new client job (`?1`, its handle
    /// `?2`) behind its revision (`?5`), which bumps.
    pub(super) REWRITE_HANDLE = "UPDATE download_attempts \
             SET job_name = ?1, handle_json = ?2, updated_at = ?3, \
                 row_revision = row_revision + 1 \
             WHERE id = ?4 AND row_revision = ?5 AND state IN ('acquiring', 'in_use')";
    /// Move an attempt behind its revision; every move bumps the revision.
    pub(super) TRANSITION_ATTEMPT = "UPDATE download_attempts \
             SET state = ?1, \
                 disposition = COALESCE(?2, disposition), \
                 error_code = ?3, \
                 lease_owner = CASE WHEN ?4 THEN NULL ELSE lease_owner END, \
                 lease_expires_at = CASE WHEN ?4 THEN NULL ELSE lease_expires_at END, \
                 completed_at = CASE WHEN ?1 IN ('complete', 'preserved', 'needs_attention') \
                                     THEN ?5 ELSE completed_at END, \
                 updated_at = ?5, row_revision = row_revision + 1 \
             WHERE id = ?6 AND row_revision = ?7";
    /// Cheap read-only check of whether the download worker has any active
    /// task, due cleanup, future cleanup retry, or active cleanup warning.
    pub(super) HAS_ACTIVE_OR_DUE_CLEANUP = "SELECT \
             EXISTS (SELECT 1 FROM download_tasks \
                     WHERE status IN ('queued', 'downloading', 'processing')) AS has_active, \
             EXISTS (SELECT 1 FROM download_attempts \
                     WHERE state IN ('cleanup_pending', 'workspace_removed', 'needs_attention') \
                       AND next_retry_at <= ?1 \
                       AND (lease_owner IS NULL OR lease_expires_at IS NULL \
                            OR lease_expires_at <= ?1)) AS has_due_cleanup, \
             (SELECT MIN(next_retry_at) FROM download_attempts \
              WHERE state IN ('cleanup_pending', 'workspace_removed', 'needs_attention') \
                AND next_retry_at > ?1) AS next_cleanup_at, \
             EXISTS (SELECT 1 FROM download_attempts \
                     WHERE state = 'needs_attention' \
                        OR (state IN ('cleanup_pending', 'workspace_removed') \
                            AND cleanup_failures >= 3)) AS has_cleanup_warning";
    /// Row read by [`HAS_ACTIVE_OR_DUE_CLEANUP`].
    pub(super) row PendingWorkRow for [HAS_ACTIVE_OR_DUE_CLEANUP] {
        has_active: bool,
        has_due_cleanup: bool,
        next_cleanup_at: Option<i64>,
        has_cleanup_warning: bool,
    }
    /// Lease due cleanup attempts to one worker (`?1`) until `?2` and return
    /// the claimed rows.
    pub(super) CLAIM_CLEANUP = "UPDATE download_attempts \
             SET lease_owner = ?1, lease_expires_at = ?2, updated_at = ?3, \
                 row_revision = row_revision + 1 \
             WHERE id IN ( \
               SELECT id FROM download_attempts \
               WHERE state IN ('cleanup_pending', 'workspace_removed', 'needs_attention') \
                 AND next_retry_at <= ?3 \
                 AND (lease_owner IS NULL OR lease_expires_at IS NULL \
                      OR lease_expires_at <= ?3) \
               ORDER BY next_retry_at, created_at, id LIMIT ?4) \
             RETURNING *";
    /// Defer a cleanup behind its revision, preserving `'never_started'` so
    /// a transient cleanup deferral never turns a non-destructive abort into
    /// a destructive file discard.
    pub(super) RECORD_CLEANUP_FAILURE = "UPDATE download_attempts \
             SET cleanup_failures = cleanup_failures + 1, \
                 error_code = CASE WHEN error_code = 'never_started' THEN error_code ELSE ?1 END, \
                 next_retry_at = ?2, lease_owner = NULL, lease_expires_at = NULL, \
                 updated_at = ?3, row_revision = row_revision + 1 \
             WHERE id = ?4 AND row_revision = ?5";
    /// Postpone a cleanup behind its revision without bumping `cleanup_failures`
    /// (used when another active or preserved Soulseek sibling shares the folder).
    pub(super) POSTPONE_CLEANUP = "UPDATE download_attempts \
             SET next_retry_at = ?1, lease_owner = NULL, lease_expires_at = NULL, \
                 updated_at = ?2, row_revision = row_revision + 1 \
             WHERE id = ?3 AND row_revision = ?4";
    /// Tasks whose files cleanup could not remove.
    pub(super) CLEANUP_WARNING_COUNT = "SELECT COUNT(DISTINCT task_id) FROM download_attempts \
             WHERE state = 'needs_attention' \
                OR (state IN ('cleanup_pending', 'workspace_removed') \
                    AND cleanup_failures >= 3)";
    /// Live cleanup debt for one client job; kept files count.
    pub(super) CLEANUP_DEBT = "SELECT COUNT(*) FROM download_attempts \
             WHERE source = ?1 AND task_id = ?2 AND job_name = ?3 \
               AND state != 'complete'";
    /// Whether a request still waiting on task `?1` follows it: a
    /// person's request can join an upgrade already fetching its album.
    pub(super) TASK_SERVES_REQUEST = "SELECT EXISTS (SELECT 1 FROM request_history \
             WHERE download_task_id = ?1 AND status IN ('pending', 'queued', 'downloading'))";
    /// Cancel a live task.
    pub(super) CANCEL_TASK = "UPDATE download_tasks \
             SET status = 'cancelled', last_polled_at = ?1, completed_at = ?1, \
                 cancelled_at = ?1, updated_at = ?1 \
             WHERE id = ?2 AND status NOT IN ('completed', 'partial', 'failed', 'cancelled')";
    /// Hand a cancelled task's live attempts to cleanup.
    pub(super) CANCEL_ATTEMPTS = "UPDATE download_attempts \
             SET state = 'cleanup_pending', disposition = 'discard', \
                 lease_owner = NULL, lease_expires_at = NULL, next_retry_at = ?1, \
                 updated_at = ?1, row_revision = row_revision + 1 \
             WHERE task_id = ?2 AND state IN ('acquiring', 'in_use')";
    /// Drop quarantine rows older than the cutoff.
    pub(super) PRUNE_QUARANTINE = "DELETE FROM download_quarantine WHERE quarantined_at < ?1";
    /// Blocklist one release; nothing when it already is.
    pub(super) INSERT_QUARANTINE = "INSERT OR IGNORE INTO download_quarantine \
             (source, identity, release_group_mbid, reason, quarantined_at, reason_code, detail) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";
    /// Live quarantine pairs at or after a cutoff.
    pub(super) QUARANTINE_SET = "SELECT source, identity FROM download_quarantine \
             WHERE quarantined_at >= ?1";
    /// Stable group key for a quarantine row:
    /// - Non-Soulseek sources write one row per release and never group.
    /// - Soulseek rows without a non-blank user before `/` or 0x1F stay ungrouped.
    /// - Soulseek with a release group groups by `(release_group_mbid, trimmed user)`.
    /// - Soulseek without a release group (`NULL` or `''`) groups by `(trimmed user, folder)`.
    pub(super) fragment QUARANTINE_GROUP_KEY_EXPR = "CASE \
             WHEN source != 'soulseek' THEN 'row:' || id \
             WHEN instr(replace(replace(identity, '\\', '/'), char(31), '/'), '/') <= 1 \
               OR trim(substr( \
                    replace(replace(identity, '\\', '/'), char(31), '/'), 1, \
                    instr(replace(replace(identity, '\\', '/'), char(31), '/'), '/') - 1)) = '' \
             THEN 'row:' || id \
             WHEN COALESCE(release_group_mbid, '') != '' THEN \
               'slsk:rg:' || release_group_mbid || char(31) || \
               lower(trim(substr( \
                 replace(replace(identity, '\\', '/'), char(31), '/'), 1, \
                 instr(replace(replace(identity, '\\', '/'), char(31), '/'), '/') - 1))) \
             ELSE \
               'slsk:dir:' || \
               lower(trim(substr( \
                 replace(replace(identity, '\\', '/'), char(31), '/'), 1, \
                 instr(replace(replace(identity, '\\', '/'), char(31), '/'), '/') - 1))) || \
               char(31) || \
               lower(rtrim( \
                 substr( \
                   replace(replace(identity, '\\', '/'), char(31), '/'), \
                   instr(replace(replace(identity, '\\', '/'), char(31), '/'), '/') + 1), \
                 replace( \
                   substr( \
                     replace(replace(identity, '\\', '/'), char(31), '/'), \
                     instr(replace(replace(identity, '\\', '/'), char(31), '/'), '/') + 1), \
                   '/', ''))) \
           END";
    /// One page of live quarantine groups at or after `?1`, newest first,
    /// before keyset cursor (`?2` quarantined_at ms, `?3` id), at most `?4`
    /// groups. Computes the group key once per live row, carries only
    /// `(id, quarantined_at, group_key)` through the grouping and total count,
    /// then joins `download_quarantine` back by primary key and the newest
    /// `download_tasks` row of the release group for album and artist names.
    pub(super) QUARANTINE_PAGE = "WITH live AS ( \
               SELECT id, quarantined_at, (" + QUARANTINE_GROUP_KEY_EXPR + ") AS group_key \
               FROM download_quarantine \
               WHERE quarantined_at >= ?1 \
             ), \
             ranked AS ( \
               SELECT id, quarantined_at, \
                      COUNT(*) OVER (PARTITION BY group_key) AS file_count, \
                      ROW_NUMBER() OVER ( \
                        PARTITION BY group_key ORDER BY quarantined_at DESC, id DESC \
                      ) AS rn \
               FROM live \
             ), \
             heads AS ( \
               SELECT id, quarantined_at, file_count, \
                      COUNT(*) OVER () AS total_groups \
               FROM ranked \
               WHERE rn = 1 \
             ), \
             page AS ( \
               SELECT id, quarantined_at, file_count, total_groups \
               FROM heads \
               WHERE quarantined_at < ?2 OR (quarantined_at = ?2 AND id < ?3) \
               ORDER BY quarantined_at DESC, id DESC \
               LIMIT ?4 \
             ) \
             SELECT q.id AS id, q.source AS source, q.identity AS identity, \
                    q.release_group_mbid AS release_group_mbid, \
                    q.reason AS reason, q.reason_code AS reason_code, \
                    q.detail AS detail, q.quarantined_at AS quarantined_at, \
                    p.file_count AS file_count, p.total_groups AS total_groups, \
                    t.album_title AS album_title, t.artist_name AS artist_name \
             FROM page p \
             JOIN download_quarantine q ON q.id = p.id \
             LEFT JOIN download_tasks t ON t.id = ( \
               SELECT dt.id FROM download_tasks dt \
               WHERE q.release_group_mbid IS NOT NULL \
                 AND q.release_group_mbid != '' \
                 AND dt.release_group_mbid = q.release_group_mbid \
               ORDER BY dt.created_at DESC, dt.rowid DESC \
               LIMIT 1 \
             ) \
             ORDER BY p.quarantined_at DESC, p.id DESC";
    /// One grouped quarantine row `QUARANTINE_PAGE` reads.
    pub(super) row QuarantinePageRow for [QUARANTINE_PAGE] {
        id: i64,
        source: String,
        identity: String,
        release_group_mbid: Option<String>,
        reason: String,
        reason_code: Option<String>,
        detail: Option<String>,
        quarantined_at: i64,
        file_count: i64,
        total_groups: i64,
        album_title: Option<String>,
        artist_name: Option<String>,
    }
    /// Total live quarantine groups at or after `?1`, used only when a
    /// cursor-filtered page returns no rows.
    pub(super) QUARANTINE_GROUP_COUNT = "SELECT COUNT(DISTINCT (" + QUARANTINE_GROUP_KEY_EXPR + ")) \
             FROM download_quarantine \
             WHERE quarantined_at >= ?1";
    /// Clear an album's (`?1`) blocklist.
    pub(super) DELETE_QUARANTINE_FOR_ALBUM = "DELETE FROM download_quarantine \
             WHERE release_group_mbid = ?1";
    /// The album's (`?1`) sources blocklisted as another edition, which a
    /// song may now be taken from, or for a quality outside the range,
    /// which a person may have widened since.
    pub(super) DELETE_REFUSALS_FOR_ALBUM = "DELETE FROM download_quarantine \
             WHERE lower(release_group_mbid) = lower(?1) \
               AND reason_code IN ('not_pinned_edition', 'quality_rejected')";
    /// Retryable tasks: failed or partial, under the retry ceiling (`?1`),
    /// not hidden by Clear, with no newer task, hidden or not, for the same
    /// ask. `RETRY_ANCHOR` picks one task by the same rule.
    pub(super) RETRYABLE = TASK_ROW + " t INDEXED BY idx_download_tasks_unsettled_shown \
             WHERE t.status IN ('failed', 'partial') \
               AND t.origin != 'upgrade' AND t.cleared_at IS NULL \
               AND t.retry_count < ?1 \
               AND NOT EXISTS ( \
                 SELECT 1 FROM download_tasks n \
                 WHERE n.user_id = t.user_id \
                   AND n.download_type = t.download_type \
                   AND (t.download_type = 'track' \
                        OR n.release_group_mbid = t.release_group_mbid) \
                   AND COALESCE(n.recording_mbid, '') = COALESCE(t.recording_mbid, '') \
                   AND n.origin != 'upgrade' \
                   AND (n.created_at > t.created_at \
                        OR (n.created_at = t.created_at AND n.rowid > t.rowid))) \
             ORDER BY t.completed_at ASC NULLS LAST";
    /// Failed album tasks the retry pass never looks at again: past the retry
    /// ceiling (`?1`), stopped after one retry by the unavailable-source or
    /// wanted-origin cap, or with a newer task for the same ask.
    pub(super) SETTLEABLE = TASK_ROW + " t \
             WHERE t.status = 'failed' \
               AND t.download_type = 'album' \
               AND t.origin != 'upgrade' \
               AND (t.retry_count >= ?1 \
                    OR (t.retry_count >= 1 \
                        AND (t.origin = 'wanted' \
                             OR t.outcome_code IN ('no_source', 'nothing_allowed', 'track_not_found', 'album_releases_exhausted'))) \
                    OR EXISTS ( \
                      SELECT 1 FROM download_tasks n \
                      WHERE n.user_id = t.user_id \
                        AND n.download_type = t.download_type \
                        AND n.release_group_mbid = t.release_group_mbid \
                        AND COALESCE(n.recording_mbid, '') = COALESCE(t.recording_mbid, '') \
                        AND n.origin != 'upgrade' \
                        AND (n.created_at > t.created_at \
                             OR (n.created_at = t.created_at AND n.rowid > t.rowid)))) \
             ORDER BY t.completed_at ASC NULLS LAST";
    /// The retry anchor of one task (`?1`) while it is not hidden by Clear
    /// and is still the newest task, hidden or not, for its ask: the rule
    /// `RETRYABLE` lists by.
    pub(super) RETRY_ANCHOR = "SELECT t.status, t.retry_count, t.completed_at, t.updated_at, \
             t.outcome_code, t.origin \
             FROM download_tasks t WHERE t.id = ?1 AND t.origin != 'upgrade' \
             AND t.cleared_at IS NULL \
             AND NOT EXISTS (SELECT 1 FROM download_tasks n \
               WHERE n.user_id = t.user_id AND n.download_type = t.download_type \
                 AND (t.download_type = 'track' \
                      OR n.release_group_mbid = t.release_group_mbid) \
                 AND COALESCE(n.recording_mbid, '') = COALESCE(t.recording_mbid, '') \
                 AND n.origin != 'upgrade' \
                 AND (n.created_at > t.created_at \
                      OR (n.created_at = t.created_at AND n.rowid > t.rowid)))";
    /// The newest task one owner (`?1`) started for an album or recording
    /// (`?2` kind, `?3` key) at or after `?4`.
    pub(super) TASK_SINCE = "SELECT id FROM download_tasks WHERE user_id = ?1 \
             AND ((?2 = 'track' AND recording_mbid = ?3) \
                  OR (?2 != 'track' AND download_type = 'album' \
                      AND release_group_mbid = ?3)) \
             AND created_at >= ?4 ORDER BY created_at DESC, rowid DESC LIMIT 1";
    /// A viewer's (`?1`, NULL for all) tasks, filtered by status (`?2`) and
    /// album (`?3`), one page (`?4` rows from `?5`), active work ahead of
    /// failed/partial and settled history, then newest first, carrying the
    /// total matching count on each row and leaving out tasks Clear hid.
    pub(super) QUEUE_PAGE = "SELECT *, COUNT(*) OVER () AS total_count FROM download_tasks \
             WHERE (?1 IS NULL OR user_id = ?1) \
             AND (?2 IS NULL OR status = ?2) AND (?3 IS NULL OR release_group_mbid = ?3) \
             AND cleared_at IS NULL \
             ORDER BY \
               CASE \
                 WHEN status IN ('downloading', 'processing') THEN 0 \
                 WHEN status = 'queued' AND search_job_id IS NOT NULL AND candidate_index IS NULL THEN 1 \
                 WHEN status = 'queued' THEN 2 \
                 WHEN status IN ('failed', 'partial') AND origin != 'upgrade' THEN 3 \
                 ELSE 4 \
               END, \
               created_at DESC, \
               rowid DESC \
             LIMIT ?4 OFFSET ?5";
    /// Total count of visible tasks matching a queue page's filters (`?1`
    /// viewer or NULL, `?2` status, `?3` release group), used when a page
    /// past the end returns no rows for `COUNT(*) OVER ()`.
    pub(super) QUEUE_COUNT = "SELECT COUNT(*) FROM download_tasks \
             WHERE (?1 IS NULL OR user_id = ?1) \
             AND (?2 IS NULL OR status = ?2) AND (?3 IS NULL OR release_group_mbid = ?3) \
             AND cleared_at IS NULL";
    /// Attempt counts and cleanup summaries per task.
    family ATTEMPT_FACTS = attempt_facts;
    /// The newest import decision per task.
    family DECISION_FACTS = decision_facts;
    /// Library albums holding a doubted guess on each task's release group.
    family DOUBTED_GUESS_FACTS = doubted_guess_facts;
    /// The admins' activity revision.
    pub(super) GLOBAL_REVISION = "SELECT revision FROM download_activity_global_revision \
             WHERE singleton = 1";
    /// One user's (`?1`) activity revision.
    pub(super) USER_REVISION = "SELECT revision FROM download_activity_user_revisions \
             WHERE user_id = ?1";
    /// Live and failed task counts for a viewer (`?1`, NULL for all); a
    /// failure Clear hid is not counted. Reads only the covering partial
    /// activity index.
    pub(super) ACTIVITY_COUNTS = "SELECT \
             COALESCE(SUM(status IN ('queued', 'downloading', 'processing')), 0), \
             COALESCE(SUM(status = 'failed' AND cleared_at IS NULL), 0) \
             FROM download_tasks INDEXED BY idx_download_tasks_activity \
             WHERE (?1 IS NULL OR user_id = ?1) \
               AND (status IN ('queued', 'downloading', 'processing') \
                    OR (status = 'failed' AND cleared_at IS NULL))";
    /// Completed and partial tasks for a viewer (`?1`), streamed newest
    /// first off `idx_download_tasks_landed_recent`; the caller deduplicates
    /// the first 20 distinct `release_group_mbid` values in Rust.
    pub(super) LANDED_ALBUMS = "SELECT release_group_mbid \
             FROM download_tasks INDEXED BY idx_download_tasks_landed_recent \
             WHERE status IN ('completed', 'partial') AND release_group_mbid != '' \
               AND (?1 IS NULL OR user_id = ?1) \
             ORDER BY COALESCE(completed_at, updated_at) DESC, release_group_mbid ASC";
    /// A viewer's (`?1`) failed and short tasks not hidden by Clear that are
    /// still the newest, hidden or not, for their album or track, oldest
    /// first.
    pub(super) NEWEST_UNSETTLED = TASK_ROW + " t INDEXED BY idx_download_tasks_unsettled_shown \
             WHERE t.status IN ('failed', 'partial') AND (?1 IS NULL OR t.user_id = ?1) \
               AND t.cleared_at IS NULL \
               AND NOT EXISTS ( \
                 SELECT 1 FROM download_tasks n \
                 WHERE n.user_id = t.user_id AND n.download_type = t.download_type \
                   AND n.release_group_mbid = t.release_group_mbid \
                   AND COALESCE(n.recording_mbid, '') = COALESCE(t.recording_mbid, '') \
                   AND (n.created_at > t.created_at \
                        OR (n.created_at = t.created_at AND n.rowid > t.rowid))) \
             ORDER BY t.created_at ASC";
    /// Files imported over every landing of a task (`?1`).
    pub(super) FILES_IMPORTED = "SELECT COALESCE(SUM(files_imported), 0) \
             FROM download_import_decisions WHERE task_id = ?1";
    /// Every decision column, in the order `ImportDecisionRow::from_row`
    /// reads them.
    pub(super) fragment DECISION_ROW = "SELECT task_id, attempt_id, outcome, reason_code, \
             detail, release_mbid, distance, files_total, files_imported, files_held, \
             checks_json, missing_positions, decided_at \
             FROM download_import_decisions";
    /// The newest decision of a task (`?1`).
    pub(super) LATEST_DECISION = DECISION_ROW + " WHERE task_id = ?1 \
             ORDER BY decided_at DESC, id DESC LIMIT 1";
    /// The newest decision of a task (`?1`) that imported files.
    pub(super) LATEST_IMPORT = DECISION_ROW + " WHERE task_id = ?1 \
             AND outcome IN ('imported', 'partial') \
             ORDER BY decided_at DESC, id DESC LIMIT 1";
    /// The newest decision of a task (`?1`) for one attempt (`?2`, NULL for
    /// none) that is not a deferral.
    pub(super) LAST_LANDING_OF_ATTEMPT = DECISION_ROW + " WHERE task_id = ?1 \
             AND attempt_id IS ?2 AND outcome != 'deferred' \
             ORDER BY decided_at DESC, id DESC LIMIT 1";
    /// Wait-spending deferred landing decisions for one task (`?1`) and
    /// attempt (`?2`), excluding DB-busy, library-unavailable and outage
    /// deferrals (`?3` is the detail string for `AcoustIdUnavailable::Refused`,
    /// which spends waits while other AcoustID outages do not).
    pub(super) DEFERRED_DECISIONS_FOR_ATTEMPT = "SELECT COUNT(*) FROM download_import_decisions \
             WHERE task_id = ?1 AND attempt_id = ?2 AND outcome = 'deferred' \
               AND (reason_code IS NULL OR reason_code NOT IN ( \
                 'journal_unreadable', \
                 'library_folder_missing', \
                 'library_off', \
                 'album_lookup_unavailable' \
               )) \
               AND NOT (reason_code = 'acoustid_unavailable' \
                        AND COALESCE(detail, '') != ?3)";
    /// Every distinct reason spelling stored on decisions, task outcomes,
    /// drop items and blocklist rows.
    pub(super) STORED_REASONS = "SELECT reason_code FROM download_import_decisions \
               WHERE reason_code IS NOT NULL \
             UNION SELECT outcome_code FROM download_tasks WHERE outcome_code IS NOT NULL \
             UNION SELECT reason_code FROM drop_import_items WHERE reason_code IS NOT NULL \
             UNION SELECT reason_code FROM download_quarantine WHERE reason_code IS NOT NULL";
    /// Record one landing's decision.
    pub(super) INSERT_DECISION = "INSERT INTO download_import_decisions (task_id, attempt_id, \
             outcome, reason_code, detail, release_mbid, distance, files_total, files_imported, \
             files_held, checks_json, missing_positions, decided_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)";
    /// Stamp a task's (`?3`) wrong-product verdict; the first one stands.
    pub(super) SET_WRONG_PRODUCT = "UPDATE download_tasks \
             SET wrong_product_verdict_at = ?1, wrong_product_detail = ?2 \
             WHERE id = ?3 AND wrong_product_verdict_at IS NULL";
    /// Clear a task's (`?1`) wrong-product verdict.
    pub(super) CLEAR_WRONG_PRODUCT = "UPDATE download_tasks \
             SET wrong_product_verdict_at = NULL, wrong_product_detail = NULL WHERE id = ?1";
    /// A failed or short task (`?2`) a person made whole by hand completes.
    pub(super) COMPLETE_AFTER_MANUAL_IMPORT = "UPDATE download_tasks \
             SET status = 'completed', error_message = NULL, outcome_code = NULL, \
                 progress_percent = 100, \
                 downloaded_bytes = COALESCE(total_size_bytes, downloaded_bytes), \
                 files_completed = files_total, files_failed = 0, \
                 remote_queued = 0, queue_position_start = NULL, queue_position_end = NULL, \
                 completed_at = ?1, updated_at = ?1 \
             WHERE id = ?2 AND status IN ('failed', 'partial')";
    /// Failed and short task ids of an album (`?1`) made at or before `?2`,
    /// pre-read on the long pool before cancelling them by key.
    pub(super) PURGE_ALBUM_TASK_IDS = "SELECT id FROM download_tasks \
             WHERE release_group_mbid != '' AND lower(release_group_mbid) = lower(?1) \
               AND status IN ('failed', 'partial') AND created_at <= ?2";
    /// Stop retrying one failed or short task (`?1`) made at or before `?3`,
    /// stamped cancelled at `?2`.
    pub(super) PURGE_ALBUM_TASK_BY_ID = "UPDATE download_tasks \
             SET status = 'cancelled', cancelled_at = ?2, remote_queued = 0, updated_at = ?2 \
             WHERE id = ?1 AND status IN ('failed', 'partial') AND created_at <= ?3";
    /// Clear an album's (`?1`) blocklist entries made at or before `?2`.
    pub(super) PURGE_ALBUM_QUARANTINE = "DELETE FROM download_quarantine \
             WHERE lower(release_group_mbid) = lower(?1) AND quarantined_at <= ?2";
    /// One poll's progress on a live task (`?1`).
    pub(super) RECORD_PROGRESS = "UPDATE download_tasks SET downloaded_bytes = ?2, \
             total_size_bytes = COALESCE(?3, total_size_bytes), progress_percent = ?4, \
             files_total = ?5, files_completed = ?6, files_failed = ?7, \
             queue_position_start = ?8, queue_position_end = ?9, remote_queued = ?10, \
             last_polled_at = ?11 \
             WHERE id = ?1 AND status IN ('downloading', 'processing')";
    /// Stop retrying one failed or short task (`?1`).
    pub(super) STOP_RETRIES = "UPDATE download_tasks \
             SET status = 'cancelled', cancelled_at = ?2, remote_queued = 0, updated_at = ?2 \
             WHERE id = ?1 AND status IN ('failed', 'partial')";
    /// Stop retrying one failed or short task (`?1`) by itself, saying why
    /// (`?3` the outcome code, `?4` the log text).
    pub(super) STOP_RETRIES_BECAUSE = "UPDATE download_tasks \
             SET status = 'cancelled', cancelled_at = ?2, remote_queued = 0, \
                 outcome_code = ?3, error_message = ?4, updated_at = ?2 \
             WHERE id = ?1 AND status IN ('failed', 'partial')";
    /// Stop an owner's (`?2`) wanted watch on an album (`?1`).
    pub(super) STOP_WATCH = "UPDATE wanted_watches SET state = 'stopped' \
             WHERE release_group_mbid_lower = lower(?1) AND user_id = ?2 \
               AND state = 'watching'";
    /// Remember on the album's (`?1`) request row that its download was
    /// stopped, so the wanted enrolment sweep does not create a fresh watch
    /// before the album is explicitly requested again.
    pub(super) NOTE_WATCH_REMOVED = "UPDATE request_history \
             SET watch_removed_generation = generation \
             WHERE musicbrainz_id_lower = lower(?1) AND request_kind = 'album'";
    /// The settled tasks of one owner (`?1`, NULL for everyone) that the
    /// Downloads page still shows, read strictly from the covering partial
    /// index `idx_download_tasks_shown_settled`.
    pub(super) SHOWN_SETTLED_TASK_IDS = "SELECT id FROM download_tasks \
             INDEXED BY idx_download_tasks_shown_settled \
             WHERE status IN ('completed', 'cancelled', 'partial', 'failed') \
               AND cleared_at IS NULL AND (?1 IS NULL OR user_id = ?1)";
    /// Retryable subset of the task ids in JSON array `?1` under retry ceiling
    /// `?2`: PK-bounded counterpart of [`RETRYABLE`] used by `downloads.clear`
    /// so neither candidate filtering nor the writer-lane re-check scans
    /// `download_tasks`.
    pub(super) RETRYABLE_IN = "SELECT t.id, t.status, t.retry_count, t.completed_at, t.updated_at, \
             t.outcome_code, t.origin \
             FROM json_each(?1) q \
             CROSS JOIN download_tasks t ON t.id = q.value \
             WHERE +t.status IN ('failed', 'partial') \
               AND t.origin != 'upgrade' \
               AND t.cleared_at IS NULL \
               AND t.retry_count < ?2 \
               AND NOT EXISTS ( \
                 SELECT 1 FROM download_tasks n \
                 WHERE n.user_id = t.user_id \
                   AND n.download_type = t.download_type \
                   AND (t.download_type = 'track' \
                        OR n.release_group_mbid = t.release_group_mbid) \
                   AND COALESCE(n.recording_mbid, '') = COALESCE(t.recording_mbid, '') \
                   AND n.origin != 'upgrade' \
                   AND (n.created_at > t.created_at \
                        OR (n.created_at = t.created_at AND n.rowid > t.rowid)))";
    pub(super) row RetryableCandidate for [RETRYABLE_IN] {
        id: String,
        status: String,
        retry_count: i64,
        completed_at: Option<i64>,
        updated_at: i64,
        outcome_code: Option<String>,
        origin: String,
    }
    /// The settled tasks of one album (`?1`) and one owner (`?2`, NULL for
    /// everyone) that the Downloads page still shows. Kept separate from
    /// `SHOWN_SETTLED_TASK_IDS` so SQLite starts from `idx_download_tasks_rgmbid`.
    pub(super) SHOWN_SETTLED_TASK_IDS_FOR_ALBUM = "SELECT id FROM download_tasks \
             WHERE release_group_mbid = ?1 \
               AND status IN ('completed', 'cancelled', 'partial', 'failed') \
               AND cleared_at IS NULL AND (?2 IS NULL OR user_id = ?2)";
    /// Hide one chunk of settled tasks (`?1`, JSON array of task ids) from
    /// the Downloads page at `?2`. Unary `+` on `cleared_at` and `status`
    /// keeps SQLite seeking `sqlite_autoindex_download_tasks_1 (id=?)` in both
    /// `stat1` modes instead of walking `idx_download_tasks_status`.
    pub(super) HIDE_TASKS_BATCH = "UPDATE download_tasks SET cleared_at = ?2 \
             WHERE id IN (SELECT value FROM json_each(?1)) \
               AND +cleared_at IS NULL \
               AND +status IN ('completed', 'cancelled', 'partial', 'failed')";
    /// Up to 500 completed orphaned attempt ids pre-read on `read_long`
    /// before taking the writer lane.
    pub(crate) ORPHANED_COMPLETE_ATTEMPT_CANDIDATES = "SELECT id FROM download_attempts \
             WHERE state = 'complete' \
               AND NOT EXISTS (SELECT 1 FROM download_tasks t WHERE t.id = download_attempts.task_id) \
             LIMIT 500";
    /// Delete pre-read orphaned complete download attempt ids (`?1`, JSON
    /// array), re-verifying state and orphan predicate by primary key.
    /// Unary `+state` keeps SQLite seeking `sqlite_autoindex_download_attempts_1`.
    pub(crate) DELETE_ORPHANED_COMPLETE_ATTEMPTS_BY_IDS = "DELETE FROM download_attempts \
             WHERE id IN (SELECT value FROM json_each(?1)) \
               AND +state = 'complete' \
               AND NOT EXISTS (SELECT 1 FROM download_tasks t WHERE t.id = download_attempts.task_id)";
    /// Look up the release group and group key of one quarantine row (`?1`).
    pub(super) QUARANTINE_GROUP_KEY = "SELECT release_group_mbid, (" + QUARANTINE_GROUP_KEY_EXPR + ") AS group_key \
             FROM download_quarantine WHERE id = ?1";
    /// The group key `QUARANTINE_GROUP_KEY` reads.
    pub(super) row QuarantineGroupKey for [QUARANTINE_GROUP_KEY] {
        release_group_mbid: Option<String>,
        group_key: String,
    }
    /// Remove one never-grouped quarantine row by primary key (`?1`).
    pub(super) DELETE_QUARANTINE_BY_ID = "DELETE FROM download_quarantine WHERE id = ?1 \
             RETURNING source, identity, release_group_mbid";
    /// Remove every quarantine row in a release-group-backed group (`?1`
    /// non-empty release_group_mbid via `idx_download_quarantine_release_group`,
    /// `?2` group key), older rows included.
    pub(super) DELETE_QUARANTINE_GROUP_BY_RG = "DELETE FROM download_quarantine \
             WHERE release_group_mbid = ?1 AND (" + QUARANTINE_GROUP_KEY_EXPR + ") = ?2 \
             RETURNING source, identity, release_group_mbid";
    /// Remove every quarantine row in a no-release-group folder group (`NULL`
    /// and legacy `''` together via `MULTI-INDEX OR` on
    /// `idx_download_quarantine_release_group`, `?1` group key), older rows
    /// included.
    pub(super) DELETE_QUARANTINE_GROUP_NO_RG = "DELETE FROM download_quarantine \
             WHERE (release_group_mbid IS NULL OR release_group_mbid = '') \
               AND (" + QUARANTINE_GROUP_KEY_EXPR + ") = ?1 \
             RETURNING source, identity, release_group_mbid";
    /// Remove every quarantine entry.
    pub(super) CLEAR_QUARANTINE = "DELETE FROM download_quarantine \
             RETURNING source, identity, release_group_mbid";
    /// One deleted quarantine row returned by quarantine deletion statements.
    pub(super) row DeletedQuarantineRow for [
        DELETE_QUARANTINE_BY_ID,
        DELETE_QUARANTINE_GROUP_BY_RG,
        DELETE_QUARANTINE_GROUP_NO_RG,
        CLEAR_QUARANTINE
    ] {
        source: String,
        identity: String,
        release_group_mbid: Option<String>,
    }
    /// Rejected import decisions for album `?1` / `?2` / `?3` (exact,
    /// lowercase and uppercase forms) with `CROSS JOIN` pinning the plan to
    /// `idx_download_tasks_rgmbid` -> `idx_download_import_decisions_task` ->
    /// `download_attempts` PK even under skewed `sqlite_stat1` distributions.
    pub(super) REJECTED_DECISIONS_FOR_ALBUM = "SELECT d.id, a.handle_json \
             FROM download_tasks t \
             CROSS JOIN download_import_decisions d ON d.task_id = t.id \
             CROSS JOIN download_attempts a ON a.id = d.attempt_id \
             WHERE t.release_group_mbid IN (?1, ?2, ?3) \
               AND d.outcome = 'rejected' \
               AND d.reason_code IN ('wrong_track', 'not_an_upgrade', 'wrong_album', \
                                     'suspect_transcode', 'lower_dynamic_range', 'corrupt') \
               AND a.handle_json != ''";
    /// One rejected import decision `REJECTED_DECISIONS_FOR_ALBUM` reads.
    pub(super) row RejectedDecisionRow for [REJECTED_DECISIONS_FOR_ALBUM] {
        id: i64,
        handle_json: String,
    }
    /// Delete one rejected import decision by primary key (`?1`) when its
    /// matching quarantine blocklist entry is cleared.
    pub(super) DELETE_IMPORT_DECISION_BY_ID = "DELETE FROM download_import_decisions WHERE id = ?1";
    /// Decision ids for album `?1` / `?2` / `?3` (exact, lowercase, uppercase)
    /// that feed `ALBUM_REJECTED_COPIES`, cleared on explicit manual Retry so
    /// previously refused sources can be reconsidered. Never deletes
    /// `download_tasks`.
    pub(super) RETRY_CLEARABLE_DECISIONS_FOR_ALBUM = "SELECT d.id \
             FROM download_tasks t \
             CROSS JOIN download_import_decisions d ON d.task_id = t.id \
             WHERE t.release_group_mbid IN (?1, ?2, ?3) \
               AND ((d.outcome = 'rejected' \
                     AND d.reason_code IN ('wrong_track', 'not_an_upgrade', 'wrong_album', \
                                           'suspect_transcode', 'lower_dynamic_range', 'corrupt')) \
                    OR (d.outcome = 'held' \
                        AND d.reason_code IN ('suspect_transcode', 'lower_dynamic_range', 'corrupt')))";
}

/// Tasks in any of `statuses` statuses.
pub(super) fn tasks_in(statuses: ListLen) -> String {
    format!("{TASK_ROW} WHERE status IN ({})", statuses.marks())
}

/// Tasks matching any id in `ids`.
pub(super) fn tasks_by_ids(ids: ListLen) -> String {
    format!("{TASK_ROW} WHERE id IN ({})", ids.marks())
}

/// Every attempt of the tasks in any of `statuses` statuses, oldest first
/// within each task (`idx_download_tasks_status`, then
/// `idx_download_attempts_task`).
pub(super) fn attempts_of_tasks_in(statuses: ListLen) -> String {
    format!(
        "SELECT a.* FROM download_tasks t JOIN download_attempts a ON a.task_id = t.id \
         WHERE t.status IN ({}) ORDER BY a.task_id, a.candidate_index, a.created_at",
        statuses.marks()
    )
}

/// Per task: attempts that reached a client, and the cleanup summary.
pub(super) fn attempt_facts(tasks: ListLen) -> String {
    format!(
        "SELECT task_id, SUM(handle_json != ''), \
           CASE \
             WHEN MAX(state = 'needs_attention') THEN 'needs_attention' \
             WHEN MAX(state = 'preserved') THEN 'preserved' \
             WHEN MAX(state IN ('cleanup_pending', 'workspace_removed')) THEN 'pending' \
             WHEN MAX(state IN ('acquiring', 'in_use')) THEN 'in_use' \
             WHEN MAX(state = 'complete') THEN 'complete' \
             ELSE 'not_tracked' \
           END \
         FROM download_attempts WHERE task_id IN ({}) GROUP BY task_id",
        tasks.marks()
    )
}

/// Per task: a library album whose guess is on the task's release group
/// but whose files name another album. Owning nothing through the guess,
/// it settles no want; the person may still have the album.
pub(super) fn doubted_guess_facts(tasks: ListLen) -> String {
    format!(
        "SELECT t.id, d.album_id, d.title FROM download_tasks t \
         JOIN ({}) d ON d.group_mbid = lower(t.release_group_mbid) \
         WHERE t.id IN ({}) ORDER BY t.id, d.album_id",
        droppedneedle_library::doubted_guesses!("IS NOT NULL"),
        tasks.marks()
    )
}

/// The newest import decision of each task in the list.
pub(super) fn decision_facts(tasks: ListLen) -> String {
    format!(
        "SELECT d.task_id, d.outcome, d.reason_code, d.detail, \
                d.files_total, d.files_imported, d.files_held, d.decided_at \
         FROM download_import_decisions d \
         WHERE d.task_id IN ({}) AND d.id = ( \
           SELECT n.id FROM download_import_decisions n WHERE n.task_id = d.task_id \
           ORDER BY n.decided_at DESC, n.id DESC LIMIT 1)",
        tasks.marks()
    )
}
