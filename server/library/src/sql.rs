//! The SQL of the crate root files.

use droppedneedle_kernel::db::time::Millis;

droppedneedle_kernel::sql! {
    pub(super) RELEASE_GROUP_OF_ALBUM = "SELECT release_group_mbid FROM local_album_external_identities \
                 WHERE local_album_id = ?1 AND release_group_mbid IS NOT NULL LIMIT 1";
    pub(super) INDEXED_TRACK = "SELECT id, local_album_id, root_id, relative_path, row_revision \
                     FROM local_tracks \
                     WHERE id = ?1 AND availability = 'indexed' \
                     AND (?2 IS NULL OR local_album_id = ?2)";
    pub(super) ALBUM_REVISIONS = "SELECT row_revision, listing_revision FROM local_albums \
                     WHERE id = ?1";
    pub(super) row AlbumRevisions for [ALBUM_REVISIONS] {
        row_revision: i64,
        listing_revision: i64,
    }
    pub(super) TRACK_ROW_REVISION = "SELECT row_revision FROM local_tracks WHERE id = ?1";
    pub(super) TRACK_ROW_REVISION_AND_ALBUM = "SELECT row_revision, local_album_id \
                     FROM local_tracks WHERE id = ?1";
    pub(super) row TrackRevisionAndAlbum for [TRACK_ROW_REVISION_AND_ALBUM] {
        row_revision: i64,
        local_album_id: String,
    }
    pub(super) LIFT_EXCLUSION = "DELETE FROM library_management_exclusions \
                     WHERE local_album_id = ?1 AND row_revision = ?2 \
                     RETURNING reason, excluded_by_user_id, excluded_at, row_revision";
    pub(super) row LiftedExclusion for [LIFT_EXCLUSION] {
        reason: String,
        excluded_by_user_id: Option<String>,
        excluded_at: Millis,
        row_revision: i64,
    }
    pub(super) EXCLUSION_REVISION = "SELECT row_revision FROM library_management_exclusions \
                         WHERE local_album_id = ?1";
    pub(super) ALBUM_RETIRED_INTO = "SELECT retired_into_album_id FROM local_albums WHERE id = ?1";
    /// The album a release group (`?1`, any case) opens, as the pages do.
    pub(super) LIVE_ALBUM_OF_RELEASE_GROUP = (crate::copy_of_group!("= lower(?1)"));
    pub(super) ALBUM_TRACKS = "SELECT id, local_album_id, root_id, relative_path, row_revision \
                 FROM local_tracks \
                 WHERE local_album_id = ?1 AND availability = 'indexed' \
                 ORDER BY disc_number, track_number, id";
    /// One indexed track's file, as `INDEXED_TRACK` and `ALBUM_TRACKS` read it.
    pub(super) row IndexedTrackFile for [INDEXED_TRACK, ALBUM_TRACKS] {
        id: String,
        local_album_id: String,
        root_id: String,
        relative_path: String,
        row_revision: i64,
    }
    /// Whether any scan is active, queued, paused, or still owing end passes.
    pub(super) SCAN_ACTIVE_OR_FINISHING = "SELECT EXISTS(SELECT 1 FROM library_scan_runs \
                     WHERE state NOT IN ('completed','cancelled','superseded_policy_changed','failed') \
                     OR next_end_pass IS NOT NULL)";
    /// Up to `?3` indexed tracks belonging to removed root `?1` after
    /// `relative_path` cursor `?2`, in `(root_id, relative_path)` order.
    /// Unary `+` prevents SQLite from walking `idx_local_tracks_recent` on
    /// `availability` instead of seeking `sqlite_autoindex_local_tracks_2`.
    pub(super) REMOVED_ROOT_INDEXED_TRACK_IDS = "SELECT id, relative_path FROM local_tracks \
                     WHERE root_id = ?1 AND relative_path > ?2 AND +availability = 'indexed' \
                     ORDER BY relative_path LIMIT ?3";
    pub(super) row RemovedRootTrack for [REMOVED_ROOT_INDEXED_TRACK_IDS] {
        id: String,
        relative_path: String,
    }
    /// Mark one track (`?1`) missing at `?2`, keeping plays, ratings, favorites,
    /// and playlists intact while firing every read-model trigger.
    pub(super) MARK_REMOVED_ROOT_TRACK_MISSING = "UPDATE local_tracks \
                     SET availability = 'missing', missing_at = ?2, row_revision = row_revision + 1 \
                     WHERE id = ?1 AND availability = 'indexed'";
    /// Drop residual mass-missing holds for removed root `?1`.
    pub(super) DROP_ROOT_HELD_SCOPES = "DELETE FROM library_scan_held_scopes WHERE root_id = ?1";
    /// Drop unjudged-track marks for non-indexed tracks of removed root `?1`.
    /// Drives from `library_scan_unjudged_tracks` with PK seeks on `local_tracks`.
    pub(super) DROP_ROOT_UNJUDGED_NON_INDEXED = "DELETE FROM library_scan_unjudged_tracks \
                     WHERE EXISTS (SELECT 1 FROM local_tracks t \
                       WHERE t.id = library_scan_unjudged_tracks.local_track_id \
                         AND t.root_id = ?1 AND t.availability <> 'indexed')";
    /// Drop remembered sub-mounts for removed root `?1`.
    pub(super) DROP_ROOT_MOUNTS = "DELETE FROM library_scan_mounts WHERE root_id = ?1";
    /// Drop cached folder digests for removed root `?1`.
    pub(super) DROP_ROOT_FOLDER_DIGESTS = "DELETE FROM library_folder_digests WHERE root_id = ?1";
    /// Up to 500 terminal publish journal ids belonging to bundles created
    /// before `?1` eligible for pruning at `?2`, pre-read on `read_long`.
    /// Drives from `idx_library_publish_operations_created (created_at<?)` in
    /// every `stat1` mode via `CROSS JOIN`.
    pub(super) PUBLISH_JOURNAL_CANDIDATES = "SELECT j.id FROM library_publish_operations o \
         CROSS JOIN library_publish_journal j ON j.bundle_id = o.bundle_id \
         WHERE j.state IN ('cleaned', 'compensated') \
           AND o.created_at < ?1 \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_publish_journal j2 \
             WHERE j2.bundle_id = j.bundle_id \
               AND (j2.state NOT IN ('cleaned', 'compensated') \
                    OR j2.kind IN ('add', 'delete')) \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_publish_snapshots s \
             WHERE s.bundle_id = j.bundle_id AND s.expires_at > ?2 \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_publish_journal j3 \
             CROSS JOIN library_publish_replacements r ON r.journal_id = j3.id \
             WHERE j3.bundle_id = j.bundle_id \
               AND r.recycled_at IS NOT NULL AND r.expired_at IS NULL \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_publish_outputs p \
             WHERE p.journal_id = j.id \
           ) \
         LIMIT 500";
    /// Delete pre-read publish journal rows (`?1`, JSON array of ids),
    /// re-verifying bundle age (`?2`), settled state, undo snapshots (`?3`),
    /// recycle-bin replacements, and outputs by primary key.
    pub(super) DELETE_PUBLISH_JOURNAL_BY_IDS = "DELETE FROM library_publish_journal \
         WHERE id IN (SELECT value FROM json_each(?1)) \
           AND +state IN ('cleaned', 'compensated') \
           AND EXISTS ( \
             SELECT 1 FROM library_publish_operations o \
             WHERE o.bundle_id = library_publish_journal.bundle_id AND o.created_at < ?2 \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_publish_journal j2 \
             WHERE j2.bundle_id = library_publish_journal.bundle_id \
               AND (j2.state NOT IN ('cleaned', 'compensated') \
                    OR j2.kind IN ('add', 'delete')) \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_publish_snapshots s \
             WHERE s.bundle_id = library_publish_journal.bundle_id AND s.expires_at > ?3 \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_publish_journal j3 \
             CROSS JOIN library_publish_replacements r ON r.journal_id = j3.id \
             WHERE j3.bundle_id = library_publish_journal.bundle_id \
               AND r.recycled_at IS NOT NULL AND r.expired_at IS NULL \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_publish_outputs p \
             WHERE p.journal_id = library_publish_journal.id \
           )";
    /// Up to 500 publish operation bundle ids created before `?1` with no
    /// remaining journal, snapshot, blob ref, or output rows, pre-read on `read_long`.
    pub(super) PUBLISH_OPERATIONS_CANDIDATES = "SELECT o.bundle_id FROM library_publish_operations o \
         WHERE o.created_at < ?1 \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_publish_journal j WHERE j.bundle_id = o.bundle_id \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_publish_snapshots s WHERE s.bundle_id = o.bundle_id \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_publish_blob_refs r \
             WHERE r.owner_kind = 'operation' AND r.owner_id = o.bundle_id \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_publish_outputs p WHERE p.bundle_id = o.bundle_id \
           ) \
         LIMIT 500";
    /// Delete pre-read publish operations (`?1`, JSON array of bundle ids),
    /// re-verifying age (`?2`) and child absence by primary key.
    pub(super) DELETE_PUBLISH_OPERATIONS_BY_IDS = "DELETE FROM library_publish_operations \
         WHERE bundle_id IN (SELECT value FROM json_each(?1)) \
           AND +created_at < ?2 \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_publish_journal j \
             WHERE j.bundle_id = library_publish_operations.bundle_id \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_publish_snapshots s \
             WHERE s.bundle_id = library_publish_operations.bundle_id \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_publish_blob_refs r \
             WHERE r.owner_kind = 'operation' AND r.owner_id = library_publish_operations.bundle_id \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_publish_outputs p \
             WHERE p.bundle_id = library_publish_operations.bundle_id \
           )";
    /// Up to 500 terminal operation job ids finished before `?1` eligible for
    /// pruning at `?2`, pre-read on `read_long`.
    pub(super) OPERATION_JOBS_CANDIDATES = "SELECT j.id FROM library_operation_jobs j \
         WHERE j.state IN ('succeeded', 'failed', 'cancelled', 'stopped') \
           AND COALESCE(j.terminal_at, j.updated_at, j.created_at) < ?1 \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_catalog_actions a WHERE a.operation_job_id = j.id \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_track_management_state m WHERE m.last_operation_job_id = j.id \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_automatic_edition_undo u \
             WHERE u.job_id = j.id AND u.consumed_at IS NULL \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_operation_work w \
             JOIN library_publish_journal pj ON pj.bundle_id = w.bundle_id \
             WHERE w.job_id = j.id \
               AND pj.state NOT IN ('cleaned', 'compensated') \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_operation_work w \
             JOIN library_publish_snapshots s ON s.bundle_id = w.bundle_id \
             WHERE w.job_id = j.id AND s.expires_at > ?2 \
           ) \
         LIMIT 500";
    /// Delete pre-read terminal operation jobs (`?1`, JSON array of job ids),
    /// re-verifying terminal state, age (`?2`), and all undo/action references
    /// (`?3`) by primary key.
    pub(super) DELETE_OPERATION_JOBS_BY_IDS = "DELETE FROM library_operation_jobs \
         WHERE id IN (SELECT value FROM json_each(?1)) \
           AND +state IN ('succeeded', 'failed', 'cancelled', 'stopped') \
           AND COALESCE(terminal_at, updated_at, created_at) < ?2 \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_catalog_actions a WHERE a.operation_job_id = library_operation_jobs.id \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_track_management_state m \
             WHERE m.last_operation_job_id = library_operation_jobs.id \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_automatic_edition_undo u \
             WHERE u.job_id = library_operation_jobs.id AND u.consumed_at IS NULL \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_operation_work w \
             JOIN library_publish_journal pj ON pj.bundle_id = w.bundle_id \
             WHERE w.job_id = library_operation_jobs.id \
               AND pj.state NOT IN ('cleaned', 'compensated') \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_operation_work w \
             JOIN library_publish_snapshots s ON s.bundle_id = w.bundle_id \
             WHERE w.job_id = library_operation_jobs.id AND s.expires_at > ?3 \
           )";
    /// Up to 500 identification attempt ids completed before `?1` that no
    /// current external identity row references, pre-read on `read_long`.
    pub(super) IDENTIFICATION_ATTEMPTS_CANDIDATES = "SELECT a.id FROM library_identification_attempts a \
         WHERE a.completed_at < ?1 \
           AND NOT EXISTS ( \
             SELECT 1 FROM local_album_external_identities e WHERE e.attempt_id = a.id \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM local_artist_external_identities e WHERE e.attempt_id = a.id \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM local_track_external_identities e WHERE e.attempt_id = a.id \
           ) \
         LIMIT 500";
    /// Delete pre-read identification attempt ids (`?1`, JSON array),
    /// re-verifying age (`?2`) and identity references by primary key.
    pub(super) DELETE_IDENTIFICATION_ATTEMPTS_BY_IDS = "DELETE FROM library_identification_attempts \
         WHERE id IN (SELECT value FROM json_each(?1)) \
           AND +completed_at < ?2 \
           AND NOT EXISTS ( \
             SELECT 1 FROM local_album_external_identities e \
             WHERE e.attempt_id = library_identification_attempts.id \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM local_artist_external_identities e \
             WHERE e.attempt_id = library_identification_attempts.id \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM local_track_external_identities e \
             WHERE e.attempt_id = library_identification_attempts.id \
           )";
    /// Highest rowid in `library_management_metadata_snapshots` at the start
    /// of a retention sweep, used to guard against newly inserted snapshots
    /// sharing a candidate's `payload_sha256`.
    pub(super) METADATA_SNAPSHOT_MAX_ROWID = "SELECT COALESCE(MAX(rowid), 0) \
         FROM library_management_metadata_snapshots";
    /// Expired metadata snapshot `(rowid, payload_sha256)` candidates for
    /// `(provider = ?1, entity_kind = ?2)` with `expires_at < ?3` whose
    /// payload hash is not shared with any snapshot referenced by an album
    /// external identity or pending (`?4`) identify review. Uses covering
    /// index `idx_management_metadata_provider_kind_expiry` and computes
    /// `kept_hashes` once per sweep on `read_long`.
    pub(super) EXPIRED_METADATA_SNAPSHOT_CANDIDATES = "WITH kept_entities AS ( \
           SELECT lower(release_mbid) AS entity_id \
           FROM local_album_external_identities \
           WHERE lower(release_mbid) IS NOT NULL \
           UNION \
           SELECT lower(json_extract(candidate.value, '$.release_mbid')) AS entity_id \
           FROM library_identify_reviews, json_each(candidates_json) AS candidate \
           WHERE state = ?4 AND json_extract(candidate.value, '$.release_mbid') IS NOT NULL \
         ), \
         kept_hashes AS ( \
           SELECT DISTINCT kept.payload_sha256 \
           FROM kept_entities ke \
           CROSS JOIN library_management_metadata_snapshots kept \
             ON kept.provider = ?1 AND kept.entity_kind = ?2 AND kept.entity_id = ke.entity_id \
         ) \
         SELECT m.rowid AS rowid, m.payload_sha256 AS payload_sha256 \
         FROM library_management_metadata_snapshots m \
         WHERE m.provider = ?1 AND m.entity_kind = ?2 AND m.expires_at < ?3 \
           AND m.payload_sha256 NOT IN (SELECT payload_sha256 FROM kept_hashes)";
    pub(super) row ExpiredSnapshotCandidate for [EXPIRED_METADATA_SNAPSHOT_CANDIDATES] {
        rowid: i64,
        payload_sha256: String,
    }
    /// All `(payload_sha256, entity_id)` pairs at `rowid <= ?3` for
    /// `(provider, entity_kind)`, walked once on `read_long` via the covering
    /// unique index only when expired candidates exist and filtered in Rust
    /// against candidate hashes so TOCTOU re-checks catch concurrent
    /// references to merged-ID siblings.
    pub(super) METADATA_SNAPSHOT_SIBLING_ENTITIES = "SELECT payload_sha256, entity_id \
         FROM library_management_metadata_snapshots \
         WHERE provider = ?1 AND entity_kind = ?2 \
           AND rowid <= ?3";
    pub(super) row SnapshotSiblingEntity for [METADATA_SNAPSHOT_SIBLING_ENTITIES] {
        payload_sha256: String,
        entity_id: String,
    }
    /// Delete up to 100 pre-read expired metadata snapshots by `rowid` (`?1`,
    /// JSON array), re-verifying provider (`?2`), entity_kind (`?3`), expiry
    /// (`?4`), sibling references (`?6` JSON array of `[sha256, lower_entity_id]`,
    /// pending review state `?5`), and absence of any newly inserted snapshot
    /// (`rowid > ?7`) sharing `payload_sha256`.
    pub(super) DELETE_EXPIRED_METADATA_SNAPSHOTS_BY_ROWIDS = "DELETE FROM library_management_metadata_snapshots \
         WHERE rowid IN (SELECT value FROM json_each(?1)) \
           AND +provider = ?2 AND +entity_kind = ?3 AND +expires_at < ?4 \
           AND NOT EXISTS ( \
             SELECT 1 FROM json_each(?6) sib \
             WHERE json_extract(sib.value, '$[0]') = library_management_metadata_snapshots.payload_sha256 \
               AND ( \
                 EXISTS ( \
                   SELECT 1 FROM local_album_external_identities e \
                   WHERE lower(e.release_mbid) = json_extract(sib.value, '$[1]') \
                 ) \
                 OR EXISTS ( \
                   SELECT 1 FROM library_identify_reviews r, json_each(r.candidates_json) c \
                   WHERE r.state = ?5 \
                     AND lower(json_extract(c.value, '$.release_mbid')) = json_extract(sib.value, '$[1]') \
                 ) \
               ) \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM library_management_metadata_snapshots ns \
             WHERE ns.rowid > ?7 \
               AND +ns.provider = ?2 AND +ns.entity_kind = ?3 \
               AND +ns.payload_sha256 = library_management_metadata_snapshots.payload_sha256 \
           )";
}
