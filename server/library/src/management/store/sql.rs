//! Statements for chunked management-job staging, bounded deletes, and
//! two-phase multi-chunk preview replans and apply-time fill-ins.

droppedneedle_kernel::sql! {
    pub(super) INSERT_JOB = "INSERT INTO library_management_job_snapshots (job_id, mode, origin, phase, \
         selection_json, profile_revision, settings_revision, naming_revision, policy_revision, \
         catalog_revision, profile_snapshot_json, preview_created_at, preview_expires_at, \
         target_root_id, linked_operation_job_id, intent_json, summary_json, staging_cursor, \
         created_at, updated_at, proposed_settings_revision) \
         VALUES (?1, ?2, ?16, ?18, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, \
         ?14, ?15, ?19, ?10, ?10, ?17)";
    pub(super) SET_STAGING_CURSOR = "UPDATE library_management_job_snapshots \
         SET staging_cursor = ?2 WHERE job_id = ?1";
    pub(super) SWAP_STAGING_CURSOR = "UPDATE library_management_job_snapshots \
         SET staging_cursor = ?2 WHERE job_id = ?1 AND staging_cursor = ?3";
    pub(super) STAGING_CURSOR_OF_JOB = "SELECT staging_cursor \
         FROM library_management_job_snapshots WHERE job_id = ?1";
    pub(super) FINALIZE_STAGED_SNAPSHOT = "UPDATE library_management_job_snapshots \
         SET linked_operation_job_id = ?2, staging_cursor = NULL \
         WHERE job_id = ?1 AND phase = 'ready' AND staging_cursor = ?3";
    pub(super) HAS_REPLAN_HOLD = "SELECT 1 FROM library_operation_jobs j \
         JOIN library_management_job_snapshots s ON s.job_id = j.id \
         WHERE j.id = ?1 AND j.state = 'queued' AND j.row_revision = ?2 \
           AND s.phase = 'ready' AND s.staging_cursor = ?3";
    /// Jobs with an active `staging_cursor` across every state a crash can
    /// leave behind, driven from `idx_operation_jobs_lease (state, ...)`.
    pub(super) STAGED_JOBS = "SELECT j.id AS job_id, s.staging_cursor \
         FROM library_operation_jobs j \
         CROSS JOIN library_management_job_snapshots s ON s.job_id = j.id \
         WHERE j.kind = 'library_management' \
           AND j.state IN ('queued', 'running', 'paused', 'stopped', 'failed') \
           AND s.staging_cursor IS NOT NULL";
    /// Delete every plan item of bundle `?2` in preview `?1` (single-tx path
    /// guarded by `old + new <= PLAN_ITEM_CHUNK_SIZE`).
    pub(super) DELETE_BUNDLE_ITEMS = "DELETE FROM library_management_plan_items \
        WHERE job_id = ?1 AND bundle_ordinal = ?2";
    /// Delete up to `?4` old plan items of bundle `?2` in job `?1` below
    /// ordinal `?3`, guarded by expected `staging_cursor` (`?5`).
    pub(super) DELETE_BUNDLE_ITEMS_BEFORE_CHUNK = "DELETE FROM library_management_plan_items \
        WHERE job_id = ?1 AND ordinal IN ( \
            SELECT ordinal FROM library_management_plan_items \
            WHERE job_id = ?1 AND bundle_ordinal = ?2 AND ordinal < ?3 \
            ORDER BY ordinal LIMIT ?4) \
          AND EXISTS (SELECT 1 FROM library_management_job_snapshots s \
              WHERE s.job_id = ?1 AND s.staging_cursor = ?5)";
    /// Delete up to `?4` staged plan items of bundle `?2` in job `?1` from
    /// ordinal `?3` onward, guarded by expected `staging_cursor` (`?5`).
    pub(super) DELETE_BUNDLE_ITEMS_FROM_CHUNK = "DELETE FROM library_management_plan_items \
        WHERE job_id = ?1 AND ordinal IN ( \
            SELECT ordinal FROM library_management_plan_items \
            WHERE job_id = ?1 AND bundle_ordinal = ?2 AND ordinal >= ?3 \
            ORDER BY ordinal LIMIT ?4) \
          AND EXISTS (SELECT 1 FROM library_management_job_snapshots s \
              WHERE s.job_id = ?1 AND s.staging_cursor = ?5)";
    /// Delete up to `?2` plan items of an unpublished staged job `?1`, guarded
    /// by `state = 'queued'`, `phase = 'ready'`, and expected `staging_cursor` (`?3`).
    pub(super) DELETE_JOB_ITEMS_CHUNK = "DELETE FROM library_management_plan_items \
        WHERE job_id = ?1 AND ordinal IN ( \
            SELECT ordinal FROM library_management_plan_items \
            WHERE job_id = ?1 ORDER BY ordinal LIMIT ?2) \
          AND EXISTS (SELECT 1 FROM library_operation_jobs j \
              JOIN library_management_job_snapshots s ON s.job_id = j.id \
              WHERE j.id = ?1 AND j.state = 'queued' AND s.phase = 'ready' \
                AND s.staging_cursor = ?3)";
    pub(super) HAS_BUNDLE_ITEMS_BEFORE = "SELECT 1 FROM library_management_plan_items \
        WHERE job_id = ?1 AND bundle_ordinal = ?2 AND ordinal < ?3 LIMIT 1";
    pub(super) STALE_INPUT_COUNT = "SELECT COUNT(*) FROM library_management_plan_items \
        WHERE job_id = ?1 AND eligibility = 'stale' \
          AND (?2 IS NULL OR bundle_ordinal <> ?2 \
            OR CASE WHEN ?3 = 1 THEN ordinal < ?4 ELSE ordinal >= ?4 END)";
    pub(super) STALE_SAMPLE_PATHS = "SELECT expected_relative_path \
        FROM library_management_plan_items \
        WHERE job_id = ?1 AND eligibility = 'stale' \
          AND (?2 IS NULL OR bundle_ordinal <> ?2 \
            OR CASE WHEN ?3 = 1 THEN ordinal < ?4 ELSE ordinal >= ?4 END) \
        ORDER BY ordinal LIMIT 10";
    pub(super) row StagedJobRow for [STAGED_JOBS] {
        job_id: String,
        staging_cursor: String,
    }
}
