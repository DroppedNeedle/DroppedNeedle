//! The SQL of the crate root files, and the one list of placeholders the
//! crate's family builders share.

use droppedneedle_kernel::db::statement::ListLen;
use droppedneedle_kernel::db::time::Millis;

droppedneedle_kernel::sql! {
    pub(super) RELEASE_GROUP_OF_ALBUM = "SELECT release_group_mbid FROM local_album_external_identities \
                 WHERE local_album_id = ?1 AND release_group_mbid IS NOT NULL LIMIT 1";
    pub(super) INDEXED_TRACK = "SELECT id, local_album_id, root_id, relative_path FROM local_tracks \
                     WHERE id = ?1 AND availability = 'indexed' \
                     AND (?2 IS NULL OR local_album_id = ?2)";
    pub(super) ALBUM_REVISIONS = "SELECT row_revision, listing_revision FROM local_albums \
                     WHERE id = ?1";
    pub(super) row AlbumRevisions for [ALBUM_REVISIONS] {
        row_revision: i64,
        listing_revision: i64,
    }
    pub(super) TRACK_ROW_REVISION = "SELECT row_revision FROM local_tracks WHERE id = ?1";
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
    pub(super) ALBUM_TRACKS = "SELECT id, local_album_id, root_id, relative_path FROM local_tracks \
                 WHERE local_album_id = ?1 AND availability = 'indexed' \
                 ORDER BY disc_number, track_number, id";
    /// One indexed track's file, as `INDEXED_TRACK` and `ALBUM_TRACKS` read it.
    pub(super) row IndexedTrackFile for [INDEXED_TRACK, ALBUM_TRACKS] {
        id: String,
        local_album_id: String,
        root_id: String,
        relative_path: String,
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
    /// Up to 500 terminal publish journal rows belonging to bundles created
    /// before `?1` where the entire bundle is settled (`cleaned` or
    /// `compensated`), contains no plugin-added/take-back rows (`add`/`delete`,
    /// whose take-back undo does not expire), has no unexpired undo snapshot
    /// at `?2`, no un-expired recycle-bin replacement on any row of the bundle,
    /// and no generated-output record.
    pub(super) PRUNE_PUBLISH_JOURNAL_CHUNK = "DELETE FROM library_publish_journal \
         WHERE id IN ( \
           SELECT j.id FROM library_publish_journal j \
           JOIN library_publish_operations o ON o.bundle_id = j.bundle_id \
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
               JOIN library_publish_replacements r ON r.journal_id = j3.id \
               WHERE j3.bundle_id = j.bundle_id \
                 AND r.recycled_at IS NOT NULL AND r.expired_at IS NULL \
             ) \
             AND NOT EXISTS ( \
               SELECT 1 FROM library_publish_outputs p \
               WHERE p.journal_id = j.id \
             ) \
           LIMIT 500 \
         )";
    /// Up to 500 publish operations created before `?1` that have no remaining
    /// journal rows, undo snapshots, operation blob references, or generated
    /// output records.
    pub(super) PRUNE_PUBLISH_OPERATIONS_CHUNK = "DELETE FROM library_publish_operations \
         WHERE bundle_id IN ( \
           SELECT o.bundle_id FROM library_publish_operations o \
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
           LIMIT 500 \
         )";
    /// Up to 500 terminal operation jobs finished before `?1` that are not
    /// referenced by a catalog action, track management state, unconsumed
    /// automatic edition undo, an unresolved publish bundle, or an unexpired
    /// publish undo snapshot at `?2`. Child work, snapshot, plan-item, repair,
    /// and idempotency rows cascade.
    pub(super) PRUNE_OPERATION_JOBS_CHUNK = "DELETE FROM library_operation_jobs \
         WHERE id IN ( \
           SELECT j.id FROM library_operation_jobs j \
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
           LIMIT 500 \
         )";
    /// Up to 500 identification attempts completed before `?1` that no current
    /// album, artist, or track external identity row references.
    pub(super) PRUNE_IDENTIFICATION_ATTEMPTS_CHUNK = "DELETE FROM library_identification_attempts \
         WHERE id IN ( \
           SELECT a.id FROM library_identification_attempts a \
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
           LIMIT 500 \
         )";
    /// Up to 100 expired metadata snapshots for `(provider = ?1, entity_kind = ?2)`
    /// with `expires_at < ?3` whose payload hash is not shared with any snapshot
    /// named by an album external identity or a pending (`?4`) identify review.
    pub(super) PRUNE_EXPIRED_METADATA_SNAPSHOTS_CHUNK = "DELETE FROM library_management_metadata_snapshots \
         WHERE rowid IN ( \
           SELECT rowid FROM library_management_metadata_snapshots \
           WHERE provider = ?1 AND entity_kind = ?2 AND expires_at < ?3 \
             AND payload_sha256 NOT IN ( \
               SELECT kept.payload_sha256 \
               FROM library_management_metadata_snapshots AS kept \
               WHERE kept.provider = ?1 AND kept.entity_kind = ?2 \
                 AND kept.entity_id IN ( \
                   SELECT lower(release_mbid) FROM local_album_external_identities \
                   WHERE lower(release_mbid) IS NOT NULL \
                   UNION \
                   SELECT lower(json_extract(candidate.value, '$.release_mbid')) \
                   FROM library_identify_reviews, json_each(candidates_json) AS candidate \
                   WHERE state = ?4 AND json_extract(candidate.value, '$.release_mbid') IS NOT NULL \
                 ) \
             ) \
           LIMIT 100 \
         )";
}

/// `?,?,?` for an `IN` list of `len` values.
pub(crate) fn marks(len: ListLen) -> String {
    vec!["?"; len.get()].join(",")
}
