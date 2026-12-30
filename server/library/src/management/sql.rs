//! Management's statements over its applied work: each album's outcome
//! and the publish bundles a job wrote, for its results and its undo.

use droppedneedle_kernel::db::time::Millis;

use super::models::{Eligibility, OverrideMode, TagScope};
use super::takeover::Cause;
use crate::jobs::sql::dead_preview;
use crate::jobs::{ManagementPhase, OperationState, WorkState};
use crate::publish::sql::HAS_BYTES_RECORD;
use crate::scan::sqlite_store::sql::held;
use crate::{accepted, match_flagged, owned_album};

droppedneedle_kernel::sql_choice! {
    /// What a kept tag value sits on.
    pub(super) enum OverrideSubject {
        Album,
        Track,
    }
}

impl OverrideSubject {
    /// The override row's key column and the subject's table.
    fn columns(self) -> (&'static str, &'static str) {
        match self {
            Self::Album => ("local_album_id", "local_albums"),
            Self::Track => ("local_track_id", "local_tracks"),
        }
    }
}

droppedneedle_kernel::sql! {
    /// Work outcomes of job `?1` at the ordinals in JSON array `?2`:
    /// ordinal, state, failure code, result and bundle.
    pub(super) WORK_RESULTS = "SELECT ordinal, state, failure_code, result_json, bundle_id \
             FROM library_operation_work WHERE job_id = ?1 \
             AND ordinal IN (SELECT value FROM json_each(?2))";
    /// The next album automatic management looks at (`?1` now): (album,
    /// tries, why it waited). With `?2` set (unix milliseconds), only an album queued at or
    /// before it whose identification has no job queued, running or
    /// deferred, nor one that landed after it.
    pub(super) AUTOMATIC_DUE = "SELECT q.local_album_id, q.attempts, q.last_reason_code \
             FROM library_management_automatic_queue q WHERE q.not_before_at <= ?1 \
             AND (?2 IS NULL OR (q.queued_at <= ?2 AND NOT EXISTS (SELECT 1 \
                 FROM library_identify_jobs j WHERE j.local_album_id = q.local_album_id \
                 AND (j.state IN ('queued', 'running', 'deferred') \
                     OR j.updated_at > ?2)))) \
             ORDER BY q.not_before_at, q.local_album_id LIMIT 1";
    /// The bundles of job `?1` that count as applied: (ordinal, bundle id).
    /// A bundle counts when its album succeeded (`?2`) or its publish
    /// committed after the job stopped.
    pub(super) APPLIED_BUNDLES = "SELECT ordinal, bundle_id FROM library_operation_work \
             WHERE job_id = ?1 AND bundle_id IS NOT NULL \
             AND (state = ?2 OR bundle_id IN (SELECT bundle_id FROM library_publish_journal \
                 WHERE state IN ('committed', 'cleanup_pending', 'cleaned'))) \
             ORDER BY ordinal";
    /// Undo counts of job `?1` on the day starting at `?2`, its applied bundles chosen as in
    /// [`APPLIED_BUNDLES`] (`?3` the succeeded state), excluding ordinals already undone:
    /// files with a before-state still kept, files whose before-state is gone, and the
    /// first day one runs out.
    pub(super) UNDO_COUNTS = "WITH bundles AS ( \
                SELECT w.bundle_id FROM library_operation_work w \
                WHERE w.job_id = ?1 AND w.bundle_id IS NOT NULL \
                  AND (w.state = ?3 OR EXISTS ( \
                      SELECT 1 FROM library_publish_journal pj \
                      WHERE pj.bundle_id = w.bundle_id \
                        AND pj.state IN ('committed', 'cleanup_pending', 'cleaned'))) \
                  AND NOT EXISTS ( \
                      SELECT 1 FROM library_management_job_snapshots us \
                      JOIN library_operation_work uw ON uw.job_id = us.job_id \
                      WHERE us.linked_operation_job_id = ?1 \
                        AND us.mode = 'undo' \
                        AND uw.state = ?3 \
                        AND uw.ordinal = w.ordinal)), \
              written AS (SELECT DISTINCT j.bundle_id, j.track_id FROM library_publish_journal j \
                JOIN bundles b ON b.bundle_id = j.bundle_id \
                WHERE j.kind = 'audio' AND j.track_id IS NOT NULL \
                AND j.state IN ('committed', 'cleaned', 'cleanup_pending')) \
              SELECT \
                (SELECT COUNT(*) FROM library_publish_snapshots s JOIN bundles b \
                  ON b.bundle_id = s.bundle_id WHERE s.expires_at > ?2) AS available, \
                (SELECT COUNT(*) FROM written w WHERE NOT EXISTS (SELECT 1 \
                  FROM library_publish_snapshots s WHERE s.bundle_id = w.bundle_id \
                  AND s.track_id = w.track_id AND s.expires_at > ?2)) AS expired, \
                (SELECT MIN(s.expires_at) / 86400000 FROM library_publish_snapshots s JOIN bundles b \
                  ON b.bundle_id = s.bundle_id WHERE s.expires_at > ?2) AS first_expiry_day";
    /// Batched undo availability for history job ids in JSON array `?1`, on the day starting
    /// at `?2` (`?3` the succeeded state), excluding already-undone bundle ordinals.
    pub(super) HISTORY_UNDO_AVAILABILITY = "WITH target_jobs AS ( \
                SELECT DISTINCT value AS job_id FROM json_each(?1)), \
              bundles AS ( \
                SELECT w.job_id, w.bundle_id \
                FROM library_operation_work w \
                JOIN target_jobs tj ON tj.job_id = w.job_id \
                WHERE w.bundle_id IS NOT NULL \
                  AND (w.state = ?3 OR EXISTS ( \
                      SELECT 1 FROM library_publish_journal pj \
                      WHERE pj.bundle_id = w.bundle_id \
                        AND pj.state IN ('committed', 'cleanup_pending', 'cleaned'))) \
                  AND NOT EXISTS ( \
                      SELECT 1 FROM library_management_job_snapshots us \
                      JOIN library_operation_work uw ON uw.job_id = us.job_id \
                      WHERE us.linked_operation_job_id = w.job_id \
                        AND us.mode = 'undo' \
                        AND uw.state = ?3 \
                        AND uw.ordinal = w.ordinal)) \
              SELECT \
                b.job_id AS job_id, \
                COUNT(s.bundle_id) AS available, \
                MIN(s.expires_at) / 86400000 AS first_expiry_day \
              FROM bundles b \
              JOIN library_publish_snapshots s ON s.bundle_id = b.bundle_id \
              WHERE s.expires_at > ?2 \
              GROUP BY b.job_id";
    /// Queue album `?1` at `?2`, never an album carrying a person's decline.
    /// An album waiting to retry the sources its last run missed (`?3`) keeps
    /// its count of retries, so the scan of that run's own writes does not
    /// start the count again.
    pub(super) QUEUE = "INSERT INTO library_management_automatic_queue (local_album_id, queued_at, not_before_at) \
         SELECT ?1, ?2, ?2 WHERE EXISTS (SELECT 1 FROM local_albums WHERE id = ?1) \
         AND NOT " + (crate::declined_flag!("?1")) + " \
         ON CONFLICT (local_album_id) DO UPDATE SET queued_at = excluded.queued_at, \
         not_before_at = excluded.not_before_at, \
         attempts = CASE WHEN last_reason_code IS ?3 THEN attempts ELSE 0 END, \
         last_reason_code = CASE WHEN last_reason_code IS ?3 THEN last_reason_code ELSE NULL END";
    /// Drop album `?1`'s automatic-management queue row when it does not carry
    /// a "retagged by hand" stamp.
    pub(super) DROP_UNSTAMPED_AUTOMATIC_QUEUE_ROW = "DELETE FROM library_management_automatic_queue \
         WHERE local_album_id = ?1 AND retag_followed_at IS NULL";
    /// Whether album `?1` carries a person's decline flag.
    pub(super) ALBUM_DECLINED = "SELECT " + (crate::declined_flag!("?1"));
    /// After an automatic run of album `?1` (`?2` now) that missed a
    /// source: it waits for its retry (`?3`), due by its count of retries
    /// so far at `?4` (none), `?5` (one) or `?6` (two), and at `?7` once
    /// all three are used. A row queued for another reason keeps its own
    /// time when that is sooner.
    pub(super) QUEUE_SOURCES_RETRY = "INSERT INTO library_management_automatic_queue \
         (local_album_id, queued_at, not_before_at, attempts, last_reason_code) \
         SELECT ?1, ?2, ?4, 0, ?3 WHERE EXISTS (SELECT 1 FROM local_albums WHERE id = ?1) \
         ON CONFLICT (local_album_id) DO UPDATE SET \
         not_before_at = CASE WHEN last_reason_code IS NOT ?3 THEN MIN(not_before_at, ?4) \
             WHEN attempts = 0 THEN ?4 WHEN attempts = 1 THEN ?5 WHEN attempts = 2 THEN ?6 \
             ELSE ?7 END, \
         attempts = CASE WHEN last_reason_code IS ?3 THEN attempts ELSE 0 END, \
         last_reason_code = ?3";
    /// A run of album `?1` missed nothing: its retry (`?2`) is done with.
    pub(super) DROP_SOURCES_RETRY = "DELETE FROM library_management_automatic_queue \
         WHERE local_album_id = ?1 AND last_reason_code IS ?2";
    pub(super) STAMP_RETAG_FOLLOWED = "UPDATE library_management_automatic_queue SET retag_followed_at = ?2 \
         WHERE local_album_id = ?1";
    pub(super) HAND_BACK_STAMPED = "SELECT 1 FROM library_album_takeovers \
             WHERE local_album_id = ?1 AND handed_back_at IS NOT NULL";
    pub(super) RETAG_FOLLOWED = "SELECT 1 FROM library_management_automatic_queue \
             WHERE local_album_id = ?1 AND retag_followed_at IS NOT NULL";
    pub(super) WAKE = "UPDATE library_management_automatic_queue SET not_before_at = ?1, attempts = 0 \
         WHERE last_reason_code IS NOT NULL AND not_before_at > ?1 \
         AND (?2 IS NULL OR last_reason_code = ?2)";
    pub(super) ALBUM_FILES = "SELECT id, root_id, relative_path, ingest_source, stat_revision FROM local_tracks \
         WHERE local_album_id = ?1 AND availability = 'indexed' ORDER BY id";
    pub(super) WRITES_BY_ITSELF = "SELECT EXISTS(SELECT 1 FROM library_management_automatic_queue \
                 WHERE local_album_id = ?1 AND not_before_at < ?2 \
                 AND last_reason_code IS NOT 'PREVIEW_BLOCKED' \
                 AND last_reason_code IS NOT 'SOURCES_DEFERRED') \
                 OR EXISTS(SELECT 1 FROM library_operation_jobs j \
                 JOIN library_management_job_snapshots s ON s.job_id = j.id \
                 WHERE j.kind = ?3 AND j.state IN (?4, ?5, ?6) \
                 AND j.idempotency_key LIKE 'automatic:%' \
                 AND EXISTS(SELECT 1 FROM json_each(s.selection_json, '$.ids') \
                 WHERE value = ?1))";
    pub(super) DROP_AUTOMATIC_QUEUE_ROW = "DELETE FROM library_management_automatic_queue WHERE local_album_id = ?1";
    /// Put album `?1` off to `?3` for reason `?4`, adding `?2` tries. An
    /// album that leaves its retry of missed sources (`?5`) for another
    /// reason starts that reason's count afresh.
    pub(super) PUT_OFF_AUTOMATIC_ALBUM = "UPDATE library_management_automatic_queue SET \
                     attempts = CASE WHEN last_reason_code IS ?5 AND ?4 IS NOT ?5 THEN ?2 \
                         ELSE attempts + ?2 END, \
                     not_before_at = ?3, last_reason_code = ?4 WHERE local_album_id = ?1";
    pub(super) AUTOMATIC_SKIPPED = "SELECT q.local_album_id, a.title, a.album_artist_name, \
                 COALESCE(q.last_reason_code, ?2) AS reason_code, q.attempts, \
                 q.queued_at FROM library_management_automatic_queue q \
                 JOIN local_albums a ON a.id = q.local_album_id \
                 WHERE q.last_reason_code IS NOT NULL OR EXISTS (SELECT 1 \
                 FROM library_identify_jobs j WHERE j.local_album_id = q.local_album_id \
                 AND j.state IN ('queued', 'running', 'deferred')) \
                 ORDER BY q.queued_at DESC LIMIT ?1";
    pub(super) AUTOMATIC_GATE = "SELECT 1 FROM library_management_exclusions WHERE local_album_id = ?1";
    pub(super) ACTIVE_CUSTOM_EDITION = "SELECT m.id, m.release_group_mbid, m.album_title, m.album_artist_name, \
             m.artist_mbid, m.album_metadata_json FROM library_custom_edition_active a \
             JOIN library_custom_edition_manifests m ON m.id = a.manifest_id \
             WHERE a.local_album_id = ?1";
    pub(super) CUSTOM_EDITION_TRACKS = "SELECT local_track_id, title, artist_name, artist_mbid, disc_number, track_number, \
         duration_seconds, metadata_json, recording_mbid FROM library_custom_edition_tracks \
         WHERE manifest_id = ?1 ORDER BY ordinal";
    pub(super) ALBUM_INDEXED_TRACK_IDS = "SELECT id FROM local_tracks WHERE local_album_id = ?1 AND +availability = 'indexed' \
         ORDER BY id";
    /// Admin genre catalog audit across all live indexed tracks: per-album
    /// counts per raw spelling so Rust can union `local_album_id` sets cleanly
    /// across spelling variants and collapsed canonical targets without double-counting.
    pub(super) LIVE_GENRE_CATALOG_ALBUMS = "SELECT g.folded_name AS folded_name, g.name AS name, \
         t.local_album_id AS local_album_id, COUNT(*) AS track_count \
         FROM local_track_genres g \
         JOIN local_tracks t ON t.id = g.local_track_id \
           AND t.availability = 'indexed' \
           AND NOT EXISTS (SELECT 1 FROM local_albums ra \
             WHERE ra.id = t.local_album_id AND +ra.retired_into_album_id IS NOT NULL) \
         GROUP BY g.folded_name, g.name, t.local_album_id";
    /// Root-scoped variant of [`LIVE_GENRE_CATALOG_ALBUMS`] for one library root (`?1`).
    pub(super) LIVE_GENRE_CATALOG_ALBUMS_ROOT = "SELECT g.folded_name AS folded_name, g.name AS name, \
         t.local_album_id AS local_album_id, COUNT(*) AS track_count \
         FROM local_track_genres g \
         JOIN local_tracks t ON t.id = g.local_track_id \
           AND t.availability = 'indexed' \
           AND t.root_id = ?1 \
           AND NOT EXISTS (SELECT 1 FROM local_albums ra \
             WHERE ra.id = t.local_album_id AND +ra.retired_into_album_id IS NOT NULL) \
         GROUP BY g.folded_name, g.name, t.local_album_id";
    pub(super) LOCAL_ALBUM_FACTS = "SELECT title, album_artist_name, album_artist_sort_name, year, \
         original_release_date, is_compilation FROM local_albums WHERE id = ?1";
    pub(super) LOCAL_ALBUM_TRACKS = "SELECT id, title, artist_name, artist_sort, disc_number, \
         track_number, duration_seconds, disc_subtitle FROM local_tracks \
         WHERE local_album_id = ?1 AND availability = 'indexed' \
         ORDER BY disc_number, track_number, id";
    pub(super) LOCAL_ALBUM_TAG_REVISIONS = "SELECT id, COALESCE(tag_revision, '') AS tag_revision \
         FROM local_tracks WHERE local_album_id = ?1 AND availability = 'indexed' ORDER BY id";
    pub(super) PLAN_DUPLICATE = "SELECT id FROM local_tracks WHERE root_id = ?1 \
                                 AND relative_path = ?2 AND availability = 'indexed'";
    pub(super) ALBUM_TRACK_PATHS = "SELECT root_id, relative_path FROM local_tracks \
         WHERE local_album_id = ?1 AND availability = 'indexed' ORDER BY root_id";
    /// The scanned folder cover for album `?1`, when present with a content hash.
    pub(super) ALBUM_FOLDER_ARTWORK = "SELECT version, content_hash \
         FROM local_album_artwork \
         WHERE local_album_id = ?1 AND source = 'folder' AND content_hash IS NOT NULL";
    /// The scanned folder cover file path for album `?1`.
    pub(super) ALBUM_FOLDER_ARTWORK_FILE = "SELECT source_locator \
         FROM local_album_artwork \
         WHERE local_album_id = ?1 AND source = 'folder' AND source_locator IS NOT NULL";
    /// Advance only `applied_folder_artwork_hash` on a managed track whose
    /// revision still matches `?3`, so a wide preview that saw a folder cover
    /// change and planned no artwork change never loops even when unrelated
    /// sources were deferred or a warning kept larger embedded art.
    pub(super) ADVANCE_FOLDER_ARTWORK_HASH = "UPDATE library_track_management_state \
         SET applied_folder_artwork_hash = ?2, \
             row_revision = row_revision + 1 \
         WHERE local_track_id = ?1 \
           AND row_revision = ?3 \
           AND last_outcome IN ('succeeded', 'managed')";
    pub(super) ALBUM_HAS_CUSTOM_EDITION = "SELECT 1 FROM library_custom_edition_active WHERE local_album_id = ?1";
    pub(super) EDITION_REMAP_ATTEMPTS = "SELECT attempts FROM library_edition_remap_queue WHERE local_album_id = ?1";
    pub(super) MATCH_GATE = "SELECT state, reason_code FROM library_album_match_state WHERE local_album_id = ?1";
    /// Whether anyone marked album `?1`'s match as looking wrong.
    pub(super) LOOKS_WRONG = "SELECT EXISTS (SELECT 1 FROM library_album_looks_wrong \
         WHERE local_album_id = ?1)";
    /// Whether an indexed track of an album other than `?3` sits directly in
    /// folder `?2` (empty, or ending in `/`) of library folder `?1`.
    pub(super) FOLDER_SHARED = "SELECT EXISTS (SELECT 1 FROM local_tracks \
         WHERE root_id = ?1 AND relative_path >= ?2 AND relative_path < ?2 || char(1114111) \
         AND instr(substr(relative_path, length(?2) + 1), '/') = 0 \
         AND +availability = 'indexed' \
         AND local_album_id IS NOT ?3)";
    /// Whether an indexed or missing track of an album other than `?4` sits
    /// anywhere under folder prefix `?2`..`?3` of library folder `?1`.
    pub(super) FOLDER_SUBTREE_SHARED = "SELECT EXISTS (SELECT 1 FROM local_tracks \
         WHERE root_id = ?1 AND relative_path >= ?2 AND relative_path < ?3 \
         AND local_album_id IS NOT ?4 \
         AND availability IN ('indexed', 'missing'))";
    pub(super) OVERRIDES = "SELECT id, row_revision, field_name, mode, value_json FROM library_management_overrides \
         WHERE local_album_id = ?1 OR local_track_id = ?2 \
         ORDER BY subject_kind, field_name, id";
    /// Whether a write staged from download folder `?1` is still open:
    /// open (excluding `cleanup_pending`) or unresolved `needs_attention`.
    /// Drives from `idx_library_publish_journal_open` and
    /// `idx_library_publish_journal_state` before probing `source_rel`.
    pub(super) DOWNLOAD_PUBLISH_SETTLED = "SELECT EXISTS (SELECT 1 FROM ( \
                 SELECT bundle_id FROM library_publish_journal \
                 WHERE state NOT IN ('cleaned', 'compensated', 'needs_attention') \
                 AND state <> 'cleanup_pending' \
                 UNION ALL \
                 SELECT bundle_id FROM library_publish_journal \
                 WHERE state = 'needs_attention' \
                 AND bundle_id NOT IN (SELECT bundle_id FROM library_publish_resolutions)) open_b \
                 WHERE EXISTS (SELECT 1 FROM library_publish_journal s \
                 WHERE s.bundle_id = open_b.bundle_id \
                 AND substr(s.source_rel, 1, length(?1)) = ?1))";
    pub(super) CLEANUP_PENDING_COUNT = "SELECT COUNT(*) FROM library_publish_journal WHERE state = 'cleanup_pending'";
    pub(super) JOURNAL_COUNTS_BY_STATE = "SELECT state, COUNT(*) AS total FROM library_publish_journal GROUP BY state ORDER BY state";
    pub(super) BUNDLE_RESOLUTION = "SELECT verified_files, as_before_files, empty_files \
                     FROM library_publish_resolutions WHERE bundle_id = ?1";
    pub(super) RECORD_BUNDLE_RESOLUTION = "INSERT OR IGNORE INTO library_publish_resolutions (bundle_id, resolved_by_user_id, \
                 verified_files, resolved_at, as_before_files, empty_files) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)";
    pub(super) PURGE_OF_IDEMPOTENCY_KEY = "SELECT impact_token, purged_baseline_count, detached_reference_count \
                     FROM library_management_baseline_purges WHERE idempotency_key = ?1";
    pub(super) DROP_BASELINE_BLOB_REFS = "DELETE FROM library_publish_blob_refs \
                 WHERE rowid IN (SELECT rowid FROM library_publish_blob_refs \
                 WHERE owner_kind IN ('baseline', 'v2_baseline') LIMIT 500)";
    pub(super) DROP_PUBLISH_BASELINES = "DELETE FROM library_publish_baselines \
                 WHERE rowid IN (SELECT rowid FROM library_publish_baselines LIMIT 500)";
    pub(super) DROP_COVER_BASELINES = "DELETE FROM library_publish_cover_baselines \
                 WHERE rowid IN (SELECT rowid FROM library_publish_cover_baselines LIMIT 500)";
    pub(super) DROP_SIDECAR_BASELINES = "DELETE FROM library_publish_sidecar_baselines \
                 WHERE rowid IN (SELECT rowid FROM library_publish_sidecar_baselines LIMIT 500)";
    pub(super) DETACH_BASELINES = "UPDATE library_track_management_state SET baseline_id = NULL, \
                 row_revision = row_revision + 1 \
                 WHERE local_track_id IN (SELECT local_track_id FROM library_track_management_state \
                 WHERE baseline_id IS NOT NULL LIMIT 500)";
    pub(super) DROP_MANAGEMENT_BASELINES = "DELETE FROM library_management_baselines \
                 WHERE rowid IN (SELECT rowid FROM library_management_baselines LIMIT 500)";
    pub(super) SWEEP_UNREFERENCED_MANAGEMENT_BLOBS = "DELETE FROM library_management_blobs \
                 WHERE sha256 IN (SELECT b.sha256 FROM library_management_blobs b \
                 WHERE NOT EXISTS (SELECT 1 FROM library_management_baselines m \
                 WHERE m.semantic_snapshot_blob_sha256 = b.sha256) \
                 AND NOT EXISTS (SELECT 1 FROM library_publish_blob_refs r \
                 WHERE r.owner_kind = 'v2_baseline' AND r.sha256 = b.sha256) LIMIT 500)";
    pub(super) RECORD_BASELINE_PURGE = "INSERT INTO library_management_baseline_purges (idempotency_key, impact_token, \
                 actor_user_id, purged_baseline_count, detached_reference_count, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)";
    pub(super) BASELINE_BLOB_SIZES = "SELECT r.sha256, (SELECT LENGTH(b.bytes) FROM library_publish_blobs b \
         WHERE b.sha256 = r.sha256) AS size FROM (SELECT DISTINCT sha256 FROM library_publish_blob_refs \
         WHERE owner_kind IN ('baseline', 'v2_baseline')) r";
    pub(super) PUBLISH_BASELINE_COUNT = "SELECT COUNT(*) FROM library_publish_baselines";
    pub(super) OLD_BASELINE_COUNT = "SELECT COUNT(*) FROM library_management_baselines b WHERE NOT EXISTS \
         (SELECT 1 FROM library_publish_baselines p WHERE p.track_id = b.local_track_id)";
    pub(super) NEWEST_BASELINE_AT = "SELECT COALESCE(MAX(created_at), 0) FROM library_publish_baselines";
    pub(super) BASELINE_BLOB_COUNT = "SELECT COUNT(DISTINCT sha256) FROM library_publish_blob_refs \
         WHERE owner_kind IN ('baseline', 'v2_baseline')";
    pub(super) OPEN_JOURNAL_COUNT = "SELECT COUNT(*) FROM library_publish_journal \
         WHERE state NOT IN ('cleaned', 'compensated', 'needs_attention')";
    pub(super) ACTIVE_BASELINE_RESTORE_COUNT = "SELECT COUNT(*) FROM library_management_job_snapshots s \
         JOIN library_operation_jobs j ON j.id = s.job_id \
         WHERE s.mode = ?1 AND j.state IN (?2, ?3, ?4, ?5) \
         AND (j.state <> ?5 OR COALESCE(s.preview_expires_at, 0) > CAST(strftime('%s', 'now') AS INTEGER) * 1000)";
    pub(super) TRACKS = "SELECT id, root_id, relative_path, title, artist_name, album_title, track_number, \
         disc_number, file_format, bit_rate, sample_rate, bit_depth FROM local_tracks \
         WHERE local_album_id = ?1 AND availability = 'indexed' \
         ORDER BY disc_number, track_number, relative_path";
    /// Batched indexed tracks for album ids in JSON array `?1` (grouped and
    /// sorted in Rust by `(disc_number, track_number, relative_path)` so
    /// SQLite uses zero temp B-tree).
    pub(super) TRACKS_FOR_ALBUMS = "SELECT t.local_album_id, t.id, t.root_id, t.relative_path, \
         t.title, t.artist_name, t.album_title, t.track_number, t.disc_number, \
         t.file_format, t.bit_rate, t.sample_rate, t.bit_depth \
         FROM json_each(?1) a \
         CROSS JOIN local_tracks t INDEXED BY idx_local_tracks_album_order \
           ON t.local_album_id = a.value \
         WHERE +t.availability = 'indexed'";
    pub(super) PHASE = "SELECT phase FROM library_management_job_snapshots WHERE job_id = ?1";
    pub(super) SET_PHASE = "UPDATE library_management_job_snapshots SET phase = ?2, updated_at = ?3, \
         row_revision = row_revision + 1 WHERE job_id = ?1";
    pub(super) CLEAR_ITEMS = "DELETE FROM library_management_plan_items WHERE job_id = ?1";
    /// The previews never applied that are done with (`?1` is now) and
    /// still hold plan items or generated files, oldest first.
    pub(super) DEAD_PREVIEWS = "SELECT job.id FROM library_operation_jobs job \
         WHERE job.kind = 'library_management' AND " + (dead_preview!("?1")) + " \
         AND (EXISTS(SELECT 1 FROM library_management_plan_items p WHERE p.job_id = job.id) \
         OR EXISTS(SELECT 1 FROM library_publish_blob_refs r \
         WHERE r.owner_kind = 'preview' AND r.owner_id = job.id)) \
         ORDER BY job.created_at, job.id";
    /// The first `?3` plan items of preview `?1`, while it is done with
    /// (`?2` is now).
    pub(super) CLEAR_DEAD_ITEMS = "DELETE FROM library_management_plan_items WHERE job_id = ?1 \
         AND ordinal IN (SELECT ordinal FROM library_management_plan_items WHERE job_id = ?1 \
         ORDER BY ordinal LIMIT ?3) \
         AND EXISTS(SELECT 1 FROM library_operation_jobs job WHERE job.id = ?1 AND " + (dead_preview!("?2")) + ")";
    /// The hold preview `?1` has on its generated files, while it is done
    /// with (`?2` is now). The publish tick then removes the files nothing
    /// else holds.
    pub(super) DROP_DEAD_PREVIEW_REFS = "DELETE FROM library_publish_blob_refs \
         WHERE owner_kind = 'preview' AND owner_id = ?1 \
         AND EXISTS(SELECT 1 FROM library_operation_jobs job WHERE job.id = ?1 AND " + (dead_preview!("?2")) + ")";
    pub(super) INSERT_ITEMS = "INSERT INTO library_management_plan_items (job_id, ordinal, bundle_ordinal, \
         local_album_id, local_track_id, expected_album_revision, expected_identity_revision, \
         expected_album_identity_revision, expected_override_revision, expected_catalog_revision, \
         expected_policy_revision, expected_profile_revision, expected_root_id, \
         expected_relative_path, expected_stat_revision, expected_tag_revision, \
         expected_file_fingerprint, source_path_identity, destination_root_id, \
         destination_relative_path, desired_document_json, desired_document_hash, diff_json, \
         capability_json, eligibility, reason_code, estimated_temporary_bytes, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, '', ?16, ?17, \
         ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27)";
    pub(super) FINISH_PLANNING = "UPDATE library_management_job_snapshots SET phase = ?4, summary_json = ?2, \
         updated_at = ?3, row_revision = row_revision + 1 WHERE job_id = ?1";
    pub(super) WRITABLE_BUNDLES = "SELECT bundle_ordinal, MIN(local_album_id) AS local_album_id, \
         COALESCE(MIN(expected_album_revision), 1) AS album_revision \
         FROM library_management_plan_items WHERE job_id = ?1 \
         GROUP BY bundle_ordinal \
         HAVING SUM(eligibility NOT IN ('eligible', 'warning')) = 0 \
         AND (SUM(json_extract(desired_document_json, '$.plan') IS NOT NULL) > 0 \
             OR SUM(json_extract(desired_document_json, '$.recycle_incoming') = 1) > 0) \
         ORDER BY bundle_ordinal";
    pub(super) BEGIN_APPLY = "UPDATE library_management_job_snapshots SET mode = ?2, phase = ?3, \
         apply_idempotency_key = ?4, updated_at = ?5, row_revision = row_revision + 1 \
         WHERE job_id = ?1";
    pub(super) APPLY_KEY = "SELECT apply_idempotency_key FROM library_management_job_snapshots WHERE job_id = ?1";
    pub(super) RECORD_APPLY_KEY = "UPDATE library_management_job_snapshots SET apply_idempotency_key = ?2 \
         WHERE job_id = ?1 AND apply_idempotency_key IS NULL";
    pub(super) SET_JELLYFIN_REFRESH_JOB = "UPDATE library_management_job_snapshots SET jellyfin_refresh_job_id = ?2 \
             WHERE job_id = ?1";
    pub(super) SET_PLEX_REFRESH_JOB = "UPDATE library_management_job_snapshots SET plex_refresh_job_id = ?2 \
             WHERE job_id = ?1";
    pub(super) SET_NAVIDROME_REFRESH_JOB = "UPDATE library_management_job_snapshots SET navidrome_refresh_job_id = ?2 \
             WHERE job_id = ?1";
    pub(super) REFRESH_JOBS = "SELECT jellyfin_refresh_job_id, plex_refresh_job_id, navidrome_refresh_job_id \
             FROM library_management_job_snapshots WHERE job_id = ?1";
    pub(super) SET_MODE = "UPDATE library_management_job_snapshots SET mode = ?2, row_revision = row_revision + 1 \
         WHERE job_id = ?1";
    pub(super) BUNDLE_ORDINALS = "SELECT DISTINCT bundle_ordinal FROM library_management_plan_items WHERE job_id = ?1 \
         ORDER BY bundle_ordinal";
    pub(super) ALBUM_REVISION = "SELECT row_revision FROM local_albums WHERE id = ?1";
    pub(super) ALBUM_INDEXED_TRACKS = "SELECT id FROM local_tracks WHERE local_album_id = ?1 AND +availability = 'indexed'";
    pub(super) LIVE_UNDOS = "SELECT j.state, s.phase FROM library_management_job_snapshots s \
         JOIN library_operation_jobs j ON j.id = s.job_id \
         WHERE s.linked_operation_job_id = ?1 AND s.mode = 'undo' \
         AND j.state NOT IN (?3, ?4, ?5) \
         AND NOT (s.phase IN (?6, ?7) AND COALESCE(s.preview_expires_at, 0) <= ?2)";
    pub(super) UNDONE_ORDINALS = "SELECT w.ordinal FROM library_operation_work w \
         JOIN library_management_job_snapshots s ON s.job_id = w.job_id \
         WHERE s.linked_operation_job_id = ?1 AND s.mode = 'undo' AND w.state = ?2";
    pub(super) BASELINE_AVAILABLE = "SELECT COUNT(DISTINCT p.local_track_id) FROM library_management_plan_items p \
         JOIN library_publish_baselines b ON b.track_id = p.local_track_id \
         WHERE p.job_id = ?1";
    pub(super) WRITE_MANAGED_STATE = "INSERT INTO library_track_management_state (local_track_id, applied_profile_id, \
         applied_profile_revision, applied_naming_script_revision, applied_override_revision, \
         last_operation_job_id, managed_root_id, last_managed_at, last_outcome, \
         managed_path_revision, written_sha256, applied_folder_artwork_hash) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?11, ?9, ?10, ?12) \
         ON CONFLICT (local_track_id) DO UPDATE SET \
         written_sha256 = COALESCE(excluded.written_sha256, \
         library_track_management_state.written_sha256), \
         applied_profile_id = excluded.applied_profile_id, \
         applied_profile_revision = excluded.applied_profile_revision, \
         applied_naming_script_revision = excluded.applied_naming_script_revision, \
         applied_override_revision = excluded.applied_override_revision, \
         last_operation_job_id = excluded.last_operation_job_id, \
         managed_root_id = excluded.managed_root_id, \
         last_managed_at = excluded.last_managed_at, last_outcome = excluded.last_outcome, \
         managed_path_revision = excluded.managed_path_revision, \
         applied_folder_artwork_hash = excluded.applied_folder_artwork_hash, \
         last_reason_code = NULL, \
         row_revision = library_track_management_state.row_revision + 1";
    pub(super) WRITE_MANAGED_IDENTITY = "INSERT INTO library_track_management_identity (local_track_id, \
         applied_album_identity_revision, applied_track_identity_revision, applied_release_mbid, \
         applied_release_track_mbid) VALUES (?1, ?2, ?3, ?4, ?5) \
         ON CONFLICT (local_track_id) DO UPDATE SET \
         applied_album_identity_revision = excluded.applied_album_identity_revision, \
         applied_track_identity_revision = excluded.applied_track_identity_revision, \
         applied_release_mbid = excluded.applied_release_mbid, \
         applied_release_track_mbid = excluded.applied_release_track_mbid";
    pub(super) WRITE_RESTORED_STATE = "INSERT INTO library_track_management_state (local_track_id, last_operation_job_id, \
         last_managed_at, last_outcome) VALUES (?1, ?2, ?3, 'restored') \
         ON CONFLICT (local_track_id) DO UPDATE SET applied_profile_id = NULL, \
         applied_profile_revision = NULL, applied_naming_script_revision = NULL, \
         applied_override_revision = NULL, managed_path_revision = NULL, \
         applied_folder_artwork_hash = NULL, \
         last_operation_job_id = excluded.last_operation_job_id, \
         last_managed_at = excluded.last_managed_at, last_outcome = 'restored', \
         row_revision = library_track_management_state.row_revision + 1";
    pub(super) WRITE_UNDONE_STATE = "INSERT INTO library_track_management_state (local_track_id, applied_profile_id, \
         applied_profile_revision, applied_naming_script_revision, applied_override_revision, \
         managed_root_id, managed_path_revision, last_operation_job_id, last_managed_at, last_outcome) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'undone') \
         ON CONFLICT (local_track_id) DO UPDATE SET \
         applied_profile_id = excluded.applied_profile_id, \
         applied_profile_revision = excluded.applied_profile_revision, \
         applied_naming_script_revision = excluded.applied_naming_script_revision, \
         applied_override_revision = excluded.applied_override_revision, \
         managed_root_id = excluded.managed_root_id, \
         managed_path_revision = excluded.managed_path_revision, \
         applied_folder_artwork_hash = NULL, \
         last_operation_job_id = excluded.last_operation_job_id, \
         last_managed_at = excluded.last_managed_at, \
         last_outcome = 'undone', last_reason_code = NULL, \
         row_revision = library_track_management_state.row_revision + 1";
    pub(super) BUNDLE_JOURNAL_STATES = "SELECT bundle_id, track_id, state FROM library_publish_journal \
         WHERE bundle_id IN (SELECT value FROM json_each(?1)) ORDER BY id";
    pub(super) DROP_MANAGED_IDENTITY = "DELETE FROM library_track_management_identity WHERE local_track_id = ?1";
    pub(super) TRACK_STATE = "SELECT s.applied_profile_id, s.applied_profile_revision, \
         s.applied_naming_script_revision, s.applied_override_revision, s.managed_root_id, \
         s.last_outcome, s.last_managed_at, i.applied_album_identity_revision, \
         i.applied_track_identity_revision, s.managed_path_revision, s.last_operation_job_id, \
         i.applied_release_mbid, i.applied_release_track_mbid, s.applied_folder_artwork_hash \
         FROM library_track_management_state s \
         LEFT JOIN library_track_management_identity i ON i.local_track_id = s.local_track_id \
         WHERE s.local_track_id = ?1";
    /// The tagging scripts a job was pinned with (`?1` job, `?2` root_id,
    /// `?3` optional applied_profile_id), matching `$.root_profiles` by exact
    /// `json_each` key equality, then by `$.profile.id` (for cross-root moves),
    /// and falling back to top-level `$.tagging_scripts`.
    pub(super) JOB_TAGGING_SCRIPTS = "SELECT COALESCE( \
             (SELECT json_extract(rp.value, '$.tagging_scripts') \
              FROM json_each(js.profile_snapshot_json, '$.root_profiles') rp \
              WHERE rp.key = ?2 LIMIT 1), \
             (SELECT json_extract(rp.value, '$.tagging_scripts') \
              FROM json_each(js.profile_snapshot_json, '$.root_profiles') rp \
              WHERE ?3 IS NOT NULL AND json_extract(rp.value, '$.profile.id') = ?3 LIMIT 1), \
             json_extract(js.profile_snapshot_json, '$.tagging_scripts') \
         ) FROM library_management_job_snapshots js WHERE js.job_id = ?1";
    pub(super) EDIT_OVERRIDE_REVISIONS = "SELECT json_extract(result_json, '$.override_revisions') FROM library_operation_work \
             WHERE job_id = ?1 AND ordinal = ?2";
    /// Batched tag-edit override revision maps for job `?1` and bundle ordinals
    /// in JSON array `?2`.
    pub(super) EDIT_OVERRIDE_REVISIONS_FOR_ORDINALS = "SELECT w.ordinal, \
         json_extract(w.result_json, '$.override_revisions') AS raw \
         FROM json_each(?2) o \
         CROSS JOIN library_operation_work w ON w.job_id = ?1 AND w.ordinal = o.value \
         WHERE json_valid(w.result_json)";
    pub(super) TRACK_TO_EDIT = "SELECT t.id AS track_id, t.local_album_id AS album_id, t.root_id, t.relative_path, \
                 t.row_revision AS track_revision, a.row_revision AS album_revision FROM local_tracks t JOIN local_albums a ON a.id = t.local_album_id \
                 WHERE t.id = ?1 AND t.availability = 'indexed'";
    pub(super) SAVED_OVERRIDES = "SELECT subject_kind, field_name, id, mode, row_revision, value_json \
                 FROM library_management_overrides \
                 WHERE (subject_kind = 'album' AND local_album_id = ?1) \
                 OR (subject_kind = 'track' AND local_track_id = ?2)";
    /// Batched management state revisions for all tracks of album ids in JSON array `?1`.
    pub(super) STATE_REVISIONS_FOR_ALBUMS = "SELECT t.local_album_id, s.local_track_id, s.row_revision \
         FROM json_each(?1) a \
         CROSS JOIN local_tracks t INDEXED BY idx_local_tracks_album_order \
           ON t.local_album_id = a.value \
         JOIN library_track_management_state s ON s.local_track_id = t.id";
    pub(super) CHANGED_OUTSIDE = "SELECT row_revision FROM library_track_management_state \
                 WHERE local_track_id = ?1";
    pub(super) ACCEPT_WRITTEN_HASH = "UPDATE library_track_management_state SET written_sha256 = ?2, \
                 row_revision = row_revision + 1 WHERE local_track_id = ?1 AND row_revision = ?3";
    pub(super) ADD_WRITTEN_HASH = "INSERT INTO library_track_management_state (local_track_id, written_sha256) \
                 VALUES (?1, ?2) ON CONFLICT (local_track_id) DO NOTHING";
    pub(super) RECORDS_BEFORE = "SELECT json_extract(result_json, ?3) FROM library_operation_work \
             WHERE job_id = ?1 AND ordinal = ?2 AND json_valid(result_json)";
    pub(super) WRITTEN_HASH_OF_JOB = "SELECT written_sha256 FROM library_track_management_state \
                 WHERE local_track_id = ?1 AND last_operation_job_id = ?2 \
                 AND applied_projection_hash = ?3";
    pub(super) SET_WRITTEN_HASH = "UPDATE library_track_management_state SET written_sha256 = ?2, \
             row_revision = row_revision + 1 WHERE local_track_id = ?1";
    pub(super) NOTE_WORK_RESULT = "UPDATE library_operation_work SET result_json = json_set(CASE \
             WHEN json_valid(result_json) AND json_type(result_json) = 'object' \
             THEN result_json ELSE '{}' END, ?3, json(?4)) \
             WHERE job_id = ?1 AND ordinal = ?2";
    pub(super) RESTORE_RECORDS = "UPDATE library_track_management_state SET written_sha256 = ?2, \
             row_revision = row_revision + 1 WHERE local_track_id = ?1 \
             AND written_sha256 IS applied_projection_hash";
    pub(super) MARK_FOLLOWED = "UPDATE library_management_automatic_queue SET retag_followed_at = NULL \
         WHERE local_album_id = ?1 AND retag_followed_at IS NOT NULL";
    pub(super) IS_MARKED = "SELECT 1 FROM library_album_takeovers WHERE local_album_id = ?1";
    pub(super) MARK_TAKEN_OVER = "INSERT INTO library_album_takeovers (local_album_id, cause, noticed_at) \
         VALUES (?1, ?2, ?3) ON CONFLICT (local_album_id) DO NOTHING";
    pub(super) QUEUE_AUTOMATIC_ALBUM = "INSERT INTO library_management_automatic_queue (local_album_id, queued_at, not_before_at, \
         last_reason_code) VALUES (?1, ?2, ?3, ?4) \
         ON CONFLICT (local_album_id) DO UPDATE SET not_before_at = excluded.not_before_at, \
         attempts = 0, last_reason_code = excluded.last_reason_code";
    pub(super) COPY_MARK = "INSERT OR IGNORE INTO library_album_takeovers (local_album_id, cause, noticed_at, \
         handed_back_at) SELECT ?2, cause, noticed_at, handed_back_at \
         FROM library_album_takeovers WHERE local_album_id = ?1";
    pub(super) STAMP_ALL = "UPDATE library_album_takeovers SET handed_back_at = ?1, hand_back_tries = 0, \
             hand_back_retry_at = NULL WHERE handed_back_at IS NULL \
             AND NOT EXISTS (SELECT 1 FROM library_management_exclusions ex WHERE ex.local_album_id = library_album_takeovers.local_album_id) \
             AND EXISTS (SELECT 1 FROM local_albums a WHERE a.id = library_album_takeovers.local_album_id AND " + (owned_album!("a")) + ") \
             RETURNING local_album_id";
    pub(super) NEXT_STAMPED = "SELECT local_album_id FROM library_album_takeovers WHERE handed_back_at IS NOT NULL \
         AND (hand_back_retry_at IS NULL OR hand_back_retry_at <= ?1) \
         ORDER BY handed_back_at, local_album_id LIMIT 1";
    pub(super) COUNT_HAND_BACK_TRY = "UPDATE library_album_takeovers SET hand_back_tries = hand_back_tries + 1 \
         WHERE local_album_id = ?1 RETURNING hand_back_tries";
    pub(super) REOPEN_TAKEOVER = "UPDATE library_album_takeovers SET handed_back_at = NULL, hand_back_tries = 0, \
             hand_back_retry_at = NULL WHERE local_album_id = ?1";
    pub(super) SET_HAND_BACK_RETRY = "UPDATE library_album_takeovers SET hand_back_retry_at = ?2 WHERE local_album_id = ?1";
    pub(super) HAND_BACKS = "SELECT COUNT(*) FROM library_catalog_actions \
         WHERE local_album_id = ?1 AND action_kind = 'management_handed_back'";
    pub(super) ALBUM_INDEXED_TRACK_PLACES = "SELECT id, root_id, relative_path FROM local_tracks \
             WHERE local_album_id = ?1 AND availability = 'indexed' ORDER BY id";
    pub(super) DROP_TAKEOVER = "DELETE FROM library_album_takeovers WHERE local_album_id = ?1";
    pub(super) FORGET_MANAGED_PATHS = "UPDATE library_track_management_state SET managed_path_revision = NULL, \
             row_revision = row_revision + 1 WHERE managed_path_revision IS NOT NULL \
             AND last_operation_job_id IS NULL AND local_track_id IN \
             (SELECT id FROM local_tracks WHERE local_album_id = ?1)";
    pub(super) FORGET_WRITTEN_HASHES = "UPDATE library_track_management_state SET written_sha256 = NULL, \
             written_stat_revision = NULL \
             WHERE written_sha256 IS NOT NULL AND local_track_id IN \
             (SELECT id FROM local_tracks WHERE local_album_id = ?1)";
    pub(super) ADOPT_WRITTEN_HASH = "INSERT INTO library_track_management_state (local_track_id, written_sha256) \
                 SELECT id, ?4 FROM local_tracks WHERE id = ?1 AND local_album_id = ?5 \
                 AND root_id = ?2 AND relative_path = ?3 AND availability = 'indexed' \
                 ON CONFLICT (local_track_id) DO UPDATE SET \
                 written_sha256 = excluded.written_sha256";
    pub(super) CLEAR_RETAG_FOLLOWED = "UPDATE library_management_automatic_queue SET retag_followed_at = NULL \
             WHERE local_album_id = ?1";
    pub(super) TAKEOVER_COUNTS = "SELECT COALESCE(SUM(k.handed_back_at IS NULL), 0) AS total, \
         COALESCE(SUM(k.handed_back_at IS NOT NULL), 0) AS handing_back \
         FROM library_album_takeovers k JOIN local_albums a ON a.id = k.local_album_id \
         WHERE " + (owned_album!("a")) + " \
           AND NOT EXISTS (SELECT 1 FROM library_management_exclusions ex WHERE ex.local_album_id = k.local_album_id)";
    pub(super) WAITING_TAKEOVERS = "SELECT k.local_album_id, a.title, a.album_artist_name, k.cause, k.noticed_at, \
         EXISTS(SELECT 1 FROM library_catalog_actions c \
           WHERE c.local_album_id = k.local_album_id \
           AND c.action_kind = 'management_hand_back_given_up' \
           AND c.created_at >= k.noticed_at) AS hand_back_given_up \
         FROM library_album_takeovers k JOIN local_albums a ON a.id = k.local_album_id \
         WHERE k.handed_back_at IS NULL \
           AND " + (owned_album!("a")) + " \
           AND NOT EXISTS (SELECT 1 FROM library_management_exclusions ex WHERE ex.local_album_id = k.local_album_id) \
         ORDER BY k.noticed_at DESC, k.local_album_id LIMIT ?1";
    pub(super) fragment ALBUM_ORDER = "ORDER BY COALESCE(a.album_artist_name_folded, ''), a.title_folded, a.id";
    pub(super) fragment SNAPSHOT_COLUMNS = "s.mode, s.origin, s.phase, s.selection_json, s.profile_revision, \
     s.settings_revision, s.naming_revision, s.policy_revision, s.catalog_revision, \
     s.profile_snapshot_json, s.preview_created_at, s.preview_expires_at, \
     s.target_root_id, s.linked_operation_job_id, s.intent_json, s.summary_json, \
     j.idempotency_key, j.lease_expires_at, j.heartbeat_at, j.id, s.proposed_settings_revision, s.staging_cursor";
    pub(super) fragment ITEM_COLUMNS = "i.ordinal, i.bundle_ordinal, i.local_album_id, i.local_track_id, \
     a.album_artist_id AS local_artist_id, \
     i.expected_album_revision, i.expected_root_id, i.expected_relative_path, i.destination_root_id, \
     i.destination_relative_path, i.eligibility, i.estimated_temporary_bytes, i.expected_file_fingerprint, \
     i.desired_document_json, i.diff_json, i.capability_json, i.reason_code";
    pub(super) TRACK_ALBUMS = "SELECT a.id AS album_id, a.row_revision AS album_revision, t.id AS track_id FROM local_tracks t \
         JOIN local_albums a ON a.id = t.local_album_id \
         WHERE t.id IN (SELECT value FROM json_each(?1)) AND t.availability = 'indexed' \
         " + ALBUM_ORDER + ", t.disc_number, t.track_number, t.relative_path";
    pub(super) SNAPSHOT = "SELECT " + SNAPSHOT_COLUMNS + " FROM library_management_job_snapshots s \
         JOIN library_operation_jobs j ON j.id = s.job_id WHERE s.job_id = ?1 AND j.kind = ?2";
    /// A planned file that is written and changes something, as
    /// `ItemDiff::changes_anything` on a file that `Eligibility::writes`.
    pub(super) fragment ITEM_CHANGES = "(i.eligibility IN ('eligible', 'warning') AND \
     (COALESCE(json_extract(i.diff_json, '$.tags_changed'), 0) = 1 \
      OR COALESCE(json_extract(i.diff_json, '$.path_changed'), 0) = 1 \
      OR COALESCE(json_extract(i.diff_json, '$.artwork_changed'), 0) = 1 \
      OR COALESCE(json_array_length(i.diff_json, '$.sidecars'), 0) > 0 \
      OR COALESCE(json_array_length(i.diff_json, '$.generated'), 0) > 0 \
      OR COALESCE(json_array_length(i.diff_json, '$.removed_generated'), 0) > 0))";
    pub(super) ITEMS_PAGE = "SELECT " + ITEM_COLUMNS + " FROM library_management_plan_items i \
         LEFT JOIN local_albums a ON a.id = i.local_album_id \
         WHERE i.job_id = ?1 \
         AND i.ordinal > ?2 AND (?3 IS NULL OR i.eligibility = ?3) \
         AND (?4 IS NULL OR i.reason_code = ?4) AND (?5 IS NULL OR i.expected_root_id = ?5) \
         AND (?6 IS NULL OR i.local_album_id = ?6) \
         AND (?7 IS NULL OR json_extract(i.capability_json, '$.audio_format') = ?7) \
         AND (?8 IS NULL OR (i.eligibility IN ('eligible', 'warning') AND ( \
           (?8 = 'tags' AND COALESCE(json_extract(i.diff_json, '$.tags_changed'), 0) = 1) \
           OR (?8 = 'path' AND COALESCE(json_extract(i.diff_json, '$.path_changed'), 0) = 1) \
           OR (?8 = 'sidecars' AND COALESCE(json_array_length(i.diff_json, '$.sidecars'), 0) > 0) \
           OR (?8 = 'artwork' AND (COALESCE(json_extract(i.diff_json, '$.artwork_changed'), 0) = 1 \
               OR EXISTS (SELECT 1 FROM json_each(i.diff_json, '$.generated') g \
                 WHERE json_extract(g.value, '$.kind') = 'artwork') \
               OR EXISTS (SELECT 1 FROM json_each(i.diff_json, '$.removed_generated') g \
                 WHERE json_extract(g.value, '$.kind') = 'artwork'))) \
           OR (?8 = 'lyrics' AND (EXISTS (SELECT 1 FROM json_each(i.diff_json, '$.generated') g \
                 WHERE json_extract(g.value, '$.kind') = 'lyrics') \
               OR EXISTS (SELECT 1 FROM json_each(i.diff_json, '$.removed_generated') g \
                 WHERE json_extract(g.value, '$.kind') = 'lyrics') \
               OR EXISTS (SELECT 1 FROM json_each(i.diff_json, '$.field_mutations') m \
                 WHERE json_extract(m.value, '$.name') = 'lyrics'))) \
           OR (?8 = 'replaygain' AND EXISTS (SELECT 1 FROM json_each(i.diff_json, '$.field_mutations') m \
                 WHERE substr(json_extract(m.value, '$.name'), 1, 11) = 'replaygain_')) \
           OR (?8 = 'no_change' AND NOT " + ITEM_CHANGES + ")))) \
         AND (?10 IS NULL OR (?10 = 'changing') = " + ITEM_CHANGES + ") \
         AND (?11 IS NULL OR (a.id IS NOT NULL \
           AND (a.album_artist_id = ?11 OR EXISTS (SELECT 1 FROM local_album_artists x \
             WHERE x.local_album_id = a.id AND x.local_artist_id = ?11)))) \
           AND (?12 IS NULL OR i.bundle_ordinal <> ?12 OR CASE WHEN ?13 = 1 THEN i.ordinal < ?14 ELSE i.ordinal >= ?14 END) \
         ORDER BY i.ordinal LIMIT ?9";
    /// One page of planned files belonging to failed work rows of job `?1`
    /// after ordinal `?2`, limited by `?3`.
    pub(super) FAILED_ITEMS_PAGE = "SELECT " + ITEM_COLUMNS + " FROM library_operation_work w \
         CROSS JOIN library_management_plan_items i \
           ON i.job_id = w.job_id AND i.bundle_ordinal = w.ordinal \
         LEFT JOIN local_albums a ON a.id = i.local_album_id \
         WHERE w.job_id = ?1 AND w.state = 'failed' AND i.ordinal > ?2 AND (?4 IS NULL OR i.bundle_ordinal <> ?4 OR CASE WHEN ?5 = 1 THEN i.ordinal < ?6 ELSE i.ordinal >= ?6 END) \
         ORDER BY i.ordinal LIMIT ?3";
    pub(super) BUNDLE_ITEMS = "SELECT " + ITEM_COLUMNS + " FROM library_management_plan_items i \
         LEFT JOIN local_albums a ON a.id = i.local_album_id \
         WHERE i.job_id = ?1 AND i.bundle_ordinal = ?2 AND (?3 IS NULL OR i.bundle_ordinal <> ?3 OR CASE WHEN ?4 = 1 THEN i.ordinal < ?5 ELSE i.ordinal >= ?5 END) ORDER BY i.ordinal";
    /// Batched plan items for job `?1` across bundle ordinals in JSON array `?2`.
    pub(super) BUNDLE_ITEMS_FOR_ORDINALS = "SELECT " + ITEM_COLUMNS + " \
         FROM json_each(?2) o \
         CROSS JOIN library_management_plan_items i \
           ON i.job_id = ?1 AND i.bundle_ordinal = o.value \
         LEFT JOIN local_albums a ON a.id = i.local_album_id \
         WHERE (?3 IS NULL OR i.bundle_ordinal <> ?3 OR CASE WHEN ?4 = 1 THEN i.ordinal < ?5 ELSE i.ordinal >= ?5 END) \
         ORDER BY i.bundle_ordinal, i.ordinal";
    pub(super) HISTORY = "SELECT " + SNAPSHOT_COLUMNS + " FROM library_management_job_snapshots s \
         JOIN library_operation_jobs j ON j.id = s.job_id WHERE j.kind = ?1 \
         AND NOT (j.state = 'queued' AND s.phase = 'ready' AND s.staging_cursor IS NOT NULL) \
         AND (?2 IS NULL OR s.origin = ?2) AND (?3 IS NULL OR s.target_root_id = ?3 \
           OR s.selection_json LIKE '%' || ?3 || '%') \
         AND (?4 IS NULL OR j.state = ?4) AND (?5 IS NULL OR s.mode = ?5) \
         AND (?6 IS NULL OR j.created_at >= ?6) AND (?7 IS NULL OR j.created_at <= ?7) \
         AND (?8 IS NULL OR json_extract(s.profile_snapshot_json, '$.profile.id') = ?8 \
           OR EXISTS (SELECT 1 FROM json_each(s.profile_snapshot_json, '$.root_profiles') rp \
             WHERE json_extract(rp.value, '$.profile.id') = ?8)) \
         AND (?9 IS NULL OR j.created_at < ?9 OR (j.created_at = ?9 AND j.id < ?10)) \
         ORDER BY j.created_at DESC, j.id DESC LIMIT ?11";
    /// Albums with an indexed file in the library folders of the JSON list `?1`.
    pub(super) ALBUMS_OF_ROOTS = "SELECT a.id, a.row_revision FROM local_albums a \
                 WHERE a.root_id IN (SELECT value FROM json_each(?1)) AND " + ALBUM_HAS_INDEXED_TRACK + " " + ALBUM_ORDER;
    /// Albums with an indexed file among the ids of the JSON list `?1`.
    pub(super) ALBUMS_OF_IDS = "SELECT a.id, a.row_revision FROM local_albums a \
                 WHERE a.id IN (SELECT value FROM json_each(?1)) AND " + ALBUM_HAS_INDEXED_TRACK + " " + ALBUM_ORDER;
    /// Albums with an indexed file, by or credited to the artists of the JSON list `?1`.
    pub(super) ALBUMS_OF_ARTISTS = "SELECT a.id, a.row_revision FROM local_albums a \
                 WHERE (a.album_artist_id IN (SELECT value FROM json_each(?1)) \
                 OR EXISTS (SELECT 1 FROM local_album_artists x WHERE x.local_album_id = a.id \
                 AND x.local_artist_id IN (SELECT value FROM json_each(?1)))) \
                 AND " + ALBUM_HAS_INDEXED_TRACK + " " + ALBUM_ORDER;
    /// Albums a catalog filter covers: search `?1`, genre `?2`, years `?3` and `?4`, artists `?5`.
    family FILTERED_ALBUMS = filtered_albums;
    pub(super) fragment ALBUM_HAS_INDEXED_TRACK = "EXISTS (SELECT 1 FROM local_tracks t WHERE t.local_album_id = a.id \
                   AND t.availability = 'indexed')";
    /// Whether the app has a record of track `?1`'s file.
    pub(super) TRACK_FILE_HAS_RECORD = "SELECT 1 FROM library_track_management_state s \
             WHERE s.local_track_id = ?1 AND " + HAS_BYTES_RECORD;
    pub(super) fragment JOURNAL_OPEN = "state NOT IN ('cleaned', 'compensated', 'needs_attention')";
    pub(super) fragment JOURNAL_NEEDS_ATTENTION = "state = 'needs_attention' AND bundle_id NOT IN \
                 (SELECT bundle_id FROM library_publish_resolutions)";
    pub(super) OPEN_BUNDLE_COUNT = "SELECT COUNT(DISTINCT bundle_id) FROM library_publish_journal WHERE " + JOURNAL_OPEN;
    pub(super) ATTENTION_JOURNAL_COUNT = "SELECT COUNT(*) FROM library_publish_journal WHERE " + JOURNAL_NEEDS_ATTENTION;
    /// The bundles that need an administrator, at most `?1`.
    pub(super) ATTENTION_BUNDLES = "SELECT bundle_id, COUNT(*) AS file_count, GROUP_CONCAT(dest_rel, char(10)) AS sample_paths, \
                 GROUP_CONCAT(source_rel, char(10)) AS source_paths \
                 FROM library_publish_journal WHERE " + JOURNAL_NEEDS_ATTENTION + " \
                 GROUP BY bundle_id ORDER BY bundle_id LIMIT ?1";
    /// Shared pin-matching expression for one track `t` against its root pin
    /// `rp`, profile revision join `rpr`, tagging-script joins `jsc`/`jrs`/`jps`,
    /// management state `s`/`i`, and album/track identity joins `ae`/`te`/`c`.
    pub(super) fragment OVERVIEW_TRACK_PINS_MATCH = "(rp.profile_id <> '' \
        AND s.applied_profile_id = rp.profile_id \
        AND rpr.profile_rev IS NOT NULL \
        AND s.applied_naming_script_revision = rp.naming_revision \
        AND jsc.job_id IS NOT NULL \
        AND COALESCE(jrs.tagging_scripts_key, jps.tagging_scripts_key, jsc.tagging_scripts_key) = rp.tagging_scripts_key \
        AND s.managed_root_id = t.root_id \
        AND i.applied_album_identity_revision = COALESCE(ae.row_revision, 0) \
        AND i.applied_track_identity_revision = COALESCE(te.row_revision, 0) \
        AND ( \
            (ae.release_mbid IS NOT NULL AND i.applied_release_mbid = ae.release_mbid) \
            OR (ae.release_mbid IS NULL AND c.manifest_id IS NOT NULL AND i.applied_release_mbid = 'custom:' || c.manifest_id) \
            OR (ae.release_mbid IS NULL AND c.manifest_id IS NULL) \
        ) \
        AND ( \
            (te.release_track_mbid IS NOT NULL AND i.applied_release_track_mbid = te.release_track_mbid) \
            OR (te.release_track_mbid IS NULL AND c.manifest_id IS NOT NULL AND i.applied_release_track_mbid = 'custom:' || c.manifest_id) \
            OR (te.release_track_mbid IS NULL AND c.manifest_id IS NULL) \
        ))";
    /// A track following older rules than its root pin `rp` (with profile
    /// revision join `rpr`, tagging-script joins `jsc`/`jrs`/`jps`, and
    /// management state `s`).
    pub(super) fragment OVERVIEW_TRACK_STALE_RULES = "(rp.profile_id <> '' \
        AND s.last_outcome = 'succeeded' \
        AND ( \
            s.applied_profile_id IS NOT rp.profile_id \
            OR rpr.profile_rev IS NULL \
            OR s.applied_naming_script_revision IS NOT rp.naming_revision \
            OR jsc.job_id IS NULL \
            OR COALESCE(jrs.tagging_scripts_key, jps.tagging_scripts_key, jsc.tagging_scripts_key) IS NOT rp.tagging_scripts_key \
        ))";
    /// Live owned album states with their root pins `?1` (a JSON array of
    /// `{root_id, policy, enabled, has_rules, profile_id, profile_revisions,
    /// naming_revision, tagging_scripts_key}`), shared by the overview root
    /// counts and the Review updates stale-rules selection.
    pub(super) fragment OVERVIEW_ALBUM_STATES = "WITH root_pins AS ( \
            SELECT json_extract(value, '$.root_id') AS root_id, \
                   json_extract(value, '$.policy') AS policy, \
                   COALESCE(json_extract(value, '$.enabled'), 1) AS root_enabled, \
                   COALESCE(json_extract(value, '$.has_rules'), 0) AS has_rules, \
                   json_extract(value, '$.profile_id') AS profile_id, \
                   json_extract(value, '$.profile_revisions') AS profile_revisions, \
                   json_extract(value, '$.naming_revision') AS naming_revision, \
                   COALESCE(json_extract(value, '$.tagging_scripts_key'), '') AS tagging_scripts_key \
            FROM json_each(?1) \
        ), \
        root_profile_revs AS ( \
            SELECT rp.root_id, pr.value AS profile_rev \
            FROM root_pins rp, json_each(rp.profile_revisions) pr \
        ), \
        job_root_scripts AS ( \
            SELECT js.job_id, \
                   rp.key AS root_id, \
                   json_extract(rp.value, '$.profile.id') AS profile_id, \
                   COALESCE( \
                       (SELECT group_concat(json_extract(ts.value, '$.id') || ':' || json_extract(ts.value, '$.revision'), char(10)) \
                        FROM (SELECT value FROM json_each(rp.value, '$.tagging_scripts') ORDER BY CAST(key AS INTEGER)) ts), \
                       '' \
                   ) AS tagging_scripts_key \
            FROM library_management_job_snapshots js, \
                 json_each(js.profile_snapshot_json, '$.root_profiles') rp \
            WHERE js.job_id IN ( \
                SELECT DISTINCT last_operation_job_id \
                FROM library_track_management_state \
                WHERE last_operation_job_id IS NOT NULL \
            ) \
        ), \
        job_profile_scripts AS ( \
            SELECT job_id, \
                   profile_id, \
                   MIN(tagging_scripts_key) AS tagging_scripts_key \
            FROM job_root_scripts \
            WHERE profile_id IS NOT NULL \
            GROUP BY job_id, profile_id \
        ), \
        job_scripts AS ( \
            SELECT js.job_id, \
                   COALESCE( \
                       (SELECT group_concat(json_extract(ts.value, '$.id') || ':' || json_extract(ts.value, '$.revision'), char(10)) \
                        FROM (SELECT value FROM json_each(js.profile_snapshot_json, '$.tagging_scripts') ORDER BY CAST(key AS INTEGER)) ts), \
                       '' \
                   ) AS tagging_scripts_key \
            FROM library_management_job_snapshots js \
            WHERE js.job_id IN ( \
                SELECT DISTINCT last_operation_job_id \
                FROM library_track_management_state \
                WHERE last_operation_job_id IS NOT NULL \
            ) \
        ), \
        album_track_stats AS ( \
            SELECT t.local_album_id AS album_id, \
                   COUNT(*) AS track_count, \
                   SUM(CASE WHEN COALESCE(s.last_outcome = 'succeeded' AND " + OVERVIEW_TRACK_PINS_MATCH + ", 0) = 0 THEN 1 ELSE 0 END) AS unorganized_tracks, \
                   SUM(CASE WHEN COALESCE(s.last_outcome IN ('succeeded', 'managed') AND " + OVERVIEW_TRACK_PINS_MATCH + ", 0) = 0 THEN 1 ELSE 0 END) AS unmanaged_but_for_sources_tracks, \
                   SUM(CASE WHEN s.last_outcome = 'managed' THEN 1 ELSE 0 END) AS managed_outcome_tracks, \
                   SUM(CASE WHEN EXISTS (SELECT 1 FROM library_scan_held_scopes h WHERE " + (held!("t", "h")) + ") THEN 1 ELSE 0 END) > 0 AS has_held_track, \
                   SUM(CASE WHEN rp.root_enabled = 0 THEN 1 ELSE 0 END) > 0 AS has_disabled_track, \
                   SUM(CASE WHEN rp.policy IN ('local_metadata', 'excluded') AND rp.has_rules = 0 THEN 1 ELSE 0 END) > 0 AS has_disallowed_root_track, \
                   SUM(CASE WHEN COALESCE(" + OVERVIEW_TRACK_STALE_RULES + ", 0) = 1 THEN 1 ELSE 0 END) AS stale_rule_tracks \
            FROM root_pins rp \
            JOIN local_tracks t ON t.root_id = rp.root_id AND +t.availability = 'indexed' \
            JOIN local_albums a ON a.id = t.local_album_id AND " + (owned_album!("a")) + " \
            LEFT JOIN local_album_external_identities ae ON ae.local_album_id = a.id AND ae.provider = 'musicbrainz' \
            LEFT JOIN library_custom_edition_active c ON c.local_album_id = a.id \
            LEFT JOIN library_track_management_state s ON s.local_track_id = t.id \
            LEFT JOIN library_track_management_identity i ON i.local_track_id = t.id \
            LEFT JOIN local_track_external_identities te ON te.local_track_id = t.id AND te.provider = 'musicbrainz' \
            LEFT JOIN root_profile_revs rpr ON rpr.root_id = rp.root_id AND rpr.profile_rev = s.applied_profile_revision \
            LEFT JOIN job_scripts jsc ON jsc.job_id = s.last_operation_job_id \
            LEFT JOIN job_root_scripts jrs ON jrs.job_id = s.last_operation_job_id AND jrs.root_id = t.root_id \
            LEFT JOIN job_profile_scripts jps ON jps.job_id = s.last_operation_job_id AND jps.profile_id = s.applied_profile_id \
            GROUP BY t.local_album_id \
        ), \
        album_flags AS ( \
            SELECT a.id AS album_id, \
                   a.root_id AS root_id, \
                   (ae.local_album_id IS NOT NULL AND " + (accepted!("ae")) + ") AS is_matched, \
                   (" + (match_flagged!("a.id")) + ") AS is_flagged, \
                   (c.manifest_id IS NOT NULL) AS is_custom, \
                   EXISTS (SELECT 1 FROM library_album_looks_wrong lw WHERE lw.local_album_id = a.id) AS is_looks_wrong, \
                   EXISTS (SELECT 1 FROM library_identify_reviews rv WHERE rv.local_album_id = a.id AND rv.state = 'pending') AS has_pending_review, \
                   EXISTS (SELECT 1 FROM library_management_exclusions ex WHERE ex.local_album_id = a.id) AS is_excluded, \
                   EXISTS (SELECT 1 FROM library_album_takeovers tk WHERE tk.local_album_id = a.id AND tk.handed_back_at IS NULL) AS is_taken_over, \
                   EXISTS (SELECT 1 FROM library_management_automatic_queue q WHERE q.local_album_id = a.id AND q.last_reason_code IS NOT NULL AND q.last_reason_code <> 'SOURCES_DEFERRED') AS has_queue_error, \
                   EXISTS (SELECT 1 FROM library_management_automatic_queue q WHERE q.local_album_id = a.id AND q.last_reason_code = 'SOURCES_DEFERRED') AS has_deferred_retry, \
                   COALESCE(rp.policy, '') AS root_policy, \
                   COALESCE(rp.root_enabled, 0) AS root_enabled, \
                   COALESCE(ats.has_held_track, 0) AS has_held_track, \
                   COALESCE(ats.has_disabled_track, 0) AS has_disabled_track, \
                   COALESCE(ats.has_disallowed_root_track, 0) AS has_disallowed_root_track, \
                   (rp.root_id IS NOT NULL AND COALESCE(rp.profile_id, '') <> '' \
                    AND NOT EXISTS (SELECT 1 FROM library_management_exclusions ex WHERE ex.local_album_id = a.id) \
                    AND NOT EXISTS (SELECT 1 FROM library_album_takeovers tk WHERE tk.local_album_id = a.id AND tk.handed_back_at IS NULL) \
                    AND COALESCE(ats.track_count, 0) > 0 \
                    AND COALESCE(ats.unorganized_tracks, 1) = 0) AS is_organized, \
                   (rp.root_id IS NOT NULL AND COALESCE(rp.profile_id, '') <> '' \
                    AND NOT EXISTS (SELECT 1 FROM library_management_exclusions ex WHERE ex.local_album_id = a.id) \
                    AND NOT EXISTS (SELECT 1 FROM library_album_takeovers tk WHERE tk.local_album_id = a.id AND tk.handed_back_at IS NULL) \
                    AND COALESCE(ats.track_count, 0) > 0 \
                    AND COALESCE(ats.unmanaged_but_for_sources_tracks, 1) = 0 \
                    AND COALESCE(ats.managed_outcome_tracks, 0) > 0) AS is_managed_but_for_sources, \
                   (rp.root_id IS NOT NULL AND COALESCE(rp.profile_id, '') <> '' \
                    AND COALESCE(ats.stale_rule_tracks, 0) > 0) AS has_stale_rules \
            FROM local_albums a \
            LEFT JOIN root_pins rp ON rp.root_id = a.root_id \
            LEFT JOIN local_album_external_identities ae ON ae.local_album_id = a.id AND ae.provider = 'musicbrainz' \
            LEFT JOIN library_custom_edition_active c ON c.local_album_id = a.id \
            LEFT JOIN album_track_stats ats ON ats.album_id = a.id \
            WHERE " + (owned_album!("a")) + " \
        ), \
        album_states AS ( \
            SELECT f.*, \
                   (f.root_enabled = 1 AND NOT f.has_disabled_track AND NOT f.has_held_track AND (f.is_matched OR (f.is_custom AND NOT f.is_flagged)) AND NOT f.is_excluded AND NOT f.is_taken_over AND NOT f.is_organized AND NOT f.has_queue_error) AS base_actionable, \
                   (f.root_policy NOT IN ('local_metadata', 'excluded') AND NOT f.has_disallowed_root_track) AS sql_policy_allowed \
            FROM album_flags f \
        )";
    /// Pipeline counts per library root over live owned albums, computed
    /// strictly in SQLite without disk I/O. `?1` is a JSON array of root pin
    /// objects `{root_id, policy, enabled, has_rules, profile_id, profile_revisions, naming_revision, tagging_scripts_key}`.
    pub(super) OVERVIEW_ROOT_COUNTS = OVERVIEW_ALBUM_STATES + " SELECT root_id, \
               COUNT(*) AS total_albums, \
               COALESCE(SUM(CASE WHEN is_matched THEN 1 ELSE 0 END), 0) AS matched_albums, \
               COALESCE(SUM(CASE WHEN root_policy NOT IN ('local_metadata', 'excluded') AND (is_flagged OR is_looks_wrong OR has_pending_review) THEN 1 ELSE 0 END), 0) AS needs_identification_albums, \
               COALESCE(SUM(CASE WHEN is_organized THEN 1 ELSE 0 END), 0) AS organized_albums, \
               COALESCE(SUM(CASE WHEN base_actionable AND sql_policy_allowed AND has_stale_rules THEN 1 ELSE 0 END), 0) AS stale_rules_albums, \
               COALESCE(SUM(CASE WHEN base_actionable AND sql_policy_allowed AND NOT (is_managed_but_for_sources AND has_deferred_retry) THEN 1 ELSE 0 END), 0) AS waiting_clean_albums, \
               COALESCE(SUM(CASE WHEN root_enabled = 1 AND NOT is_excluded AND root_policy NOT IN ('local_metadata', 'excluded') AND (is_taken_over OR has_queue_error OR is_flagged) THEN 1 ELSE 0 END), 0) AS needs_call_albums, \
               COALESCE(SUM(CASE WHEN is_excluded THEN 1 ELSE 0 END), 0) AS excluded_albums \
        FROM album_states \
        GROUP BY root_id";
    /// Live owned albums that follow older rules than their root pins `?1`
    /// (see [`OVERVIEW_ROOT_COUNTS`]), with whether their own root policy
    /// allows organizing and whether any track sits under one of the ruled
    /// roots in `?2` (a JSON array of root ids).
    pub(super) OVERVIEW_STALE_RULES_ALBUMS = OVERVIEW_ALBUM_STATES + " SELECT album_id, sql_policy_allowed, \
        EXISTS (SELECT 1 FROM local_tracks rt WHERE rt.local_album_id = album_states.album_id \
          AND +rt.availability = 'indexed' \
          AND rt.root_id IN (SELECT value FROM json_each(?2))) AS touches_ruled_root \
        FROM album_states WHERE base_actionable AND has_stale_rules";
    /// Per-album overview flags for albums having at least one indexed track
    /// under any root in `?2` (JSON array of root ids carrying subfolder policy
    /// rules), used to adjust root-level policy counts via `Root::policy_for`.
    /// Never runs when no root has subfolder rules. The CROSS JOINs keep the
    /// listed roots and then the ruled albums outer, so tracks are read by
    /// root and by album, never walked across the whole library.
    pub(super) OVERVIEW_RULED_ALBUMS = "WITH ruled_albums AS ( \
            SELECT DISTINCT t.local_album_id AS album_id \
            FROM json_each(?2) r \
            CROSS JOIN local_tracks t \
            WHERE t.root_id = r.value \
              AND +t.availability = 'indexed' \
        ), \
        root_pins AS ( \
            SELECT json_extract(value, '$.root_id') AS root_id, \
                   json_extract(value, '$.policy') AS policy, \
                   COALESCE(json_extract(value, '$.enabled'), 1) AS root_enabled, \
                   COALESCE(json_extract(value, '$.has_rules'), 0) AS has_rules, \
                   json_extract(value, '$.profile_id') AS profile_id, \
                   json_extract(value, '$.profile_revisions') AS profile_revisions, \
                   json_extract(value, '$.naming_revision') AS naming_revision, \
                   COALESCE(json_extract(value, '$.tagging_scripts_key'), '') AS tagging_scripts_key \
            FROM json_each(?1) \
        ), \
        root_profile_revs AS ( \
            SELECT rp.root_id, pr.value AS profile_rev \
            FROM root_pins rp, json_each(rp.profile_revisions) pr \
        ), \
        job_root_scripts AS ( \
            SELECT js.job_id, \
                   rp.key AS root_id, \
                   json_extract(rp.value, '$.profile.id') AS profile_id, \
                   COALESCE( \
                       (SELECT group_concat(json_extract(ts.value, '$.id') || ':' || json_extract(ts.value, '$.revision'), char(10)) \
                        FROM (SELECT value FROM json_each(rp.value, '$.tagging_scripts') ORDER BY CAST(key AS INTEGER)) ts), \
                       '' \
                   ) AS tagging_scripts_key \
            FROM library_management_job_snapshots js, \
                 json_each(js.profile_snapshot_json, '$.root_profiles') rp \
            WHERE js.job_id IN ( \
                SELECT DISTINCT s.last_operation_job_id \
                FROM ruled_albums ra \
                JOIN local_tracks t ON t.local_album_id = ra.album_id AND +t.availability = 'indexed' \
                JOIN library_track_management_state s ON s.local_track_id = t.id \
                WHERE s.last_operation_job_id IS NOT NULL \
            ) \
        ), \
        job_profile_scripts AS ( \
            SELECT job_id, \
                   profile_id, \
                   MIN(tagging_scripts_key) AS tagging_scripts_key \
            FROM job_root_scripts \
            WHERE profile_id IS NOT NULL \
            GROUP BY job_id, profile_id \
        ), \
        job_scripts AS ( \
            SELECT js.job_id, \
                   COALESCE( \
                       (SELECT group_concat(json_extract(ts.value, '$.id') || ':' || json_extract(ts.value, '$.revision'), char(10)) \
                        FROM (SELECT value FROM json_each(js.profile_snapshot_json, '$.tagging_scripts') ORDER BY CAST(key AS INTEGER)) ts), \
                       '' \
                   ) AS tagging_scripts_key \
            FROM library_management_job_snapshots js \
            WHERE js.job_id IN ( \
                SELECT DISTINCT s.last_operation_job_id \
                FROM ruled_albums ra \
                JOIN local_tracks t ON t.local_album_id = ra.album_id AND +t.availability = 'indexed' \
                JOIN library_track_management_state s ON s.local_track_id = t.id \
                WHERE s.last_operation_job_id IS NOT NULL \
            ) \
        ), \
        album_track_stats AS ( \
            SELECT t.local_album_id AS album_id, \
                   COUNT(*) AS track_count, \
                   SUM(CASE WHEN COALESCE(s.last_outcome = 'succeeded' AND " + OVERVIEW_TRACK_PINS_MATCH + ", 0) = 0 THEN 1 ELSE 0 END) AS unorganized_tracks, \
                   SUM(CASE WHEN COALESCE(s.last_outcome IN ('succeeded', 'managed') AND " + OVERVIEW_TRACK_PINS_MATCH + ", 0) = 0 THEN 1 ELSE 0 END) AS unmanaged_but_for_sources_tracks, \
                   SUM(CASE WHEN s.last_outcome = 'managed' THEN 1 ELSE 0 END) AS managed_outcome_tracks, \
                   SUM(CASE WHEN EXISTS (SELECT 1 FROM library_scan_held_scopes h WHERE " + (held!("t", "h")) + ") THEN 1 ELSE 0 END) > 0 AS has_held_track, \
                   SUM(CASE WHEN rp.root_enabled = 0 THEN 1 ELSE 0 END) > 0 AS has_disabled_track, \
                   SUM(CASE WHEN rp.policy IN ('local_metadata', 'excluded') AND rp.has_rules = 0 THEN 1 ELSE 0 END) > 0 AS has_disallowed_root_track, \
                   SUM(CASE WHEN COALESCE(" + OVERVIEW_TRACK_STALE_RULES + ", 0) = 1 THEN 1 ELSE 0 END) AS stale_rule_tracks \
            FROM ruled_albums ra \
            CROSS JOIN local_tracks t ON t.local_album_id = ra.album_id AND +t.availability = 'indexed' \
            CROSS JOIN root_pins rp ON rp.root_id = t.root_id \
            JOIN local_albums a ON a.id = t.local_album_id AND " + (owned_album!("a")) + " \
            LEFT JOIN local_album_external_identities ae ON ae.local_album_id = a.id AND ae.provider = 'musicbrainz' \
            LEFT JOIN library_custom_edition_active c ON c.local_album_id = a.id \
            LEFT JOIN library_track_management_state s ON s.local_track_id = t.id \
            LEFT JOIN library_track_management_identity i ON i.local_track_id = t.id \
            LEFT JOIN local_track_external_identities te ON te.local_track_id = t.id AND te.provider = 'musicbrainz' \
            LEFT JOIN root_profile_revs rpr ON rpr.root_id = rp.root_id AND rpr.profile_rev = s.applied_profile_revision \
            LEFT JOIN job_scripts jsc ON jsc.job_id = s.last_operation_job_id \
            LEFT JOIN job_root_scripts jrs ON jrs.job_id = s.last_operation_job_id AND jrs.root_id = t.root_id \
            LEFT JOIN job_profile_scripts jps ON jps.job_id = s.last_operation_job_id AND jps.profile_id = s.applied_profile_id \
            GROUP BY t.local_album_id \
        ) \
        SELECT a.id AS album_id, \
               a.root_id AS root_id, \
               COALESCE(rp.policy, '') AS root_policy, \
               COALESCE(rp.root_enabled, 0) <> 0 AS root_enabled, \
               (ae.local_album_id IS NOT NULL AND " + (accepted!("ae")) + ") AS is_matched, \
               (" + (match_flagged!("a.id")) + ") AS is_flagged, \
               (c.manifest_id IS NOT NULL) AS is_custom, \
               EXISTS (SELECT 1 FROM library_album_looks_wrong lw WHERE lw.local_album_id = a.id) AS is_looks_wrong, \
               EXISTS (SELECT 1 FROM library_identify_reviews rv WHERE rv.local_album_id = a.id AND rv.state = 'pending') AS has_pending_review, \
               EXISTS (SELECT 1 FROM library_management_exclusions ex WHERE ex.local_album_id = a.id) AS is_excluded, \
               EXISTS (SELECT 1 FROM library_album_takeovers tk WHERE tk.local_album_id = a.id AND tk.handed_back_at IS NULL) AS is_taken_over, \
               EXISTS (SELECT 1 FROM library_management_automatic_queue q WHERE q.local_album_id = a.id AND q.last_reason_code IS NOT NULL AND q.last_reason_code <> 'SOURCES_DEFERRED') AS has_queue_error, \
               EXISTS (SELECT 1 FROM library_management_automatic_queue q WHERE q.local_album_id = a.id AND q.last_reason_code = 'SOURCES_DEFERRED') AS has_deferred_retry, \
               COALESCE(ats.has_held_track, 0) <> 0 AS has_held_track, \
               COALESCE(ats.has_disabled_track, 0) <> 0 AS has_disabled_track, \
               COALESCE(ats.has_disallowed_root_track, 0) <> 0 AS has_disallowed_root_track, \
               (rp.root_id IS NOT NULL AND COALESCE(rp.profile_id, '') <> '' \
                AND NOT EXISTS (SELECT 1 FROM library_management_exclusions ex WHERE ex.local_album_id = a.id) \
                AND NOT EXISTS (SELECT 1 FROM library_album_takeovers tk WHERE tk.local_album_id = a.id AND tk.handed_back_at IS NULL) \
                AND COALESCE(ats.track_count, 0) > 0 \
                AND COALESCE(ats.unorganized_tracks, 1) = 0) AS is_organized, \
               (rp.root_id IS NOT NULL AND COALESCE(rp.profile_id, '') <> '' \
                AND NOT EXISTS (SELECT 1 FROM library_management_exclusions ex WHERE ex.local_album_id = a.id) \
                AND NOT EXISTS (SELECT 1 FROM library_album_takeovers tk WHERE tk.local_album_id = a.id AND tk.handed_back_at IS NULL) \
                AND COALESCE(ats.track_count, 0) > 0 \
                AND COALESCE(ats.unmanaged_but_for_sources_tracks, 1) = 0 \
                AND COALESCE(ats.managed_outcome_tracks, 0) > 0) AS is_managed_but_for_sources, \
               (rp.root_id IS NOT NULL AND COALESCE(rp.profile_id, '') <> '' \
                AND COALESCE(ats.stale_rule_tracks, 0) > 0) AS has_stale_rules \
        FROM ruled_albums ra \
        CROSS JOIN local_albums a ON a.id = ra.album_id AND " + (owned_album!("a")) + " \
        LEFT JOIN root_pins rp ON rp.root_id = a.root_id \
        LEFT JOIN local_album_external_identities ae ON ae.local_album_id = a.id AND ae.provider = 'musicbrainz' \
        LEFT JOIN library_custom_edition_active c ON c.local_album_id = a.id \
        LEFT JOIN album_track_stats ats ON ats.album_id = a.id";
    /// Indexed track paths for every album touching any root in `?1` (JSON array
    /// of root ids carrying subfolder policy rules). The CROSS JOIN keeps the
    /// roots outer so their tracks are read by root.
    pub(super) OVERVIEW_RULED_ALBUM_TRACKS = "SELECT t.local_album_id AS album_id, t.root_id, t.relative_path \
        FROM local_tracks t \
        WHERE t.local_album_id IN ( \
            SELECT DISTINCT t2.local_album_id \
            FROM json_each(?1) r \
            CROSS JOIN local_tracks t2 \
            WHERE t2.root_id = r.value \
              AND +t2.availability = 'indexed' \
        ) \
          AND +t.availability = 'indexed' \
        ORDER BY t.local_album_id, t.id";
    /// Indexed track paths of the named albums `?1` (JSON array), reading only
    /// those albums' tracks by key (all their roots, so policy checks see
    /// unruled-root tracks too).
    pub(super) RULED_TRACKS_OF_ALBUMS = "SELECT t.local_album_id AS album_id, t.root_id, t.relative_path \
        FROM json_each(?1) a \
        CROSS JOIN local_tracks t ON t.local_album_id = a.value AND +t.availability = 'indexed' \
        ORDER BY t.local_album_id, t.id";
    /// Most recent active/running management job for the overview card.
    pub(super) OVERVIEW_ACTIVE_JOB = "SELECT j.id, s.mode, s.phase, j.state, j.expected_work_count, \
        j.completed_count, j.succeeded_count, j.failed_count, j.created_at, j.updated_at \
        FROM library_operation_jobs j \
        JOIN library_management_job_snapshots s ON s.job_id = j.id \
        WHERE j.kind = 'library_management' \
          AND j.state IN ('queued', 'running', 'paused') AND NOT (j.state = 'queued' AND s.phase = 'ready' AND s.staging_cursor IS NOT NULL) \
        ORDER BY j.created_at DESC, j.id DESC LIMIT 1";
    /// Single newest finished or ready manual apply/direct-apply job, scanned
    /// via `idx_library_operation_jobs_recent`.
    pub(super) OVERVIEW_LAST_DIRECT_RUN = "SELECT j.id, s.mode, s.phase, j.state, s.intent_json, \
        s.summary_json, s.preview_expires_at, j.updated_at, \
        (SELECT COUNT(*) FROM library_operation_work w WHERE w.job_id = j.id AND w.state = 'succeeded') AS written_albums, \
        (SELECT COUNT(*) FROM library_operation_work w WHERE w.job_id = j.id AND w.state = 'failed') AS failed_albums \
        FROM library_operation_jobs j \
        JOIN library_management_job_snapshots s ON s.job_id = j.id \
        WHERE j.kind = 'library_management' \
          AND s.origin = 'manual' \
          AND (s.mode = 'apply' OR COALESCE(json_extract(s.intent_json, '$.direct_apply'), 0) = 1) \
          AND j.state IN ('ready', 'succeeded', 'failed', 'stopped', 'cancelled') \
        ORDER BY j.created_at DESC, j.id DESC LIMIT 1";
    /// Recent completed apply jobs that still have at least one applied bundle
    /// not yet undone.
    pub(super) OVERVIEW_RECENT_UNDOABLE_APPLIES = "SELECT j.id, s.mode, s.profile_snapshot_json, \
        j.succeeded_count, j.row_revision, COALESCE(j.terminal_at, j.updated_at) AS completed_at \
        FROM library_operation_jobs j \
        JOIN library_management_job_snapshots s ON s.job_id = j.id \
        WHERE j.kind = 'library_management' \
          AND s.mode IN ('apply', 'automatic_apply') \
          AND s.phase = 'complete' \
          AND j.state IN ('succeeded', 'failed') \
          AND j.succeeded_count > 0 \
          AND EXISTS ( \
              SELECT 1 FROM library_operation_work aw \
              WHERE aw.job_id = j.id \
                AND aw.bundle_id IS NOT NULL \
                AND (aw.state = 'succeeded' \
                     OR EXISTS (SELECT 1 FROM library_publish_journal pj \
                         WHERE pj.bundle_id = aw.bundle_id \
                           AND pj.state IN ('committed', 'cleanup_pending', 'cleaned'))) \
                AND NOT EXISTS ( \
                    SELECT 1 FROM library_operation_work uw \
                    JOIN library_management_job_snapshots us ON us.job_id = uw.job_id \
                    WHERE us.linked_operation_job_id = j.id \
                      AND us.mode = 'undo' \
                      AND uw.state = 'succeeded' \
                      AND uw.ordinal = aw.ordinal \
                ) \
          ) \
        ORDER BY COALESCE(j.terminal_at, j.updated_at) DESC, j.id DESC LIMIT 5";
    /// Whether a planned item qualifies as worth-a-look risk: blocked/stale/warning,
    /// cross-root move, scrubbed raw tags, edition cover replacement, or artist/album mutation.
    pub(super) fragment ITEM_WORTH_A_LOOK = "(i.eligibility IN ('blocked', 'stale', 'warning') \
        OR (i.destination_root_id IS NOT NULL AND i.destination_root_id <> i.expected_root_id) \
        OR COALESCE(json_array_length(i.diff_json, '$.scrubbed_raw_tags'), 0) > 0 \
        OR EXISTS (SELECT 1 FROM json_each(i.desired_document_json, '$.plan.outputs') o \
            WHERE json_extract(o.value, '$.replaces') IS NOT NULL) \
        OR EXISTS (SELECT 1 FROM json_each(i.diff_json, '$.field_mutations') m \
            WHERE json_extract(m.value, '$.name') IN ('artist', 'album_artist', 'album')))";
    /// Keyset-paginated bundle ordinals for a preview's album view:
    /// `?1` job_id, `?2` after_bundle_ordinal, `?3` bucket, `?4` risk,
    /// `?5` root_id, `?6` change_kind, `?7` search LIKE pattern, `?8` limit+1.
    pub(super) PREVIEW_ALBUM_BUNDLES = "SELECT i.bundle_ordinal \
        FROM library_management_plan_items i \
        LEFT JOIN local_albums a ON a.id = i.local_album_id \
        WHERE i.job_id = ?1 \
          AND i.bundle_ordinal > ?2 \
          AND (?7 IS NULL OR (a.id IS NOT NULL AND (a.title_folded LIKE ?7 ESCAPE '\\' OR COALESCE(a.album_artist_name_folded, '') LIKE ?7 ESCAPE '\\'))) \
          AND (?9 IS NULL OR i.bundle_ordinal <> ?9 OR CASE WHEN ?10 = 1 THEN i.ordinal < ?11 ELSE i.ordinal >= ?11 END) \
        GROUP BY i.bundle_ordinal \
        HAVING (?3 IS NULL \
            OR (?3 = 'ready' AND SUM(CASE WHEN i.eligibility IN ('blocked', 'stale') THEN 1 ELSE 0 END) = 0 \
                AND SUM(CASE WHEN " + ITEM_CHANGES + " OR COALESCE(json_extract(i.desired_document_json, '$.recycle_incoming'), 0) = 1 THEN 1 ELSE 0 END) > 0) \
            OR (?3 = 'needs_call' AND SUM(CASE WHEN i.eligibility IN ('blocked', 'stale') THEN 1 ELSE 0 END) > 0) \
            OR (?3 = 'organized' AND SUM(CASE WHEN i.eligibility IN ('blocked', 'stale') THEN 1 ELSE 0 END) = 0 \
                AND SUM(CASE WHEN " + ITEM_CHANGES + " OR COALESCE(json_extract(i.desired_document_json, '$.recycle_incoming'), 0) = 1 THEN 1 ELSE 0 END) = 0)) \
          AND (?4 IS NULL \
            OR (?4 = 'worth_a_look' AND SUM(CASE WHEN " + ITEM_WORTH_A_LOOK + " THEN 1 ELSE 0 END) > 0) \
            OR (?4 = 'routine' AND SUM(CASE WHEN " + ITEM_WORTH_A_LOOK + " THEN 1 ELSE 0 END) = 0)) \
          AND (?5 IS NULL OR SUM(CASE WHEN i.expected_root_id = ?5 THEN 1 ELSE 0 END) > 0) \
          AND (?6 IS NULL \
            OR (?6 = 'no_change' AND SUM(CASE WHEN " + ITEM_CHANGES + " OR COALESCE(json_extract(i.desired_document_json, '$.recycle_incoming'), 0) = 1 THEN 1 ELSE 0 END) = 0) \
            OR (?6 <> 'no_change' AND SUM(CASE WHEN i.eligibility IN ('eligible', 'warning') AND ( \
                (?6 = 'tags' AND COALESCE(json_extract(i.diff_json, '$.tags_changed'), 0) = 1) \
                OR (?6 = 'path' AND COALESCE(json_extract(i.diff_json, '$.path_changed'), 0) = 1) \
                OR (?6 = 'sidecars' AND COALESCE(json_array_length(i.diff_json, '$.sidecars'), 0) > 0) \
                OR (?6 = 'artwork' AND (COALESCE(json_extract(i.diff_json, '$.artwork_changed'), 0) = 1 \
                    OR EXISTS (SELECT 1 FROM json_each(i.diff_json, '$.generated') g WHERE json_extract(g.value, '$.kind') = 'artwork') \
                    OR EXISTS (SELECT 1 FROM json_each(i.diff_json, '$.removed_generated') g WHERE json_extract(g.value, '$.kind') = 'artwork'))) \
                OR (?6 = 'lyrics' AND (EXISTS (SELECT 1 FROM json_each(i.diff_json, '$.generated') g WHERE json_extract(g.value, '$.kind') = 'lyrics') \
                    OR EXISTS (SELECT 1 FROM json_each(i.diff_json, '$.removed_generated') g WHERE json_extract(g.value, '$.kind') = 'lyrics') \
                    OR EXISTS (SELECT 1 FROM json_each(i.diff_json, '$.field_mutations') m WHERE json_extract(m.value, '$.name') = 'lyrics'))) \
                OR (?6 = 'replaygain' AND EXISTS (SELECT 1 FROM json_each(i.diff_json, '$.field_mutations') m WHERE substr(json_extract(m.value, '$.name'), 1, 11) = 'replaygain_')) \
            ) THEN 1 ELSE 0 END) > 0)) \
        ORDER BY i.bundle_ordinal \
        LIMIT ?8";
    /// Unfiltered album-bundle counts per review bucket for job `?1`.
    pub(super) PREVIEW_ALBUM_BUCKET_COUNTS = "SELECT \
        COALESCE(SUM(CASE WHEN blocked = 0 AND changed > 0 THEN 1 ELSE 0 END), 0) AS ready_count, \
        COALESCE(SUM(CASE WHEN blocked > 0 THEN 1 ELSE 0 END), 0) AS needs_call_count, \
        COALESCE(SUM(CASE WHEN blocked = 0 AND changed = 0 THEN 1 ELSE 0 END), 0) AS organized_count, \
        COALESCE(SUM(CASE WHEN blocked = 0 AND deferred > 0 THEN 1 ELSE 0 END), 0) AS deferred_count, \
        COALESCE(SUM(CASE WHEN stale > 0 THEN 1 ELSE 0 END), 0) AS stale_count, \
        COALESCE(SUM(CASE WHEN blocked = 0 AND changed = 0 AND deferred > 0 THEN 1 ELSE 0 END), 0) AS deferred_no_change_count \
        FROM ( \
            SELECT \
                SUM(CASE WHEN i.eligibility IN ('blocked', 'stale') THEN 1 ELSE 0 END) AS blocked, \
                SUM(CASE WHEN i.eligibility = 'stale' THEN 1 ELSE 0 END) AS stale, \
                SUM(CASE WHEN " + ITEM_CHANGES + " OR COALESCE(json_extract(i.desired_document_json, '$.recycle_incoming'), 0) = 1 THEN 1 ELSE 0 END) AS changed, \
                SUM(CASE WHEN COALESCE(json_array_length(i.diff_json, '$.deferred_sources'), 0) > 0 THEN 1 ELSE 0 END) AS deferred \
            FROM library_management_plan_items i \
            WHERE i.job_id = ?1 AND (?2 IS NULL OR i.bundle_ordinal <> ?2 OR CASE WHEN ?3 = 1 THEN i.ordinal < ?4 ELSE i.ordinal >= ?4 END) \
            GROUP BY i.bundle_ordinal \
        )";
    /// All plan items for a set of bundle ordinals (`?2` JSON array) with album display metadata.
    pub(super) PREVIEW_BUNDLES_ITEMS = "SELECT " + ITEM_COLUMNS + ", \
        a.title AS album_title, a.album_artist_name AS album_artist_name, a.year AS album_year, \
        EXISTS (SELECT 1 FROM local_album_artwork w WHERE w.local_album_id = a.id) AS has_cover \
        FROM library_management_plan_items i \
        LEFT JOIN local_albums a ON a.id = i.local_album_id \
        WHERE i.job_id = ?1 \
          AND i.bundle_ordinal IN (SELECT value FROM json_each(?2)) AND (?3 IS NULL OR i.bundle_ordinal <> ?3 OR CASE WHEN ?4 = 1 THEN i.ordinal < ?5 ELSE i.ordinal >= ?5 END) \
        ORDER BY i.bundle_ordinal, i.ordinal";
    /// Stored ReplayGain measurements matching current track stat revisions for album `?1`,
    /// with the size and modification time the scan read, to check against the live file.
    pub(super) ALBUM_STORED_LOUDNESS = "SELECT t.id, t.file_size_bytes, t.file_mtime_ns, \
        m.peak, m.blocks \
        FROM local_tracks t \
        JOIN library_loudness_measurements m \
          ON m.local_track_id = t.id AND m.stat_revision = t.stat_revision \
        WHERE t.local_album_id = ?1 AND +t.availability = 'indexed' \
          AND m.outcome = 'measured' AND m.peak IS NOT NULL AND m.blocks IS NOT NULL";
    /// Update `intent_json` on a management job snapshot.
    pub(super) SET_INTENT = "UPDATE library_management_job_snapshots SET intent_json = ?2, \
        updated_at = ?3, row_revision = row_revision + 1 WHERE job_id = ?1";
    /// Distinct roots holding indexed tracks for albums in JSON array `?1`.
    pub(super) DISTINCT_ROOTS_OF_ALBUMS = "SELECT DISTINCT root_id FROM local_tracks \
        WHERE local_album_id IN (SELECT value FROM json_each(?1)) AND +availability = 'indexed'";
    /// Distinct live albums whose work row in job `?1` failed.
    pub(super) FAILED_LIVE_ALBUMS = "SELECT DISTINCT p.local_album_id \
        FROM library_operation_work w \
        JOIN library_management_plan_items p ON p.job_id = w.job_id AND p.bundle_ordinal = w.ordinal \
        JOIN local_albums a ON a.id = p.local_album_id \
        WHERE w.job_id = ?1 AND w.state = 'failed' \
          AND p.local_album_id IS NOT NULL \
          AND " + (owned_album!("a")) + " \
        ORDER BY p.bundle_ordinal";
    /// Distinct live albums with at least one blocked or stale plan item in job `?1`.
    pub(super) BLOCKED_LIVE_ALBUMS = "SELECT DISTINCT p.local_album_id \
        FROM library_management_plan_items p \
        JOIN local_albums a ON a.id = p.local_album_id \
        WHERE p.job_id = ?1 \
          AND p.eligibility IN ('blocked', 'stale') \
          AND p.local_album_id IS NOT NULL \
          AND " + (owned_album!("a")) + " \
        ORDER BY p.bundle_ordinal";
    /// Batched Direct Organize eligibility for album ids in JSON array `?1`:
    /// returns every clean confirmed album together with whether it has a
    /// scheduled `SOURCES_DEFERRED` retry row.
    pub(super) ALBUM_CLEAN_CONFIRMED_BATCH = "SELECT a.id AS album_id, \
        EXISTS ( \
            SELECT 1 FROM library_management_automatic_queue q \
            WHERE q.local_album_id = a.id AND q.last_reason_code = 'SOURCES_DEFERRED' \
        ) AS has_deferred_retry \
        FROM json_each(?1) req \
        CROSS JOIN local_albums a ON a.id = req.value \
        LEFT JOIN local_album_external_identities e ON e.local_album_id = a.id AND e.provider = 'musicbrainz' \
        LEFT JOIN library_custom_edition_active c ON c.local_album_id = a.id \
        WHERE " + (owned_album!("a")) + " \
          AND ((e.local_album_id IS NOT NULL AND " + (accepted!("e")) + ") \
               OR (c.manifest_id IS NOT NULL AND NOT " + (match_flagged!("a.id")) + ")) \
          AND NOT EXISTS (SELECT 1 FROM library_management_exclusions ex WHERE ex.local_album_id = a.id) \
          AND NOT EXISTS (SELECT 1 FROM library_album_takeovers tk WHERE tk.local_album_id = a.id AND tk.handed_back_at IS NULL) \
          AND NOT EXISTS (SELECT 1 FROM library_management_automatic_queue q WHERE q.local_album_id = a.id AND q.last_reason_code IS NOT NULL AND q.last_reason_code <> 'SOURCES_DEFERRED')";
    /// Find the bundle ordinal for album `?2` inside preview `?1`.
    pub(super) FIND_ALBUM_BUNDLE = "SELECT MIN(bundle_ordinal) FROM library_management_plan_items \
        WHERE job_id = ?1 AND local_album_id = ?2";
    /// All plan items of other writable bundles in preview `?1` excluding bundle `?2`.
    pub(super) OTHER_WRITABLE_BUNDLE_ITEMS = "SELECT " + ITEM_COLUMNS + " \
        FROM library_management_plan_items i \
        LEFT JOIN local_albums a ON a.id = i.local_album_id \
        WHERE i.job_id = ?1 AND i.bundle_ordinal <> ?2 AND (?3 IS NULL OR i.bundle_ordinal <> ?3 OR CASE WHEN ?4 = 1 THEN i.ordinal < ?5 ELSE i.ordinal >= ?5 END) \
          AND i.eligibility IN ('eligible', 'warning') \
          AND NOT EXISTS ( \
              SELECT 1 FROM library_management_plan_items b \
              WHERE b.job_id = i.job_id AND b.bundle_ordinal = i.bundle_ordinal \
                AND (?3 IS NULL OR b.bundle_ordinal <> ?3 OR CASE WHEN ?4 = 1 THEN b.ordinal < ?5 ELSE b.ordinal >= ?5 END) \
                AND b.eligibility NOT IN ('eligible', 'warning') \
          ) \
        ORDER BY i.bundle_ordinal, i.ordinal";
    /// The items of every bundle job `?1` applies, bundle by bundle.
    pub(super) APPLIED_BUNDLE_ITEMS = "SELECT " + ITEM_COLUMNS + " \
        FROM library_management_plan_items i \
        LEFT JOIN local_albums a ON a.id = i.local_album_id \
        WHERE i.job_id = ?1 AND (?2 IS NULL OR i.bundle_ordinal <> ?2 OR CASE WHEN ?3 = 1 THEN i.ordinal < ?4 ELSE i.ordinal >= ?4 END) AND EXISTS (SELECT 1 FROM library_operation_work w \
          WHERE w.job_id = i.job_id AND w.ordinal = i.bundle_ordinal) \
        ORDER BY i.job_id, i.bundle_ordinal, i.ordinal";
    /// Highest ordinal currently used in preview `?1`, or -1 when empty.
    pub(super) MAX_PLAN_ORDINAL = "SELECT COALESCE(MAX(ordinal), -1) \
        FROM library_management_plan_items WHERE job_id = ?1";
    /// Update `summary_json` and bump `row_revision` on snapshot `?1`.
    pub(super) UPDATE_SNAPSHOT_SUMMARY = "UPDATE library_management_job_snapshots \
        SET summary_json = ?2, updated_at = ?3, row_revision = row_revision + 1 \
        WHERE job_id = ?1";
    /// Display metadata for album `?1`.
    pub(super) ALBUM_DISPLAY_META = "SELECT a.title, a.album_artist_name, a.year, \
        EXISTS (SELECT 1 FROM local_album_artwork w WHERE w.local_album_id = a.id) AS has_cover \
        FROM local_albums a WHERE a.id = ?1";
    /// Pick one live matched album for stateless draft preview, optionally restricted to root `?1`.
    pub(super) PICK_SAMPLE_MATCHED_ALBUM = "SELECT a.id, a.row_revision \
        FROM local_albums a \
        JOIN local_album_external_identities e ON e.local_album_id = a.id AND e.provider = 'musicbrainz' \
        WHERE " + (owned_album!("a")) + " \
          AND " + (accepted!("e")) + " \
          AND (?1 IS NULL OR a.root_id = ?1) \
        ORDER BY a.updated_at DESC, a.id LIMIT 1";
    /// Look up one live album by id `?1`.
    pub(super) ALBUM_BY_ID_IF_LIVE = "SELECT a.id, a.row_revision \
        FROM local_albums a WHERE a.id = ?1 AND " + (owned_album!("a"));
    /// Live albums in root `?1` with lightweight stratification signals for
    /// stateless activation sample-check preflight (strictly read-only).
    /// `?2` is profile_id, `?3` is JSON array of profile revisions,
    /// `?4` is naming_revision, `?5` is tagging_scripts_key.
    pub(super) ACTIVATION_PREFLIGHT_ALBUMS = "WITH profile_revs AS ( \
            SELECT value AS profile_rev FROM json_each(?3) \
        ), \
        job_root_scripts AS ( \
            SELECT js.job_id, \
                   rp.key AS root_id, \
                   json_extract(rp.value, '$.profile.id') AS profile_id, \
                   COALESCE( \
                       (SELECT group_concat(json_extract(ts.value, '$.id') || ':' || json_extract(ts.value, '$.revision'), char(10)) \
                        FROM (SELECT value FROM json_each(rp.value, '$.tagging_scripts') ORDER BY CAST(key AS INTEGER)) ts), \
                       '' \
                   ) AS tagging_scripts_key \
            FROM library_management_job_snapshots js, \
                 json_each(js.profile_snapshot_json, '$.root_profiles') rp \
            WHERE js.job_id IN ( \
                SELECT DISTINCT last_operation_job_id \
                FROM library_track_management_state \
                WHERE last_operation_job_id IS NOT NULL \
            ) \
        ), \
        job_profile_scripts AS ( \
            SELECT job_id, \
                   profile_id, \
                   MIN(tagging_scripts_key) AS tagging_scripts_key \
            FROM job_root_scripts \
            WHERE profile_id IS NOT NULL \
            GROUP BY job_id, profile_id \
        ), \
        job_scripts AS ( \
            SELECT js.job_id, \
                   COALESCE( \
                       (SELECT group_concat(json_extract(ts.value, '$.id') || ':' || json_extract(ts.value, '$.revision'), char(10)) \
                        FROM (SELECT value FROM json_each(js.profile_snapshot_json, '$.tagging_scripts') ORDER BY CAST(key AS INTEGER)) ts), \
                       '' \
                   ) AS tagging_scripts_key \
            FROM library_management_job_snapshots js \
            WHERE js.job_id IN ( \
                SELECT DISTINCT last_operation_job_id \
                FROM library_track_management_state \
                WHERE last_operation_job_id IS NOT NULL \
            ) \
        ) \
        SELECT a.id, a.row_revision, a.title, \
        a.album_artist_name, a.year, a.is_compilation, \
        EXISTS (SELECT 1 FROM local_album_artwork w WHERE w.local_album_id = a.id) AS has_cover, \
        COALESCE(MAX(t.disc_number), 1) AS max_disc, \
        COUNT(t.id) AS track_count, \
        (ae.local_album_id IS NOT NULL AND " + (accepted!("ae")) + ") AS is_matched, \
        (" + (match_flagged!("a.id")) + ") AS is_flagged, \
        " + (crate::match_flag_state!("a.id", "unconfirmed")) + " AS is_unconfirmed, \
        (c.manifest_id IS NOT NULL) AS is_custom, \
        EXISTS (SELECT 1 FROM library_management_exclusions ex WHERE ex.local_album_id = a.id) AS is_excluded, \
        EXISTS (SELECT 1 FROM library_album_takeovers tk WHERE tk.local_album_id = a.id AND tk.handed_back_at IS NULL) AS is_taken_over, \
        EXISTS (SELECT 1 FROM library_management_automatic_queue q WHERE q.local_album_id = a.id AND q.last_reason_code IS NOT NULL AND q.last_reason_code <> 'SOURCES_DEFERRED') AS has_queue_error, \
        (NOT EXISTS (SELECT 1 FROM library_management_exclusions ex WHERE ex.local_album_id = a.id) \
         AND NOT EXISTS (SELECT 1 FROM library_album_takeovers tk WHERE tk.local_album_id = a.id AND tk.handed_back_at IS NULL) \
         AND SUM(CASE WHEN COALESCE( \
             ?2 <> '' \
             AND s.last_outcome = 'succeeded' \
             AND s.applied_profile_id = ?2 \
             AND pr.profile_rev IS NOT NULL \
             AND s.applied_naming_script_revision = ?4 \
             AND jsc.job_id IS NOT NULL \
             AND COALESCE(jrs.tagging_scripts_key, jps.tagging_scripts_key, jsc.tagging_scripts_key) = ?5 \
             AND s.managed_root_id = t.root_id \
             AND i.applied_album_identity_revision = COALESCE(ae.row_revision, 0) \
             AND i.applied_track_identity_revision = COALESCE(te.row_revision, 0) \
             AND ( \
                 (ae.release_mbid IS NOT NULL AND i.applied_release_mbid = ae.release_mbid) \
                 OR (ae.release_mbid IS NULL AND c.manifest_id IS NOT NULL AND i.applied_release_mbid = 'custom:' || c.manifest_id) \
                 OR (ae.release_mbid IS NULL AND c.manifest_id IS NULL) \
             ) \
             AND ( \
                 (te.release_track_mbid IS NOT NULL AND i.applied_release_track_mbid = te.release_track_mbid) \
                 OR (te.release_track_mbid IS NULL AND c.manifest_id IS NOT NULL AND i.applied_release_track_mbid = 'custom:' || c.manifest_id) \
                 OR (te.release_track_mbid IS NULL AND c.manifest_id IS NULL) \
             ), \
             0 \
         ) = 1 THEN 1 ELSE 0 END) = COUNT(t.id)) AS is_organized \
        FROM local_albums a \
        JOIN local_tracks t ON t.local_album_id = a.id AND +t.availability = 'indexed' AND t.root_id = ?1 \
        LEFT JOIN local_album_external_identities ae ON ae.local_album_id = a.id AND ae.provider = 'musicbrainz' \
        LEFT JOIN library_custom_edition_active c ON c.local_album_id = a.id \
        LEFT JOIN library_track_management_state s ON s.local_track_id = t.id \
        LEFT JOIN library_track_management_identity i ON i.local_track_id = t.id \
        LEFT JOIN local_track_external_identities te ON te.local_track_id = t.id AND te.provider = 'musicbrainz' \
        LEFT JOIN profile_revs pr ON pr.profile_rev = s.applied_profile_revision \
        LEFT JOIN job_scripts jsc ON jsc.job_id = s.last_operation_job_id \
        LEFT JOIN job_root_scripts jrs ON jrs.job_id = s.last_operation_job_id AND jrs.root_id = t.root_id \
        LEFT JOIN job_profile_scripts jps ON jps.job_id = s.last_operation_job_id AND jps.profile_id = s.applied_profile_id \
        WHERE a.root_id = ?1 AND " + (owned_album!("a")) + " \
        GROUP BY a.id \
        ORDER BY a.id";
    /// Drop all track-level overrides for field `?2` on indexed tracks of album `?1`.
    pub(super) DROP_ALBUM_TRACK_OVERRIDES = "DELETE FROM library_management_overrides \
        WHERE subject_kind = 'track' \
          AND field_name = ?2 \
          AND local_track_id IN (SELECT id FROM local_tracks WHERE local_album_id = ?1)";
    /// Batched album-level overrides for album ids in JSON array `?1` (optionally filtered to field `?2`).
    pub(super) ALBUM_OVERRIDES_FOR_ALBUMS = "SELECT o.local_album_id, o.id, o.field_name, o.mode, o.value_json, o.row_revision \
        FROM json_each(?1) a \
        CROSS JOIN library_management_overrides o \
          ON o.local_album_id = a.value AND o.subject_kind = 'album' \
        WHERE (?2 IS NULL OR o.field_name = ?2) \
        ORDER BY o.local_album_id, o.field_name, o.id";
    /// Batched track-level overrides for explicit track ids in JSON array `?1`
    /// (includes non-indexed/moved tracks needed by undo and baseline restore).
    pub(super) TRACK_OVERRIDES_FOR_TRACKS = "SELECT o.local_track_id, o.id, o.field_name, o.mode, o.value_json, o.row_revision \
        FROM json_each(?1) t \
        CROSS JOIN library_management_overrides o \
          ON o.local_track_id = t.value AND o.subject_kind = 'track' \
        ORDER BY o.local_track_id, o.field_name, o.id";
    /// Batched track-level overrides for album ids in JSON array `?1` (optionally filtered to field `?2`).
    pub(super) ALBUM_TRACK_OVERRIDES_FOR_ALBUMS = "SELECT t.local_album_id, o.local_track_id, o.id, o.field_name, o.mode, o.value_json, o.row_revision \
        FROM json_each(?1) a \
        CROSS JOIN local_tracks t ON t.local_album_id = a.value AND +t.availability = 'indexed' \
        JOIN library_management_overrides o \
          ON o.local_track_id = t.id AND o.subject_kind = 'track' \
        WHERE (?2 IS NULL OR o.field_name = ?2) \
        ORDER BY t.local_album_id, t.id, o.field_name, o.id";
    /// Clean non-blocked bundles in job `?1` that planned zero file changes.
    pub(super) UNCHANGED_CLEAN_ALBUMS = "SELECT DISTINCT p.local_album_id \
        FROM library_management_plan_items p \
        WHERE p.job_id = ?1 \
          AND p.local_album_id IS NOT NULL \
          AND NOT EXISTS ( \
              SELECT 1 FROM library_management_plan_items b \
              WHERE b.job_id = p.job_id AND b.bundle_ordinal = p.bundle_ordinal \
                AND b.eligibility NOT IN ('eligible', 'warning') \
          ) \
          AND NOT EXISTS ( \
              SELECT 1 FROM library_management_plan_items b \
              WHERE b.job_id = p.job_id AND b.bundle_ordinal = p.bundle_ordinal \
                AND json_extract(b.desired_document_json, '$.plan') IS NOT NULL \
          ) \
        ORDER BY p.bundle_ordinal";
    /// Single live album header for the album genre editor.
    pub(super) GENRE_EDITOR_ALBUM = "SELECT a.id, a.row_revision, a.title, a.album_artist_id, \
        a.album_artist_name, a.year, a.root_id, \
        EXISTS (SELECT 1 FROM local_album_artwork w WHERE w.local_album_id = a.id) AS has_cover \
        FROM local_albums a \
        WHERE a.id = ?1 AND " + (owned_album!("a"));
    /// Live albums owned by album artist `?1` (uses `idx_local_albums_owned_leader`).
    pub(super) GENRE_EDITOR_ARTIST_ALBUMS = "SELECT a.id, a.row_revision, a.root_id \
        FROM local_albums a \
        WHERE a.album_artist_id = ?1 \
          AND a.retired_into_album_id IS NULL \
          AND a.has_indexed_track = 1 \
        ORDER BY a.title_folded ASC, a.id ASC";
    /// Bounded keyset chunk of live albums ordered by `(title_folded, id)` using `idx_local_albums_search`.
    /// `?1` cursor_title_folded, `?2` cursor_id, `?3` optional root_id, `?4` optional LIKE pattern, `?5` limit.
    pub(super) GENRE_QUEUE_ALBUM_CHUNK = "SELECT a.id, a.title, a.title_folded, a.album_artist_id, \
        a.album_artist_name, a.year, a.root_id, \
        EXISTS (SELECT 1 FROM local_album_artwork w WHERE w.local_album_id = a.id) AS has_cover \
        FROM local_albums a \
        WHERE a.title_folded >= ?1 \
          AND (a.title_folded > ?1 OR a.id > ?2) \
          AND +a.retired_into_album_id IS NULL \
          AND +a.has_indexed_track = 1 \
          AND (?3 IS NULL OR +a.root_id = ?3) \
          AND (?4 IS NULL OR a.title_folded LIKE ?4 ESCAPE '\\' OR COALESCE(a.album_artist_name_folded, '') LIKE ?4 ESCAPE '\\') \
        ORDER BY a.title_folded ASC, a.id ASC \
        LIMIT ?5";
    /// Batched indexed tracks and ordered genres for album ids in JSON array `?1`.
    pub(super) ALBUM_TRACK_GENRES_FOR_ALBUMS = "SELECT t.local_album_id, t.id AS local_track_id, \
        t.disc_number, t.track_number, t.title, t.root_id, t.relative_path, t.file_format, \
        g.position AS genre_position, g.name AS genre_name \
        FROM json_each(?1) a \
        CROSS JOIN local_tracks t ON t.local_album_id = a.value AND +t.availability = 'indexed' \
        LEFT JOIN local_track_genres g ON g.local_track_id = t.id \
        ORDER BY t.local_album_id, t.disc_number, t.track_number, t.id, g.position";
    /// Drop one field's kept value on a subject.
    family DROP_OVERRIDE = drop_override;
    /// Change one field's kept value when it differs, recording who.
    family CHANGE_OVERRIDE = change_override;
    /// Add one field's kept value, recording who.
    family ADD_OVERRIDE = add_override;
    /// Put one field's kept value back as a tag edit found it.
    family RESTORE_OVERRIDE = restore_override;
    /// Add back a kept value a tag edit dropped.
    family READD_OVERRIDE = readd_override;
    /// One album's work outcome.
    pub(super) row WorkOutcome for [WORK_RESULTS] {
        ordinal: i64,
        state: WorkState,
        failure_code: Option<String>,
        result_json: Option<String>,
        bundle_id: Option<String>,
    }
    pub(super) row BundleJournalState for [BUNDLE_JOURNAL_STATES] {
        bundle_id: String,
        track_id: Option<String>,
        state: String,
    }
    pub(super) row AutomaticDueRow for [AUTOMATIC_DUE] {
        local_album_id: String,
        attempts: i64,
        last_reason_code: Option<String>,
    }
    pub(super) row AppliedBundle for [APPLIED_BUNDLES] {
        ordinal: i64,
        bundle_id: String,
    }
    pub(super) row UndoCountsRow for [UNDO_COUNTS] {
        available: i64,
        expired: i64,
        first_expiry_day: Option<i64>,
    }
    pub(super) row HistoryUndoRow for [HISTORY_UNDO_AVAILABILITY] {
        job_id: String,
        available: i64,
        first_expiry_day: Option<i64>,
    }
    pub(super) row AlbumFile for [ALBUM_FILES] {
        id: String,
        root_id: String,
        relative_path: String,
        ingest_source: String,
        stat_revision: String,
    }
    pub(super) row SkippedRow for [AUTOMATIC_SKIPPED] {
        local_album_id: String,
        title: String,
        album_artist_name: Option<String>,
        reason_code: String,
        attempts: i64,
        queued_at: Millis,
    }
    pub(super) row CustomManifest for [ACTIVE_CUSTOM_EDITION] {
        id: String,
        release_group_mbid: String,
        album_title: String,
        album_artist_name: String,
        artist_mbid: Option<String>,
        album_metadata_json: String,
    }
    pub(super) row CustomTrack for [CUSTOM_EDITION_TRACKS] {
        local_track_id: String,
        title: String,
        artist_name: String,
        artist_mbid: Option<String>,
        disc_number: i64,
        track_number: i64,
        duration_seconds: Option<f64>,
        metadata_json: String,
        recording_mbid: Option<String>,
    }
    pub(super) row TrackPath for [ALBUM_TRACK_PATHS] {
        root_id: String,
        relative_path: String,
    }
    pub(super) row AlbumFolderArtwork for [ALBUM_FOLDER_ARTWORK] {
        version: i64,
        content_hash: String,
    }
    pub(super) row MatchGate for [MATCH_GATE] {
        state: String,
        reason_code: String,
    }
    pub(super) row OverrideRow for [OVERRIDES] {
        id: String,
        row_revision: i64,
        field_name: String,
        mode: String,
        value_json: String,
    }
    pub(super) row JournalStateCount for [JOURNAL_COUNTS_BY_STATE] {
        state: String,
        total: i64,
    }
    pub(super) row BundleResolution for [BUNDLE_RESOLUTION] {
        verified_files: i64,
        as_before_files: i64,
        empty_files: i64,
    }
    pub(super) row BaselinePurge for [PURGE_OF_IDEMPOTENCY_KEY] {
        impact_token: String,
        purged_baseline_count: i64,
        detached_reference_count: i64,
    }
    pub(super) row BlobSize for [BASELINE_BLOB_SIZES] {
        sha256: String,
        size: Option<i64>,
    }
    pub(super) row TrackRow for [TRACKS] {
        id: String,
        root_id: String,
        relative_path: String,
        title: String,
        artist_name: Option<String>,
        album_title: String,
        track_number: i64,
        disc_number: i64,
        file_format: String,
        bit_rate: Option<i64>,
        sample_rate: Option<i64>,
        bit_depth: Option<i64>,
    }
    pub(super) row WritableBundle for [WRITABLE_BUNDLES] {
        bundle_ordinal: i64,
        local_album_id: String,
        album_revision: i64,
    }
    pub(super) row RefreshJobs for [REFRESH_JOBS] {
        jellyfin_refresh_job_id: Option<i64>,
        plex_refresh_job_id: Option<i64>,
        navidrome_refresh_job_id: Option<i64>,
    }
    pub(super) row LiveUndo for [LIVE_UNDOS] {
        state: OperationState,
        phase: ManagementPhase,
    }
    pub(super) row TrackStateRow for [TRACK_STATE] {
        applied_profile_id: Option<String>,
        applied_profile_revision: Option<String>,
        applied_naming_script_revision: Option<String>,
        applied_override_revision: Option<String>,
        managed_root_id: Option<String>,
        last_outcome: Option<String>,
        last_managed_at: Option<Millis>,
        applied_album_identity_revision: Option<i64>,
        applied_track_identity_revision: Option<i64>,
        managed_path_revision: Option<String>,
        last_operation_job_id: Option<String>,
        applied_release_mbid: Option<String>,
        applied_release_track_mbid: Option<String>,
        applied_folder_artwork_hash: Option<String>,
    }
    pub(super) row EditSubject for [TRACK_TO_EDIT] {
        track_id: String,
        album_id: String,
        root_id: String,
        relative_path: String,
        track_revision: i64,
        album_revision: i64,
    }
    pub(super) row SavedOverride for [SAVED_OVERRIDES] {
        subject_kind: TagScope,
        field_name: String,
        id: String,
        mode: OverrideMode,
        row_revision: i64,
        value_json: String,
    }
    pub(super) row StateRevision for [STATE_REVISIONS_FOR_ALBUMS] {
        local_album_id: String,
        local_track_id: String,
        row_revision: i64,
    }
    pub(super) row TrackPlace for [ALBUM_INDEXED_TRACK_PLACES] {
        id: String,
        root_id: String,
        relative_path: String,
    }
    pub(super) row TakeoverCounts for [TAKEOVER_COUNTS] {
        total: i64,
        handing_back: i64,
    }
    pub(super) row WaitingTakeover for [WAITING_TAKEOVERS] {
        local_album_id: String,
        title: String,
        album_artist_name: Option<String>,
        cause: Cause,
        noticed_at: i64,
        hand_back_given_up: bool,
    }
    pub(super) row TrackAlbum for [TRACK_ALBUMS] {
        album_id: String,
        album_revision: i64,
        track_id: String,
    }
    pub(super) row SnapshotRow for [SNAPSHOT, HISTORY] {
        mode: String,
        origin: String,
        phase: ManagementPhase,
        selection_json: String,
        profile_revision: String,
        settings_revision: String,
        naming_revision: String,
        policy_revision: String,
        catalog_revision: i64,
        profile_snapshot_json: String,
        preview_created_at: Option<Millis>,
        preview_expires_at: Option<Millis>,
        target_root_id: Option<String>,
        linked_operation_job_id: Option<String>,
        intent_json: String,
        summary_json: String,
        idempotency_key: Option<String>,
        lease_expires_at: Option<Millis>,
        heartbeat_at: Option<Millis>,
        id: String,
        proposed_settings_revision: Option<String>,
        staging_cursor: Option<String>,
    }
    pub(super) row ItemRow for [
        ITEMS_PAGE,
        FAILED_ITEMS_PAGE,
        BUNDLE_ITEMS,
        BUNDLE_ITEMS_FOR_ORDINALS,
        OTHER_WRITABLE_BUNDLE_ITEMS,
        APPLIED_BUNDLE_ITEMS,
    ] {
        ordinal: i64,
        bundle_ordinal: i64,
        local_album_id: Option<String>,
        local_track_id: Option<String>,
        local_artist_id: Option<String>,
        expected_album_revision: Option<i64>,
        expected_root_id: String,
        expected_relative_path: String,
        destination_root_id: Option<String>,
        destination_relative_path: Option<String>,
        eligibility: Eligibility,
        estimated_temporary_bytes: i64,
        expected_file_fingerprint: String,
        desired_document_json: String,
        diff_json: String,
        capability_json: String,
        reason_code: Option<String>,
    }
    pub(super) row PreviewBundleItemRow for [PREVIEW_BUNDLES_ITEMS] {
        ordinal: i64,
        bundle_ordinal: i64,
        local_album_id: Option<String>,
        local_track_id: Option<String>,
        local_artist_id: Option<String>,
        expected_album_revision: Option<i64>,
        expected_root_id: String,
        expected_relative_path: String,
        destination_root_id: Option<String>,
        destination_relative_path: Option<String>,
        eligibility: Eligibility,
        estimated_temporary_bytes: i64,
        expected_file_fingerprint: String,
        desired_document_json: String,
        diff_json: String,
        capability_json: String,
        reason_code: Option<String>,
        album_title: Option<String>,
        album_artist_name: Option<String>,
        album_year: Option<i64>,
        has_cover: bool,
    }
    pub(super) row OverviewRootCountRow for [OVERVIEW_ROOT_COUNTS] {
        root_id: String,
        total_albums: i64,
        matched_albums: i64,
        needs_identification_albums: i64,
        organized_albums: i64,
        stale_rules_albums: i64,
        waiting_clean_albums: i64,
        needs_call_albums: i64,
        excluded_albums: i64,
    }
    pub(super) row OverviewRuledAlbumRow for [OVERVIEW_RULED_ALBUMS] {
        album_id: String,
        root_id: String,
        root_policy: String,
        root_enabled: bool,
        is_matched: bool,
        is_flagged: bool,
        is_custom: bool,
        is_looks_wrong: bool,
        has_pending_review: bool,
        is_excluded: bool,
        is_taken_over: bool,
        has_queue_error: bool,
        has_deferred_retry: bool,
        has_held_track: bool,
        has_disabled_track: bool,
        has_disallowed_root_track: bool,
        is_organized: bool,
        is_managed_but_for_sources: bool,
        has_stale_rules: bool,
    }
    pub(super) row OverviewStaleRulesAlbumRow for [OVERVIEW_STALE_RULES_ALBUMS] {
        album_id: String,
        sql_policy_allowed: bool,
        touches_ruled_root: bool,
    }
    pub(super) row OverviewRuledAlbumTrackRow for [
        OVERVIEW_RULED_ALBUM_TRACKS,
        RULED_TRACKS_OF_ALBUMS,
    ] {
        album_id: String,
        root_id: String,
        relative_path: String,
    }
    pub(super) row OverviewActiveJobRow for [OVERVIEW_ACTIVE_JOB] {
        id: String,
        mode: String,
        phase: ManagementPhase,
        state: OperationState,
        expected_work_count: i64,
        completed_count: i64,
        succeeded_count: i64,
        failed_count: i64,
        created_at: Millis,
        updated_at: Millis,
    }
    pub(super) row OverviewLastDirectRunRow for [OVERVIEW_LAST_DIRECT_RUN] {
        id: String,
        mode: String,
        phase: ManagementPhase,
        state: OperationState,
        intent_json: String,
        summary_json: String,
        preview_expires_at: Option<Millis>,
        updated_at: Millis,
        written_albums: i64,
        failed_albums: i64,
    }
    pub(super) row OverviewUndoableApplyRow for [OVERVIEW_RECENT_UNDOABLE_APPLIES] {
        id: String,
        mode: String,
        profile_snapshot_json: String,
        succeeded_count: i64,
        row_revision: i64,
        completed_at: Millis,
    }
    pub(super) row StoredLoudnessRow for [ALBUM_STORED_LOUDNESS] {
        id: String,
        file_size_bytes: i64,
        file_mtime_ns: i64,
        peak: f64,
        blocks: Vec<u8>,
    }
    pub(super) row AlbumDisplayMetaRow for [ALBUM_DISPLAY_META] {
        title: String,
        album_artist_name: Option<String>,
        year: Option<i64>,
        has_cover: bool,
    }
    pub(super) row AttentionBundleRow for [
        ATTENTION_BUNDLES,
        crate::publish::sql::RETRYING_BUNDLES,
    ] {
        bundle_id: String,
        file_count: i64,
        sample_paths: Option<String>,
        source_paths: Option<String>,
    }
    pub(super) row AlbumScopeRow for [
        ALBUMS_OF_ROOTS,
        ALBUMS_OF_IDS,
        ALBUMS_OF_ARTISTS,
        PICK_SAMPLE_MATCHED_ALBUM,
        ALBUM_BY_ID_IF_LIVE,
    ] {
        id: String,
        row_revision: i64,
    }
    pub(super) row FilteredAlbum for family [filtered_albums] {
        id: String,
        row_revision: i64,
    }
    pub(super) row LocalAlbumFacts for [LOCAL_ALBUM_FACTS] {
        title: String,
        album_artist_name: Option<String>,
        album_artist_sort_name: Option<String>,
        year: Option<i64>,
        original_release_date: Option<String>,
        is_compilation: bool,
    }
    pub(super) row LocalAlbumTrack for [LOCAL_ALBUM_TRACKS] {
        id: String,
        title: String,
        artist_name: Option<String>,
        artist_sort: Option<String>,
        disc_number: i64,
        track_number: i64,
        duration_seconds: Option<f64>,
        disc_subtitle: Option<String>,
    }
    pub(super) row LocalTrackTagRevision for [LOCAL_ALBUM_TAG_REVISIONS] {
        id: String,
        tag_revision: String,
    }
    pub(super) row LiveGenreCatalogAlbumRow for [LIVE_GENRE_CATALOG_ALBUMS, LIVE_GENRE_CATALOG_ALBUMS_ROOT] {
        folded_name: String,
        name: String,
        local_album_id: String,
        track_count: i64,
    }
    pub(super) row AlbumOverrideBatchRow for [ALBUM_OVERRIDES_FOR_ALBUMS] {
        local_album_id: String,
        id: String,
        field_name: String,
        mode: OverrideMode,
        value_json: String,
        row_revision: i64,
    }
    pub(super) row TrackOverrideBatchRow for [ALBUM_TRACK_OVERRIDES_FOR_ALBUMS] {
        local_album_id: String,
        local_track_id: String,
        id: String,
        field_name: String,
        mode: OverrideMode,
        value_json: String,
        row_revision: i64,
    }
    pub(super) row GenreEditorAlbumRow for [GENRE_EDITOR_ALBUM] {
        id: String,
        row_revision: i64,
        title: String,
        album_artist_id: Option<String>,
        album_artist_name: Option<String>,
        year: Option<i64>,
        root_id: String,
        has_cover: bool,
    }
    pub(super) row ArtistAlbumRow for [GENRE_EDITOR_ARTIST_ALBUMS] {
        id: String,
        row_revision: i64,
        root_id: String,
    }
    pub(super) row GenreQueueAlbumRow for [GENRE_QUEUE_ALBUM_CHUNK] {
        id: String,
        title: String,
        title_folded: String,
        album_artist_id: Option<String>,
        album_artist_name: Option<String>,
        year: Option<i64>,
        root_id: String,
        has_cover: bool,
    }
    pub(super) row AlbumTrackGenreRow for [ALBUM_TRACK_GENRES_FOR_ALBUMS] {
        local_album_id: String,
        local_track_id: String,
        disc_number: i64,
        track_number: i64,
        title: String,
        root_id: String,
        relative_path: String,
        file_format: String,
        genre_position: Option<i64>,
        genre_name: Option<String>,
    }
    pub(super) row AlbumTrackRow for [TRACKS_FOR_ALBUMS] {
        local_album_id: String,
        id: String,
        root_id: String,
        relative_path: String,
        title: String,
        artist_name: Option<String>,
        album_title: String,
        track_number: i64,
        disc_number: i64,
        file_format: String,
        bit_rate: Option<i64>,
        sample_rate: Option<i64>,
        bit_depth: Option<i64>,
    }
    pub(super) row CleanConfirmedRow for [ALBUM_CLEAN_CONFIRMED_BATCH] {
        album_id: String,
        has_deferred_retry: bool,
    }
    pub(super) row OrdinalOverrideRevisionsRow for [EDIT_OVERRIDE_REVISIONS_FOR_ORDINALS] {
        ordinal: i64,
        raw: Option<String>,
    }
    pub(super) row TrackOverrideByIdRow for [TRACK_OVERRIDES_FOR_TRACKS] {
        local_track_id: String,
        id: String,
        field_name: String,
        mode: OverrideMode,
        value_json: String,
        row_revision: i64,
    }
    pub(super) row ActivationPreflightAlbumRow for [ACTIVATION_PREFLIGHT_ALBUMS] {
        id: String,
        row_revision: i64,
        title: String,
        album_artist_name: Option<String>,
        year: Option<i64>,
        is_compilation: bool,
        has_cover: bool,
        max_disc: i64,
        track_count: i64,
        is_matched: bool,
        is_flagged: bool,
        is_unconfirmed: bool,
        is_custom: bool,
        is_excluded: bool,
        is_taken_over: bool,
        has_queue_error: bool,
        is_organized: bool,
    }
}

