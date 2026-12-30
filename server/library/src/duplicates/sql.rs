//! The duplicate album list's statement.

use crate::identity::DecisionSource;
use crate::tags::forensics::AlbumIntegrityStatus;

droppedneedle_kernel::sql! {
    /// Albums the library holds more than once, one row per copy: every
    /// release group two or more albums own (`all_owners!`, the one
    /// ownership rule), with those albums. A live album that owns no group
    /// joins every group a live album with its folded title and album
    /// artist owns (the local-twin name rule); same-named albums that all
    /// own none form one group, `local:<lowest album id>`. `by_names`
    /// marks a copy that joined by its names. A copy's release counts only
    /// under the group its own row names. Only the asked groups' albums
    /// have their tracks read. Binds the last group id of the previous
    /// page (`?1`, none on the first) and the groups to read (`?2`).
    pub(super) DUPLICATE_ALBUMS = "WITH owners AS MATERIALIZED ("
        + (crate::all_owners!())
        + "), members(album_id, group_id, by_names) AS ( \
           SELECT album_id, group_mbid, 0 FROM owners \
           UNION ALL \
           SELECT u.id, COALESCE(o.group_mbid, 'local:' || (SELECT min(v.id) \
           FROM local_albums v WHERE v.title_folded = u.title_folded \
           AND v.album_artist_name_folded = u.album_artist_name_folded \
           AND " + (crate::owned_album!("v")) + ")), 1 \
           FROM local_albums u \
           LEFT JOIN local_albums b ON b.title_folded = u.title_folded \
           AND b.album_artist_name_folded = u.album_artist_name_folded \
           AND b.id IN (SELECT album_id FROM owners) \
           LEFT JOIN owners o ON o.album_id = b.id \
           WHERE " + (crate::owned_album!("u")) + " \
           AND u.id NOT IN (SELECT album_id FROM owners)), \
           listed AS MATERIALIZED ( \
           SELECT m.album_id AS album_id, m.group_id AS group_id, \
           MAX(m.by_names) AS by_names \
           FROM members m \
           WHERE m.group_id IN (SELECT group_id FROM members \
           GROUP BY group_id HAVING COUNT(DISTINCT album_id) > 1) \
           GROUP BY m.album_id, m.group_id), \
           asked AS ( \
           SELECT DISTINCT group_id FROM listed WHERE (?1 IS NULL OR +group_id > ?1) \
           ORDER BY group_id LIMIT ?2), \
           copies AS ( \
           SELECT l.album_id AS album_id, l.group_id AS group_id, l.by_names AS by_names \
           FROM listed l WHERE l.group_id IN (SELECT group_id FROM asked)), \
           album_stats AS ( \
           SELECT t.local_album_id AS album_id, COUNT(*) AS track_count, \
           COALESCE(SUM(t.file_size_bytes), 0) AS total_size_bytes, \
           GROUP_CONCAT(DISTINCT t.file_format) AS formats, \
           AVG(CASE WHEN lm.measure_version >= 3 AND lm.outcome = 'measured' THEN lm.dr_score END) AS dr_score, \
           MIN(CASE WHEN lm.measure_version >= 3 AND lm.outcome = 'measured' THEN lm.dr_score END) AS dr_min, \
           MAX(CASE WHEN lm.measure_version >= 3 AND lm.outcome = 'measured' THEN lm.dr_score END) AS dr_max, "
        + (crate::album_integrity_sql!())
        + " AS integrity_status \
           FROM local_tracks t \
           LEFT JOIN library_loudness_measurements lm \
           ON lm.local_track_id = t.id AND lm.stat_revision = t.stat_revision \
           WHERE t.local_album_id IN (SELECT album_id FROM copies) \
           AND t.availability = 'indexed' \
           GROUP BY t.local_album_id), \
           stored AS ( \
           SELECT ae.local_album_id AS album_id, lower(ae.release_mbid) AS release_mbid, \
           lower(ae.release_group_mbid) AS release_group_mbid, \
           ae.decision_source AS decision_source \
           FROM local_album_external_identities ae \
           WHERE ae.provider = 'musicbrainz' \
           AND ae.local_album_id IN (SELECT album_id FROM copies)) \
           SELECT c.group_id AS group_id, \
           a.id AS album_id, a.title AS title, \
           COALESCE(an.display_name, a.album_artist_name, '') AS artist_name, \
           s.track_count AS track_count, s.total_size_bytes AS total_size_bytes, \
           s.formats AS formats, \
           s.dr_score AS dr_score, s.dr_min AS dr_min, s.dr_max AS dr_max, s.integrity_status AS integrity_status, \
           EXISTS (SELECT 1 FROM local_album_artwork w WHERE w.local_album_id = a.id \
           AND w.source IN ('folder', 'embedded', 'manual')) AS cover_available, \
           r.release_mbid AS release_mbid, r.decision_source AS decision_source, \
           r.album_id IS NOT NULL AS stored_match, c.by_names AS by_names, "
        + (crate::named_group_guess!("a.id"))
        + " AS doubted \
           FROM copies c \
           JOIN local_albums a ON a.id = c.album_id \
           LEFT JOIN local_artists an ON an.id = a.album_artist_id \
           JOIN album_stats s ON s.album_id = a.id \
           LEFT JOIN stored r ON r.album_id = a.id AND r.release_group_mbid = c.group_id \
           AND c.by_names = 0 \
           ORDER BY c.group_id, a.created_at, a.id";
    /// One copy of one duplicate group.
    pub(super) row DuplicateAlbumRow for [DUPLICATE_ALBUMS] {
        group_id: String,
        album_id: String,
        title: String,
        artist_name: String,
        track_count: u64,
        total_size_bytes: u64,
        formats: Option<String>,
        dr_score: Option<f64>,
        dr_min: Option<f64>,
        dr_max: Option<f64>,
        integrity_status: Option<AlbumIntegrityStatus>,
        cover_available: bool,
        release_mbid: Option<String>,
        decision_source: Option<DecisionSource>,
        stored_match: bool,
        by_names: bool,
        doubted: bool,
    }

    /// Verified recordings held on two or more distinct release groups across
    /// indexed tracks, one row per `(recording_mbid, album_id)`. Reads from
    /// the trigger-maintained `library_track_recordings` table in cursor order
    /// so singletons short-circuit in-index and only the asked recordings'
    /// tracks and albums are touched. Binds the cursor recording MBID (`?1`,
    /// empty string on the first page) and the groups to read (`?2`).
    pub(super) REPEATED_RECORDINGS = "WITH asked AS MATERIALIZED ( \
        SELECT r.recording_mbid \
        FROM library_track_recordings r INDEXED BY idx_library_track_recordings_recording \
        WHERE r.recording_mbid > ?1 \
        GROUP BY r.recording_mbid \
        HAVING COUNT(*) > 1 AND ( \
            SELECT COUNT(DISTINCT NULLIF(trim(lower(ae.release_group_mbid)), '')) \
            FROM library_track_recordings r2 INDEXED BY idx_library_track_recordings_recording \
            CROSS JOIN local_tracks t INDEXED BY idx_local_tracks_id_availability_album \
            ON t.id = r2.local_track_id AND t.availability = 'indexed' \
            CROSS JOIN local_album_external_identities ae \
            ON ae.local_album_id = t.local_album_id AND ae.provider = 'musicbrainz' \
            WHERE r2.recording_mbid = r.recording_mbid \
        ) > 1 \
        ORDER BY r.recording_mbid \
        LIMIT ?2), \
        copies AS MATERIALIZED ( \
        SELECT r.recording_mbid, t.local_album_id AS album_id, MIN(t.id) AS first_track_id \
        FROM asked x \
        CROSS JOIN library_track_recordings r INDEXED BY idx_library_track_recordings_recording \
        ON r.recording_mbid = x.recording_mbid \
        CROSS JOIN local_tracks t INDEXED BY idx_local_tracks_id_availability_album \
        ON t.id = r.local_track_id AND t.availability = 'indexed' \
        GROUP BY r.recording_mbid, t.local_album_id), \
        album_stats AS MATERIALIZED ( \
        SELECT ca.album_id, COUNT(*) AS track_count, \
        COALESCE(SUM(t.file_size_bytes), 0) AS total_size_bytes, \
        GROUP_CONCAT(DISTINCT t.file_format) AS formats, \
        AVG(CASE WHEN lm.measure_version >= 3 AND lm.outcome = 'measured' THEN lm.dr_score END) AS dr_score, "
        + (crate::album_integrity_sql!())
        + " AS integrity_status \
        FROM (SELECT DISTINCT album_id FROM copies) ca \
        CROSS JOIN local_tracks t INDEXED BY idx_local_tracks_album_availability \
        ON t.local_album_id = ca.album_id AND t.availability = 'indexed' \
        LEFT JOIN library_loudness_measurements lm \
        ON lm.local_track_id = t.id AND lm.stat_revision = t.stat_revision \
        GROUP BY ca.album_id) \
        SELECT c.recording_mbid AS recording_mbid, \
        rep.title AS track_title, \
        COALESCE(NULLIF(trim(rep.artist_name), ''), NULLIF(trim(an.display_name), ''), \
        NULLIF(trim(a.album_artist_name), ''), '') AS track_artist, \
        a.id AS album_id, a.title AS title, \
        COALESCE(an.display_name, a.album_artist_name, '') AS artist_name, \
        s.track_count AS track_count, s.total_size_bytes AS total_size_bytes, \
        s.formats AS formats, \
        CASE WHEN rlm.measure_version >= 3 AND rlm.outcome = 'measured' THEN rlm.dr_score END AS dr_score, \
        s.integrity_status AS integrity_status, \
        EXISTS (SELECT 1 FROM local_album_artwork w WHERE w.local_album_id = a.id \
        AND w.source IN ('folder', 'embedded', 'manual')) AS cover_available, \
        lower(ae.release_mbid) AS release_mbid, \
        NULLIF(trim(lower(ae.release_group_mbid)), '') AS release_group_mbid, \
        ae.decision_source AS decision_source \
        FROM copies c \
        CROSS JOIN local_albums a ON a.id = c.album_id \
        CROSS JOIN local_tracks rep ON rep.id = c.first_track_id \
        LEFT JOIN library_loudness_measurements rlm \
        ON rlm.local_track_id = rep.id AND rlm.stat_revision = rep.stat_revision \
        LEFT JOIN local_artists an ON an.id = a.album_artist_id \
        CROSS JOIN album_stats s ON s.album_id = a.id \
        CROSS JOIN local_album_external_identities ae \
        ON ae.local_album_id = a.id AND ae.provider = 'musicbrainz' \
        ORDER BY c.recording_mbid, a.created_at, a.id";
    /// One album holding a verified repeated recording.
    pub(super) row RepeatedRecordingRow for [REPEATED_RECORDINGS] {
        recording_mbid: String,
        track_title: String,
        track_artist: String,
        album_id: String,
        title: String,
        artist_name: String,
        track_count: u64,
        total_size_bytes: u64,
        formats: Option<String>,
        dr_score: Option<f64>,
        integrity_status: Option<AlbumIntegrityStatus>,
        cover_available: bool,
        release_mbid: Option<String>,
        release_group_mbid: Option<String>,
        decision_source: Option<DecisionSource>,
    }
}
