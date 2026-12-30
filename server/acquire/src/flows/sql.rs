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
         FROM download_tasks INDEXED BY idx_download_tasks_upgrade_created \
         WHERE origin = 'upgrade' AND release_group_mbid <> '' \
           AND status IN ('completed', 'partial', 'failed', 'cancelled') \
         ORDER BY 1, created_at DESC, rowid DESC";
    /// When the newest upgrade task was made.
    pub(crate) NEWEST_UPGRADE = "SELECT max(created_at) / 1000 FROM download_tasks \
         INDEXED BY idx_download_tasks_upgrade_created \
         WHERE origin = 'upgrade'";
    /// The oldest admin.
    pub(crate) OLDEST_ADMIN = "SELECT id FROM auth_users WHERE role = 'admin' \
         ORDER BY created_at, id LIMIT 1";
    /// Up to 500 follow new-release feed ids discovered before `?1` (unix ms)
    /// whose release date is undated or already on/before `?2` (UTC `YYYY-MM-DD`),
    /// pre-read on `read_long` before taking the writer lane.
    pub(crate) NEW_RELEASE_FEED_CANDIDATES = "SELECT release_group_mbid_lower \
         FROM acquire_new_release_feed \
         WHERE discovered_at < ?1 \
           AND (first_release_date IS NULL OR first_release_date <= ?2) \
         LIMIT 500";
    /// Delete pre-read new-release feed rows (`?1`, JSON array of primary keys),
    /// re-verifying `discovered_at < ?2` and non-future release date (`?3`) by
    /// primary key.
    pub(crate) DELETE_NEW_RELEASE_FEED_BY_IDS = "DELETE FROM acquire_new_release_feed \
         WHERE release_group_mbid_lower IN (SELECT value FROM json_each(?1)) \
           AND +discovered_at < ?2 \
           AND (first_release_date IS NULL OR first_release_date <= ?3)";
    /// Up to 500 terminal drop-import job ids created before `?1` (unix ms)
    /// whose items are all settled and not referenced by an open held entry,
    /// pre-read on `read_long`.
    pub(crate) DROP_IMPORT_JOB_CANDIDATES = "SELECT j.id FROM drop_import_jobs j \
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
         LIMIT 500";
    /// Delete pre-read drop-import job ids (`?1`, JSON array), re-verifying
    /// status, age (`?2`), and settled/unheld items by primary key. Child
    /// `drop_import_items` rows cascade.
    pub(crate) DELETE_DROP_IMPORT_JOBS_BY_IDS = "DELETE FROM drop_import_jobs \
         WHERE id IN (SELECT value FROM json_each(?1)) \
           AND +status IN ('completed', 'failed') \
           AND +created_at < ?2 \
           AND NOT EXISTS ( \
             SELECT 1 FROM drop_import_items i \
             WHERE i.job_id = drop_import_jobs.id \
               AND (i.status IN ('processing', 'needs_review') \
                    OR EXISTS ( \
                      SELECT 1 FROM acquire_held_entries e \
                      WHERE e.drop_item_id = i.id AND e.state IN ('held', 'placing') \
                    )) \
           )";

    pub(crate) row CutoffUnmetRow for [CUTOFF_UNMET] {
        group_mbid: String,
        title: String,
        album_artist_name: Option<String>,
        year: Option<i64>,
        provider_artist_id: Option<String>,
        track_count: i64,
        worst_rank: i64,
    }
    /// Subset of track ids `?1` (JSON array, <= 500) protected by something
    /// outside per-person libraries at `?2` (unix milliseconds): user-authored
    /// playlists (including direct and aliased v2 `source_type = 'local'`
    /// entries without a `library_file_id`, excluding app-generated Weekly
    /// Mix, rotation lists, and Discover app lists), non-expired share links
    /// (direct or via track aliases), live Jams (direct or via track aliases),
    /// open `acquire_album_waits` (album or single track), or active
    /// `wanted_watches`.
    pub(crate) KEPT_SONGS = "SELECT t.id FROM json_each(?1) j \
        CROSS JOIN local_tracks t ON t.id = j.value \
        LEFT JOIN local_track_external_identities ti \
          ON ti.local_track_id = t.id AND ti.provider = 'musicbrainz' \
        LEFT JOIN local_album_external_identities ai \
          ON ai.local_album_id = t.local_album_id AND ai.provider = 'musicbrainz' \
        WHERE EXISTS ( \
            SELECT 1 FROM catalog_playlist_tracks e \
            JOIN catalog_playlists p ON p.id = e.playlist_id \
            WHERE e.library_file_id = t.id AND NOT (" + (made_by_app!("p")) + ") \
        ) \
        OR EXISTS ( \
            SELECT 1 FROM catalog_playlist_tracks e \
            INDEXED BY idx_catalog_playlist_tracks_local_source \
            JOIN catalog_playlists p ON p.id = e.playlist_id \
            WHERE e.source_type = 'local' AND e.library_file_id IS NULL \
              AND e.track_source_id = t.id AND NOT (" + (made_by_app!("p")) + ") \
        ) \
        OR EXISTS ( \
            SELECT 1 FROM local_track_aliases a \
            INDEXED BY idx_local_track_aliases_track \
            JOIN catalog_playlist_tracks e INDEXED BY idx_catalog_playlist_tracks_local_source \
              ON e.track_source_id = a.alias \
            JOIN catalog_playlists p ON p.id = e.playlist_id \
            WHERE a.local_track_id = t.id \
              AND e.source_type = 'local' AND e.library_file_id IS NULL \
              AND NOT (" + (made_by_app!("p")) + ") \
        ) \
        OR EXISTS ( \
            SELECT 1 FROM compat_share_tracks f \
            INDEXED BY idx_compat_share_tracks_file \
            JOIN compat_shares s ON s.id = f.share_id \
            WHERE f.file_id = t.id AND s.expires_at > ?2 \
        ) \
        OR EXISTS ( \
            SELECT 1 FROM local_track_aliases a \
            INDEXED BY idx_local_track_aliases_track \
            JOIN compat_share_tracks f INDEXED BY idx_compat_share_tracks_file \
              ON f.file_id = a.alias \
            JOIN compat_shares s ON s.id = f.share_id \
            WHERE a.local_track_id = t.id AND s.expires_at > ?2 \
        ) \
        OR EXISTS ( \
            SELECT 1 FROM catalog_jam_songs js \
            INDEXED BY idx_catalog_jam_songs_track \
            JOIN catalog_jams jm ON jm.id = js.jam_id \
            WHERE js.track_id = t.id AND jm.expires_at > ?2 \
        ) \
        OR EXISTS ( \
            SELECT 1 FROM local_track_aliases a \
            INDEXED BY idx_local_track_aliases_track \
            JOIN catalog_jam_songs js INDEXED BY idx_catalog_jam_songs_track \
              ON js.track_id = a.alias \
            JOIN catalog_jams jm ON jm.id = js.jam_id \
            WHERE a.local_track_id = t.id AND jm.expires_at > ?2 \
        ) \
        OR (ai.release_group_mbid IS NOT NULL AND EXISTS ( \
            SELECT 1 FROM acquire_album_waits w \
            WHERE w.request_key = lower(ai.release_group_mbid) \
        )) \
        OR (ai.release_group_mbid IS NOT NULL AND EXISTS ( \
            SELECT 1 FROM wanted_watches ww \
            WHERE ww.release_group_mbid_lower = lower(ai.release_group_mbid) \
              AND ww.state = 'watching' \
        )) \
        OR (" + (recording_mbid!("ti", "t")) + " IS NOT NULL AND EXISTS ( \
            SELECT 1 FROM acquire_album_waits w \
            WHERE w.request_key = 'track:' || lower(" + (recording_mbid!("ti", "t")) + ") \
        ))";
    /// Whether `acquire_unheld_songs` currently holds any tracked row.
    pub(crate) UNHELD_ANY = "SELECT EXISTS (SELECT 1 FROM acquire_unheld_songs LIMIT 1)";
    /// All currently tracked unheld songs and when their grace period started.
    pub(crate) ALL_TRACKED_UNHELD = "SELECT local_track_id, unheld_since FROM acquire_unheld_songs";
    pub(crate) row TrackedUnheld for [ALL_TRACKED_UNHELD] {
        local_track_id: String,
        unheld_since: i64,
    }
    /// Drain up to 500 rows from `acquire_unheld_songs` in one background chunk.
    pub(crate) DELETE_UNHELD_CHUNK = "DELETE FROM acquire_unheld_songs \
        WHERE local_track_id IN (SELECT local_track_id FROM acquire_unheld_songs LIMIT 500)";
    /// Remove pre-read track ids (`?1`, JSON array) from `acquire_unheld_songs`.
    pub(crate) FORGET_UNHELD_BY_IDS = "DELETE FROM acquire_unheld_songs \
        WHERE local_track_id IN (SELECT value FROM json_each(?1))";
    /// Record or reset `unheld_since` (`?2`, unix seconds) for indexed tracks in
    /// `?1` (JSON array).
    pub(crate) UPSERT_UNHELD_BY_IDS = "INSERT INTO acquire_unheld_songs (local_track_id, unheld_since) \
        SELECT t.id, ?2 FROM json_each(?1) j \
        CROSS JOIN local_tracks t ON t.id = j.value AND +t.availability = 'indexed' \
        WHERE true \
        ON CONFLICT (local_track_id) DO UPDATE SET unheld_since = excluded.unheld_since";
    /// Keyset-paginated due unheld tracks (`unheld_since <= ?1`) after cursor
    /// `(?2, ?3)`, capped at `?4`, ordered directly by `idx_acquire_unheld_songs_since`
    /// with zero `TEMP B-TREE`.
    pub(crate) DUE_UNHELD_TRACKS = "SELECT u.unheld_since, u.local_track_id, t.local_album_id \
        FROM acquire_unheld_songs u \
        INDEXED BY idx_acquire_unheld_songs_since \
        CROSS JOIN local_tracks t ON t.id = u.local_track_id AND +t.availability = 'indexed' \
        WHERE u.unheld_since <= ?1 \
          AND (u.unheld_since, u.local_track_id) > (?2, ?3) \
        ORDER BY u.unheld_since ASC, u.local_track_id ASC \
        LIMIT ?4";
    pub(crate) row DueUnheldTrack for [DUE_UNHELD_TRACKS] {
        unheld_since: i64,
        local_track_id: String,
        local_album_id: String,
    }
    /// Due unheld indexed tracks belonging to album `?1` with `unheld_since <= ?2`.
    pub(crate) DUE_UNHELD_FOR_ALBUM = "SELECT t.id AS local_track_id, u.unheld_since \
        FROM local_tracks t \
        INDEXED BY idx_local_tracks_album_availability \
        JOIN acquire_unheld_songs u ON u.local_track_id = t.id \
        WHERE t.local_album_id = ?1 \
          AND t.availability = 'indexed' \
          AND u.unheld_since <= ?2 \
        ORDER BY t.id";
    pub(crate) row DueUnheldForAlbum for [DUE_UNHELD_FOR_ALBUM] {
        local_track_id: String,
        unheld_since: i64,
    }
    /// Number of indexed tracks currently on album `?1`.
    pub(crate) ALBUM_INDEXED_TRACK_COUNT = "SELECT COUNT(*) \
        FROM local_tracks \
        INDEXED BY idx_local_tracks_album_availability \
        WHERE local_album_id = ?1 AND availability = 'indexed'";
    /// Album id, file size, and whether each unheld track in `?1` (JSON array)
    /// has a tracked clock at or before `?2` (unix seconds).
    pub(crate) PREVIEW_TRACK_STATS = "SELECT t.local_album_id, \
            t.file_size_bytes, \
            (u.unheld_since IS NOT NULL AND u.unheld_since <= ?2) AS due_now \
        FROM json_each(?1) j \
        CROSS JOIN local_tracks t ON t.id = j.value AND +t.availability = 'indexed' \
        LEFT JOIN acquire_unheld_songs u ON u.local_track_id = t.id";
    pub(crate) row PreviewTrackStat for [PREVIEW_TRACK_STATS] {
        local_album_id: String,
        file_size_bytes: i64,
        due_now: bool,
    }
    /// Count of accounts whose library mode is `whole`.
    pub(crate) WHOLE_LIBRARY_USER_COUNT = "SELECT COUNT(*) FROM auth_users WHERE library_mode = 'whole'";
}

/// The quality facts of `tracks` tracks: `(id, format, bitrate, depth)`.
pub(crate) fn track_quality_in(tracks: ListLen) -> String {
    format!(
        "SELECT id, file_format, bit_rate, bit_depth FROM local_tracks WHERE id IN ({})",
        tracks.marks()
    )
}
