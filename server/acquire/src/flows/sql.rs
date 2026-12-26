//! The flows' statements: the upgrade worklist's reads of the library and
//! the download tasks, and the admin directory.

use droppedneedle_catalog::made_by_app;
use droppedneedle_kernel::db::statement::ListLen;
use droppedneedle_library::{all_owners, copy_of_group, match_flagged, recording_mbid};

use crate::landing::sql::OWNED_TRACKS_FROM;

droppedneedle_kernel::sql! {
    /// Release groups whose worst indexed file sits below tier rank `?1`,
    /// aggregated in SQL so only unmet albums leave the database. Matches
    /// `landing::quality::tier_for` and `TIER_KEYS_WORST_FIRST` ranks (`0..=4`).
    pub(crate) CUTOFF_UNMET = "SELECT o.group_mbid, \
             b.title, b.album_artist_name, b.year, ae.provider_artist_id, \
             COUNT(*) AS track_count, \
             MIN(CASE \
               WHEN lower(t.file_format) IN ('flac', 'wav', 'ape', 'wv') THEN 4 \
               WHEN lower(t.file_format) IN ('m4a', 'mp4', 'm4b') AND t.bit_depth BETWEEN 0 AND 255 THEN 4 \
               WHEN t.bit_rate BETWEEN 320 AND 4294967295 THEN 3 \
               WHEN t.bit_rate BETWEEN 256 AND 319 THEN 2 \
               WHEN t.bit_rate BETWEEN 192 AND 255 THEN 1 \
               ELSE 0 \
             END) AS worst_rank \
         FROM (" + (all_owners!()) + ") o \
         JOIN local_tracks t ON t.local_album_id = o.album_id \
         JOIN local_albums b ON b.id = o.album_id \
         LEFT JOIN local_artist_external_identities ae \
           ON ae.local_artist_id = b.album_artist_id \
         WHERE +t.availability = 'indexed' \
         GROUP BY o.group_mbid \
         HAVING worst_rank < ?1";
    /// Groups whose copy, the one the group opens, carries a match flag and
    /// owns the group: an upgrade would land there and be held, so the
    /// automatic sweep leaves them to a person.
    pub(crate) FLAGGED_GROUPS = "SELECT DISTINCT o.group_mbid FROM ("
        + (all_owners!()) + ") o \
         WHERE " + (match_flagged!("o.album_id")) + " \
         AND o.album_id = (" + (copy_of_group!("= o.group_mbid")) + ")";
    /// The quality facts of the library's tracks of release group `?1`.
    pub(crate) GROUP_TRACK_QUALITY = "SELECT t.file_format, t.bit_rate, t.bit_depth "
        + OWNED_TRACKS_FROM;
    /// The quality facts of the library's tracks of recording `?1`. The
    /// `t.id IN` list names every track either id could match, through the
    /// lowered-id indexes, so the tracks are reached by key.
    pub(crate) RECORDING_TRACK_QUALITY = "SELECT t.file_format, t.bit_rate, t.bit_depth \
         FROM local_tracks t \
         JOIN local_albums b ON b.id = t.local_album_id AND b.retired_into_album_id IS NULL \
         LEFT JOIN local_track_external_identities ti ON ti.local_track_id = t.id \
         WHERE t.availability = 'indexed' \
           AND t.id IN (SELECT local_track_id FROM local_track_external_identities \
               WHERE lower(recording_mbid) = ?1 \
             UNION ALL SELECT id FROM local_tracks \
               WHERE embedded_recording_mbid IS NOT NULL \
                 AND lower(embedded_recording_mbid) = ?1) \
           AND lower(COALESCE(" + (recording_mbid!("ti", "t")) + ", '')) = ?1";
    /// The quality facts of several tracks: `(id, format, bitrate, depth)`.
    family TRACK_QUALITY_IN = track_quality_in;
    /// Finished upgrade tasks by album, newest first within one:
    /// `(group, status, finished at)`.
    pub(crate) UPGRADE_HISTORY = "SELECT lower(release_group_mbid), status, \
             COALESCE(completed_at, cancelled_at, updated_at) / 1000 \
         FROM download_tasks \
         WHERE origin = 'upgrade' AND release_group_mbid <> '' \
           AND status IN ('completed', 'partial', 'failed', 'cancelled') \
         ORDER BY 1, created_at DESC, rowid DESC";
    /// When the newest upgrade task was made.
    pub(crate) NEWEST_UPGRADE = "SELECT max(created_at) / 1000 FROM download_tasks \
         WHERE origin = 'upgrade'";
    /// The oldest admin.
    pub(crate) OLDEST_ADMIN = "SELECT id FROM auth_users WHERE role = 'admin' \
         ORDER BY created_at, id LIMIT 1";
    /// Up to 500 follow new-release feed rows discovered before `?1` (unix ms).
    pub(crate) PRUNE_NEW_RELEASE_FEED_CHUNK = "DELETE FROM acquire_new_release_feed \
         WHERE release_group_mbid_lower IN ( \
           SELECT release_group_mbid_lower FROM acquire_new_release_feed \
           WHERE discovered_at < ?1 \
           LIMIT 500 \
         )";
    /// Up to 500 terminal drop-import jobs created before `?1` (unix ms) whose
    /// items are all settled and not referenced by an open held entry. Child
    /// `drop_import_items` rows cascade.
    pub(crate) PRUNE_DROP_IMPORT_JOBS_CHUNK = "DELETE FROM drop_import_jobs \
         WHERE id IN ( \
           SELECT j.id FROM drop_import_jobs j \
           WHERE j.status IN ('completed', 'failed') \
             AND j.created_at < ?1 \
             AND NOT EXISTS ( \
               SELECT 1 FROM drop_import_items i \
               WHERE i.job_id = j.id \
                 AND (i.status IN ('processing', 'needs_review') \
                      OR EXISTS ( \
                        SELECT 1 FROM acquire_held_entries e \
                        WHERE e.drop_item_id = i.id AND e.state IN ('held', 'placing') \
                      )) \
             ) \
           LIMIT 500 \
         )";

    /// Which of songs `?1` (a JSON list) something but a library keeps at
    /// `?2` (unix seconds): a playlist a person made, a share that still
    /// runs, or an ask for the song or its album.
    pub(crate) KEPT_SONGS = "SELECT t.id FROM json_each(?1) j \
         JOIN local_tracks t ON t.id = j.value \
         LEFT JOIN local_track_external_identities ti ON ti.local_track_id = t.id \
         LEFT JOIN local_album_external_identities ai ON ai.local_album_id = t.local_album_id \
         WHERE EXISTS (SELECT 1 FROM catalog_playlist_tracks e \
             JOIN catalog_playlists p ON p.id = e.playlist_id \
             WHERE e.library_file_id = t.id AND NOT " + (made_by_app!("p")) + ") \
           OR EXISTS (SELECT 1 FROM compat_share_tracks f \
             JOIN compat_shares s ON s.id = f.share_id \
             WHERE f.file_id = t.id AND s.expires_at > ?2) \
           OR EXISTS (SELECT 1 FROM acquire_album_waits w \
             WHERE w.request_key IN (lower(ai.release_group_mbid), \
               'track:' || lower(" + (recording_mbid!("ti", "t")) + ")))";
    /// Songs outside `?1` (a JSON list) are no longer unheld.
    pub(crate) FORGET_UNHELD = "DELETE FROM acquire_unheld_songs \
         WHERE local_track_id NOT IN (SELECT value FROM json_each(?1))";
    /// Songs `?1` (a JSON list) are unheld from `?2` on, or since before.
    pub(crate) NOTE_UNHELD = "INSERT INTO acquire_unheld_songs (local_track_id, unheld_since) \
         SELECT value, ?2 FROM json_each(?1) WHERE true ON CONFLICT DO NOTHING";
    /// The songs unheld since `?1` or before, album by album, longest first.
    pub(crate) UNHELD_SINCE = "SELECT t.local_album_id, t.id FROM acquire_unheld_songs u \
         CROSS JOIN local_tracks t ON t.id = u.local_track_id WHERE u.unheld_since <= ?1 \
         ORDER BY min(u.unheld_since) OVER (PARTITION BY t.local_album_id), t.local_album_id, t.id";

    pub(crate) row CutoffUnmetRow for [CUTOFF_UNMET] {
        group_mbid: String,
        title: String,
        album_artist_name: Option<String>,
        year: Option<i64>,
        provider_artist_id: Option<String>,
        track_count: i64,
        worst_rank: i64,
    }
}

/// The quality facts of `tracks` tracks: `(id, format, bitrate, depth)`.
pub(crate) fn track_quality_in(tracks: ListLen) -> String {
    format!(
        "SELECT id, file_format, bit_rate, bit_depth FROM local_tracks WHERE id IN ({})",
        vec!["?"; tracks.get()].join(",")
    )
}