pub(super) fn filtered_albums(album_artist_only: bool) -> String {
    let artist_clause = if album_artist_only {
        "a.album_artist_id IN (SELECT value FROM json_each(?5))"
    } else {
        "(a.album_artist_id IN (SELECT value FROM json_each(?5)) \
         OR EXISTS (SELECT 1 FROM local_album_artists x WHERE x.local_album_id = a.id \
         AND x.local_artist_id IN (SELECT value FROM json_each(?5))))"
    };
    format!(
        "SELECT a.id, a.row_revision FROM local_albums a \
         WHERE EXISTS (SELECT 1 FROM local_tracks t WHERE t.local_album_id = a.id \
         AND t.availability = 'indexed') \
         AND (?1 IS NULL OR a.title_folded LIKE ?1 OR COALESCE(a.album_artist_name_folded, '') LIKE ?1) \
         AND (?2 IS NULL OR a.id IN ( \
             SELECT tg.local_album_id \
             FROM local_track_genres g \
             CROSS JOIN local_tracks tg ON tg.id = g.local_track_id AND tg.availability = 'indexed' \
             WHERE g.folded_name = ?2 \
         )) \
         AND (?3 IS NULL OR a.year >= ?3) AND (?4 IS NULL OR a.year <= ?4) \
         AND (json_array_length(?5) = 0 OR {artist_clause}) {ALBUM_ORDER}"
    )
}

