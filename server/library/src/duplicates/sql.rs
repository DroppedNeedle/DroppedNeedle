//! The duplicate album list's statement.

// `sql!` joins one token per part, so a part built by a definition macro
// is written in parentheses.
#![allow(unused_parens, clippy::double_parens)]

use crate::identity::DecisionSource;

droppedneedle_kernel::sql! {
    /// Albums the library holds more than once, one row per copy: every
    /// release group two or more albums own (`all_owners!`, the one
    /// ownership rule), with those albums, and every recording two or more
    /// albums hold on proof (`all_recordings!`, the one recording rule),
    /// with its holders. A live album that owns no group joins every group
    /// a live album with its folded title and album artist owns (the
    /// local-twin name rule); same-named albums that all own none form one
    /// group, `local:<lowest album id>`. `by_names` marks a copy that
    /// joined by its names, `repeated` one that holds the group's
    /// recording. A copy's release counts only under the group its own row
    /// names. Only the asked groups' albums have their tracks read. Binds
    /// the last group id of the previous page (`?1`, none on the first) and
    /// the groups to read (`?2`).
    pub(super) DUPLICATE_ALBUMS = "WITH owners AS MATERIALIZED ("
        + (crate::all_owners!())
        + "), recordings AS MATERIALIZED ("
        + (crate::all_recordings!())
        + "), recording_groups AS ( \
           SELECT 'recording:' || r.recording_mbid AS group_id, r.album_id AS album_id, \
           MIN(r.track_title) AS group_title, MIN(r.track_artist) AS group_artist \
           FROM recordings r \
           WHERE r.recording_mbid IN (SELECT recording_mbid FROM recordings \
           GROUP BY recording_mbid HAVING COUNT(DISTINCT album_id) > 1) \
           GROUP BY r.recording_mbid, r.album_id), \
           members(album_id, group_id, by_names, group_title, group_artist, repeated) AS ( \
           SELECT album_id, group_mbid, 0, NULL, NULL, 0 FROM owners \
           UNION ALL \
           SELECT u.id, COALESCE(o.group_mbid, 'local:' || (SELECT min(v.id) \
           FROM local_albums v WHERE v.title_folded = u.title_folded \
           AND v.album_artist_name_folded = u.album_artist_name_folded \
           AND " + (crate::owned_album!("v")) + ")), 1, NULL, NULL, 0 \
           FROM local_albums u \
           LEFT JOIN local_albums b ON b.title_folded = u.title_folded \
           AND b.album_artist_name_folded = u.album_artist_name_folded \
           AND b.id IN (SELECT album_id FROM owners) \
           LEFT JOIN owners o ON o.album_id = b.id \
           WHERE " + (crate::owned_album!("u")) + " \
           AND u.id NOT IN (SELECT album_id FROM owners) \
           UNION ALL \
           SELECT album_id, group_id, 0, group_title, group_artist, 1 FROM recording_groups), \
           listed AS MATERIALIZED ( \
           SELECT m.album_id AS album_id, m.group_id AS group_id, \
           MAX(m.by_names) AS by_names, MAX(m.repeated) AS repeated, \
           MAX(m.group_title) AS group_title, MAX(m.group_artist) AS group_artist \
           FROM members m \
           WHERE m.group_id IN (SELECT group_id FROM members \
           GROUP BY group_id HAVING COUNT(DISTINCT album_id) > 1) \
           GROUP BY m.album_id, m.group_id), \
           asked AS ( \
           SELECT DISTINCT group_id FROM listed WHERE (?1 IS NULL OR +group_id > ?1) \
           ORDER BY group_id LIMIT ?2), \
           copies AS ( \
           SELECT l.album_id AS album_id, l.group_id AS group_id, l.by_names AS by_names, \
           l.group_title AS group_title, l.group_artist AS group_artist, \
           l.repeated AS repeated \
           FROM listed l WHERE l.group_id IN (SELECT group_id FROM asked)), \
           album_stats AS ( \
           SELECT t.local_album_id AS album_id, COUNT(*) AS track_count, \
           COALESCE(SUM(t.file_size_bytes), 0) AS total_size_bytes, \
           GROUP_CONCAT(DISTINCT t.file_format) AS formats \
           FROM local_tracks t \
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
           EXISTS (SELECT 1 FROM local_album_artwork w WHERE w.local_album_id = a.id \
           AND w.source IN ('folder', 'embedded')) AS cover_available, \
           r.release_mbid AS release_mbid, r.decision_source AS decision_source, \
           r.album_id IS NOT NULL AS stored_match, c.by_names AS by_names, \
           c.group_title AS group_title, c.group_artist AS group_artist, \
           c.repeated AS repeated, \
           CASE WHEN c.repeated = 1 THEN 0 ELSE "
        + (crate::named_group_guess!("a.id"))
        + " END AS doubted \
           FROM copies c \
           JOIN local_albums a ON a.id = c.album_id \
           LEFT JOIN local_artists an ON an.id = a.album_artist_id \
           JOIN album_stats s ON s.album_id = a.id \
           LEFT JOIN stored r ON r.album_id = a.id AND r.release_group_mbid = c.group_id \
           AND c.repeated = 0 AND c.by_names = 0 \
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
        cover_available: bool,
        release_mbid: Option<String>,
        decision_source: Option<DecisionSource>,
        stored_match: bool,
        by_names: bool,
        group_title: Option<String>,
        group_artist: Option<String>,
        repeated: bool,
        doubted: bool,
    }
}