pub(super) fn drop_override(subject: OverrideSubject) -> String {
    let (column, _) = subject.columns();
    format!(
        "DELETE FROM library_management_overrides WHERE subject_kind = ?1 \
                     AND {column} = ?2 AND field_name = ?3"
    )
}

pub(super) fn change_override(subject: OverrideSubject) -> String {
    let (column, _) = subject.columns();
    format!(
        "UPDATE library_management_overrides SET value_json = ?4, mode = ?5, \
                 actor_user_id = ?6, updated_at = ?7, row_revision = row_revision + 1 \
                 WHERE subject_kind = ?1 AND {column} = ?2 AND field_name = ?3 \
                 AND (value_json <> ?4 OR mode <> ?5)"
    )
}

pub(super) fn add_override(subject: OverrideSubject) -> String {
    let (column, table) = subject.columns();
    format!(
        "INSERT OR IGNORE INTO library_management_overrides (id, subject_kind, {column}, \
                 field_name, value_json, mode, actor_user_id, reason, subject_revision, \
                 created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'tag_editor', \
                 COALESCE((SELECT row_revision FROM {table} WHERE id = ?3), 1), ?8, ?8)"
    )
}

pub(super) fn restore_override(subject: OverrideSubject) -> String {
    let (column, _) = subject.columns();
    format!(
        "UPDATE library_management_overrides SET value_json = ?4, mode = ?5, \
                         updated_at = ?6, row_revision = row_revision + 1 \
                         WHERE subject_kind = ?1 AND {column} = ?2 AND field_name = ?3"
    )
}

pub(super) fn readd_override(subject: OverrideSubject) -> String {
    let (column, table) = subject.columns();
    format!(
        "INSERT OR IGNORE INTO library_management_overrides (id, subject_kind, \
                             {column}, field_name, value_json, mode, reason, subject_revision, \
                             created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'tag_editor', \
                             COALESCE((SELECT row_revision FROM {table} WHERE id = ?3), 1), ?7, ?7)"
    )
}
