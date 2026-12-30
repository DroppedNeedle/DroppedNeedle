//! Sound analysis statements.

use super::SoundOutcome;
use super::tags::CuratedSoundTag;
use crate::holdings::sql::Keep;

/// Indexed tracks with no row at analysis version `?1` for their current
/// bytes. A row of another version never counts.
macro_rules! no_current_row {
    () => {
        "NOT EXISTS (SELECT 1 FROM library_sound_analyses s \
         WHERE s.local_track_id = t.id AND s.analysis_version = ?1 \
         AND s.stat_revision = t.stat_revision)"
    };
}

/// Scalar expression for the serving analysis version: the newest version
/// other than `$ver` while one exists, else `$ver`. Uses two O(log N) seeks on
/// `idx_library_sound_analyses_serving` with short-circuit `COALESCE` instead
/// of `analysis_version <> ?`.
macro_rules! serving_version_scalar {
    ($ver:literal) => {
        concat!(
            "COALESCE(\
             (SELECT MAX(analysis_version) FROM library_sound_analyses WHERE analysis_version > ",
            $ver,
            "), \
             (SELECT MAX(analysis_version) FROM library_sound_analyses WHERE analysis_version < ",
            $ver,
            "), ",
            $ver,
            ")"
        )
    };
}

droppedneedle_kernel::sql! {
    /// Up to `?3` indexed tracks under the library folders `?2` (a JSON
    /// array of root ids) with no row at analysis version `?1` for their
    /// current bytes, the files the scan read last first.
    pub(super) DUE = (concat!(
        "SELECT t.id, t.root_id, t.file_path, t.relative_path, t.stat_revision, \
         t.file_size_bytes, t.file_mtime_ns \
         FROM local_tracks t \
         WHERE t.availability = 'indexed' \
         AND t.stat_revision <> '' \
         AND t.root_id IN (SELECT value FROM json_each(?2)) AND ",
        no_current_row!(),
        " ORDER BY t.tags_read_at DESC, t.search_key DESC LIMIT ?3"
    ));
    pub(super) row DueTrack for [DUE] {
        id: String,
        root_id: String,
        file_path: String,
        relative_path: String,
        stat_revision: String,
        file_size_bytes: i64,
        file_mtime_ns: i64,
    }
    /// Whether any indexed track under the library folders `?2` (a JSON
    /// array of root ids) has no row at analysis version `?1` for its
    /// current bytes.
    pub(super) ANY_DUE = (concat!(
        "SELECT EXISTS (SELECT 1 FROM local_tracks t WHERE t.availability = 'indexed' \
         AND t.stat_revision <> '' \
         AND t.root_id IN (SELECT value FROM json_each(?2)) AND ",
        no_current_row!(),
        ")"
    ));
    /// Highest rowid currently in `library_sound_analyses`, read in O(log N)
    /// before a `KEEP` batch so in-place `ON CONFLICT DO UPDATE` writes are
    /// distinguished from pure inserts.
    pub(super) MAX_ROWID = "SELECT COALESCE(MAX(rowid), 0) FROM library_sound_analyses";
    /// Keep track `?1`'s result at analysis version `?3` (`?4` to `?10`),
    /// only while its file is still at stat revision `?2`: a file the scan
    /// has read again since is analysed again instead. Returns the written
    /// `rowid` so callers can tell an in-place update from a new insert.
    pub(super) KEEP = "INSERT INTO library_sound_analyses \
                       (local_track_id, analysis_version, stat_revision, model, outcome, \
                       vector, tags, analysed_seconds, analysed_at, tags_indexed_version) \
                       SELECT id, ?3, stat_revision, ?4, ?5, ?6, ?7, ?8, ?9, ?10 \
                       FROM local_tracks WHERE id = ?1 AND stat_revision = ?2 \
                       ON CONFLICT (local_track_id, analysis_version) DO UPDATE SET \
                       stat_revision = excluded.stat_revision, model = excluded.model, \
                       outcome = excluded.outcome, vector = excluded.vector, \
                       tags = excluded.tags, analysed_seconds = excluded.analysed_seconds, \
                       analysed_at = excluded.analysed_at, \
                       tags_indexed_version = excluded.tags_indexed_version \
                       RETURNING rowid";
    /// Whether any indexed track under the library folders `?2` (a JSON array
    /// of root ids) lacks a sound analysis row at version `?1` (for any
    /// bytes). Checked on `read_long` before draining older analysis versions.
    /// A removed folder's tracks, still indexed, do not count.
    pub(super) HAS_UNCOVERED_INDEXED = "SELECT EXISTS ( \
                                        SELECT 1 FROM local_tracks t \
                                        WHERE t.availability = 'indexed' \
                                        AND t.root_id IN (SELECT value FROM json_each(?2)) \
                                        AND NOT EXISTS ( \
                                        SELECT 1 FROM library_sound_analyses s \
                                        WHERE s.local_track_id = t.id AND s.analysis_version = ?1))";
    /// Drop up to 500 sound analysis rows at exact old analysis version `?1`.
    pub(super) DROP_OLD_ANALYSES_CHUNK = "DELETE FROM library_sound_analyses \
                                          WHERE rowid IN ( \
                                          SELECT rowid FROM library_sound_analyses \
                                          WHERE analysis_version = ?1 LIMIT 500)";
    /// Newest analysis version other than `?1` still present in
    /// `library_track_sound_tags`, or `?1` when none remain. Two covering
    /// seeks on `idx_library_track_sound_tags_lookup`.
    pub(super) OLD_TAG_VERSION = "SELECT COALESCE(MAX(ver), ?1) FROM ( \
                                  SELECT MAX(analysis_version) AS ver \
                                  FROM library_track_sound_tags WHERE analysis_version < ?1 \
                                  UNION ALL \
                                  SELECT MAX(analysis_version) AS ver \
                                  FROM library_track_sound_tags WHERE analysis_version > ?1)";
    /// Drop up to 500 materialized curated sound tags at exact old analysis
    /// version `?1` (`WITHOUT ROWID` safe).
    pub(super) DROP_OLD_TAG_VERSIONS_CHUNK = "DELETE FROM library_track_sound_tags \
                                              WHERE (local_track_id, analysis_version, tag_slug) IN ( \
                                              SELECT local_track_id, analysis_version, tag_slug \
                                              FROM library_track_sound_tags \
                                              WHERE analysis_version = ?1 LIMIT 500)";
    /// Delete materialized curated tags for track `?1` at analysis version `?2`.
    pub(super) DELETE_TRACK_TAGS = "DELETE FROM library_track_sound_tags \
                                    WHERE local_track_id = ?1 AND analysis_version = ?2";
    /// Insert one curated sound tag for track `?1` at analysis version `?2`.
    pub(super) INSERT_TRACK_TAG = "INSERT INTO library_track_sound_tags \
                                   (local_track_id, analysis_version, tag_slug, score, stat_revision) \
                                   VALUES (?1, ?2, ?3, ?4, ?5)";
    /// Up to `?3` analysed rows at version `?1` whose curated tags are behind
    /// version `?2`, read via `idx_library_sound_analyses_tags_due`.
    pub(super) TAGS_BACKFILL_DUE = "SELECT local_track_id, stat_revision, tags \
                                    FROM library_sound_analyses \
                                    WHERE analysis_version = ?1 AND outcome = 'analysed' \
                                    AND tags_indexed_version < ?2 \
                                    ORDER BY tags_indexed_version, local_track_id \
                                    LIMIT ?3";
    pub(super) row BackfillRow for [TAGS_BACKFILL_DUE] {
        local_track_id: String,
        stat_revision: String,
        tags: Vec<u8>,
    }
    /// Stamp track `?1` at version `?2` and stat revision `?4` with curated tag
    /// version `?3` once its `library_track_sound_tags` rows are synced.
    pub(super) MARK_TAGS_INDEXED = "UPDATE library_sound_analyses \
                                    SET tags_indexed_version = ?3 \
                                    WHERE local_track_id = ?1 AND analysis_version = ?2 \
                                    AND stat_revision = ?4";
    /// The analysis version reads answer from: the newest other version
    /// while one is kept (the current one `?1` does not cover the library
    /// yet), else `?1`.
    pub(super) SERVING_VERSION = (concat!("SELECT ", serving_version_scalar!("?1")));
    /// Every track with a sound at analysis version `?1` for its current
    /// bytes, by track id. Drives from `idx_library_sound_analyses_serving`.
    pub(super) VECTORS = "SELECT s.local_track_id AS track_id, s.vector, s.tags \
                          FROM library_sound_analyses s \
                          JOIN local_tracks t ON t.id = s.local_track_id \
                          AND t.stat_revision = s.stat_revision \
                          WHERE s.analysis_version = ?1 AND s.outcome = 'analysed' \
                          AND +t.availability = 'indexed' ORDER BY s.local_track_id";
    pub(super) row Vector for [VECTORS, TRACK_VECTOR] {
        track_id: String,
        vector: Vec<u8>,
        tags: Vec<u8>,
    }
    /// Track `?2`'s sound at analysis version `?1`, for its current bytes.
    pub(super) TRACK_VECTOR = "SELECT s.local_track_id AS track_id, s.vector, s.tags \
                               FROM library_sound_analyses s \
                               JOIN local_tracks t ON t.id = s.local_track_id \
                               AND t.stat_revision = s.stat_revision \
                               WHERE s.analysis_version = ?1 AND s.local_track_id = ?2 \
                               AND s.outcome = 'analysed' AND +t.availability = 'indexed'";
    /// The indexed tracks under the library folders `?2` (a JSON array of
    /// root ids), with how many have a row at analysis version `?1` for
    /// their current bytes: analysed, and not.
    pub(super) COVERAGE = "SELECT COUNT(*) AS tracks, \
                           COALESCE(SUM(s.outcome = 'analysed'), 0) AS analysed, \
                           COALESCE(SUM(s.outcome <> 'analysed'), 0) AS not_analysed \
                           FROM local_tracks t \
                           LEFT JOIN library_sound_analyses s ON s.local_track_id = t.id \
                           AND s.analysis_version = ?1 AND s.stat_revision = t.stat_revision \
                           WHERE t.availability = 'indexed' \
                           AND t.root_id IN (SELECT value FROM json_each(?2))";
    pub(super) row Coverage for [COVERAGE] {
        tracks: i64,
        analysed: i64,
        not_analysed: i64,
    }
    /// The track under the library folders `?2` last found not analysable
    /// at analysis version `?1`, for its current bytes: where it lies below
    /// its library folder and why. Drives from `idx_library_sound_analyses_failed`.
    pub(super) LAST_NOT_ANALYSED = "SELECT t.relative_path, s.outcome \
                                    FROM library_sound_analyses s \
                                    JOIN local_tracks t ON t.id = s.local_track_id \
                                    AND t.stat_revision = s.stat_revision \
                                    WHERE s.analysis_version = ?1 AND s.outcome <> 'analysed' \
                                    AND +t.availability = 'indexed' \
                                    AND +t.root_id IN (SELECT value FROM json_each(?2)) \
                                    ORDER BY s.analysed_at DESC, s.local_track_id LIMIT 1";
    pub(super) row NotAnalysed for [LAST_NOT_ANALYSED] {
        relative_path: String,
        outcome: SoundOutcome,
    }
    /// The catalog revision, which every commit that changes catalog rows
    /// moves (a scan that reads a file again, a track that goes), and the
    /// newest analysis row's rowid, which every added row moves.
    pub(super) MARK = "SELECT COALESCE((SELECT value FROM library_catalog_revision \
                       WHERE singleton = 1), 0) AS catalog_revision, \
                       COALESCE((SELECT MAX(rowid) FROM library_sound_analyses), 0) \
                       AS newest_row";
    pub(super) row Mark for [MARK] {
        catalog_revision: i64,
        newest_row: i64,
    }
    /// Shared projection for [`SEARCH_TRACKS`] and [`SEARCH_TRACKS_SINCE`].
    fragment SEARCH_TRACK_SELECT = (concat!(
        "SELECT s.local_track_id AS track_id, s.vector, s.tags, t.title AS title, \
         COALESCE(NULLIF(t.artist_name, ''), t.album_artist_name, '') AS artist_name, \
         ta.local_artist_id AS artist_id, \
         tar.display_name AS artist_canonical_name, \
         COALESCE(ae.provider_artist_id, t.embedded_artist_mbid) AS artist_mbid, ",
        crate::recording_mbid!("te", "t"),
        " AS recording_mbid, \
         t.local_album_id AS album_id, \
         a.title AS album_title, \
         COALESCE(aar.display_name, a.album_artist_name, '') AS album_artist_name, \
         a.album_artist_id AS album_artist_id, \
         aae.provider_artist_id AS album_artist_mbid, \
         ale.release_group_mbid AS release_group_mbid, \
         (a.is_compilation = 1 OR aar.kind = 'various_artists') AS is_various_artists, \
         a.indexed_track_count AS album_total_tracks, \
         (w.local_album_id IS NULL) AS art_missing, \
         COALESCE(CAST(substr(NULLIF(a.release_sort_date, ''), 1, 4) AS INTEGER), a.year) AS album_year, \
         t.duration_seconds AS duration_seconds, \
         t.disc_number AS disc_number, \
         t.track_number AS track_number \
         FROM library_sound_analyses s \
         JOIN local_tracks t ON t.id = s.local_track_id \
         AND t.stat_revision = s.stat_revision \
         JOIN local_albums a ON a.id = t.local_album_id \
         LEFT JOIN local_artists aar ON aar.id = a.album_artist_id \
         LEFT JOIN local_artist_external_identities aae \
         ON aae.local_artist_id = a.album_artist_id AND aae.provider = 'musicbrainz' \
         LEFT JOIN local_album_external_identities ale \
         ON ale.local_album_id = a.id AND ale.provider = 'musicbrainz' \
         LEFT JOIN local_album_artwork w ON w.local_album_id = a.id \
         LEFT JOIN local_track_artists ta ON ta.local_track_id = t.id AND ta.position = 0 \
         LEFT JOIN local_artists tar ON tar.id = ta.local_artist_id \
         LEFT JOIN local_artist_external_identities ae \
         ON ae.local_artist_id = ta.local_artist_id AND ae.provider = 'musicbrainz' \
         LEFT JOIN local_track_external_identities te ON te.local_track_id = t.id \
         AND te.provider = 'musicbrainz'"
    ));
    /// Count of analysed rows at analysis version `?1`, read from covering
    /// index `idx_library_sound_analyses_serving` to pre-size [`SoundIndex`]
    /// before streaming [`SEARCH_TRACKS`] (avoids 64 MB -> 128 MB doubling).
    pub(super) SEARCH_TRACK_COUNT = "SELECT COUNT(*) FROM library_sound_analyses \
                                     WHERE analysis_version = ?1 AND outcome = 'analysed'";
    /// Every track with a sound at analysis version `?1` for its current
    /// bytes, with interned album/artist keys and compact metadata. Drives from
    /// `idx_library_sound_analyses_serving` with zero temp B-tree sort.
    pub(super) SEARCH_TRACKS = SEARCH_TRACK_SELECT
        + " WHERE s.analysis_version = ?1 AND s.outcome = 'analysed' \
            AND +t.availability = 'indexed' ORDER BY s.local_track_id";
    /// Newly analysed tracks at version `?1` inserted after rowid `?2`, for
    /// incremental index updates while analysis is running. Unary `+` on
    /// `analysis_version`/`outcome` keeps SQLite seeking `INTEGER PRIMARY KEY
    /// (rowid>?)` directly instead of scanning `idx_library_sound_analyses_serving`.
    pub(super) SEARCH_TRACKS_SINCE = SEARCH_TRACK_SELECT
        + " WHERE +s.analysis_version = ?1 AND s.rowid > ?2 AND +s.outcome = 'analysed' \
            AND +t.availability = 'indexed' ORDER BY s.rowid";
    pub(super) row SearchTrack for [SEARCH_TRACKS, SEARCH_TRACKS_SINCE] {
        track_id: String,
        vector: Vec<u8>,
        tags: Vec<u8>,
        title: String,
        artist_name: String,
        artist_id: Option<String>,
        artist_canonical_name: Option<String>,
        artist_mbid: Option<String>,
        recording_mbid: Option<String>,
        album_id: String,
        album_title: String,
        album_artist_name: String,
        album_artist_id: String,
        album_artist_mbid: Option<String>,
        release_group_mbid: Option<String>,
        is_various_artists: bool,
        album_total_tracks: i64,
        art_missing: bool,
        album_year: Option<i64>,
        duration_seconds: Option<f64>,
        disc_number: i64,
        track_number: i64,
    }
    /// Albums hidden from a whole-library person (`idx_library_user_albums_removed`).
    pub(super) WHOLE_HIDDEN_ALBUMS = (concat!(
        "SELECT vm.local_album_id FROM library_user_albums vm \
         WHERE vm.user_id = :view_user AND ",
        crate::hidden_from_whole!("vm")
    ));
    /// Albums visible in an own-library person's holdings.
    pub(super) OWN_MEMBER_ALBUMS = (concat!(
        "SELECT vm.local_album_id FROM library_user_albums vm \
         WHERE ",
        crate::member_rows!("vm")
    ));
    /// The songs the person does not see one by one, whatever their album.
    pub(super) HIDDEN_SONGS = (concat!(
        "SELECT hm.local_track_id FROM library_user_track_marks hm \
         WHERE hm.user_id = :view_user AND ",
        crate::mark_hides!("hm")
    ));
    /// Indexed songs hidden by a track mark on an album the person's library
    /// shows (so subtracting them from visible-album totals never double-counts
    /// already-hidden albums).
    pub(super) HIDDEN_SONGS_ON_VISIBLE_ALBUMS = (concat!(
        "SELECT hm.local_track_id FROM library_user_track_marks hm \
         JOIN local_tracks t ON t.id = hm.local_track_id AND +t.availability = 'indexed' \
         WHERE hm.user_id = :view_user AND ",
        crate::mark_hides!("hm"),
        " AND ",
        crate::view_sees_album!("t", "local_album_id")
    ));
    /// Which of the tracks in `:track_ids` (JSON array) the person does not see
    /// one by one, and whether each waits for an admin.
    pub(super) SOUND_HIDDEN_AMONG = (concat!(
        "SELECT hm.local_track_id AS track_id, hm.state = 'asked' AS asked \
         FROM json_each(:track_ids) q CROSS JOIN library_user_track_marks hm \
         ON hm.user_id = :view_user AND hm.local_track_id = q.value WHERE ",
        crate::mark_hides!("hm")
    ));
    pub(super) row SoundHiddenTrackRow for [SOUND_HIDDEN_AMONG] {
        track_id: String,
        asked: bool,
    }
    /// Where each album in JSON array `?1` stands in the caller's library.
    /// Where each album in `:album_ids` (JSON array) stands in `:view_user`'s
    /// library (`seen` and `asked` flags). Uses a named parameter so it never
    /// collides with SQLite's left-to-right numbering of `:view_whole` / `:view_open`.
    pub(super) SOUND_ALBUM_PLACES = (concat!(
        "SELECT q.value AS album_id, ",
        crate::view_sees_row!("vm"),
        " AS seen, COALESCE(vm.state = 'asked', 0) AS asked \
         FROM json_each(:album_ids) q \
         LEFT JOIN library_user_albums vm \
         ON vm.user_id = :view_user AND vm.local_album_id = q.value"
    ));
    pub(super) row SoundAlbumPlaceRow for [SOUND_ALBUM_PLACES] {
        album_id: String,
        seen: bool,
        asked: bool,
    }
    /// Display metadata hydrated only for the top returned similarity hits
    /// (track ids passed as a JSON array in `?1`), keeping the person's
    /// library or every track.
    family TRACK_DISPLAYS = track_displays;
    pub(super) row TrackDisplayRow for family [track_displays] {
        track_id: String,
        title: String,
        artist_name: String,
        album_id: String,
        album_title: Option<String>,
        duration_seconds: Option<f64>,
        disc_number: i64,
        track_number: i64,
    }
    /// The sound bench's first tuning for person `?1`: the analysis version
    /// serving now (the newest other than `?3` that has rows, else `?3`),
    /// whether any track has a sound at it, and the library track with a
    /// sound at that version for its current bytes, as the sound search
    /// reads them, that they played most since `?2` (then latest played).
    /// One row; the seed's columns are NULL when they played no such track.
    fragment BENCH_SEED_HEAD = (concat!(
        "WITH v AS MATERIALIZED (SELECT ",
        serving_version_scalar!("?3"),
        " AS version), \
         played AS (SELECT local_track_id AS id, COUNT(*) AS plays, MAX(played_at) AS last_at \
         FROM library_play_history WHERE user_id = ?1 AND played_at >= ?2 \
         AND local_track_id IS NOT NULL GROUP BY local_track_id), \
         seed AS (SELECT t.id AS track_id, t.title AS title, \
         COALESCE(NULLIF(t.artist_name, ''), t.album_artist_name, '') AS artist_name, \
         t.local_album_id AS album_id, t.album_title AS album_title, \
         t.duration_seconds AS duration_seconds \
         FROM played p JOIN local_tracks t ON t.id = p.id \
         JOIN library_sound_analyses s ON s.local_track_id = t.id \
         AND s.stat_revision = t.stat_revision \
         WHERE s.analysis_version = (SELECT version FROM v) AND s.outcome = 'analysed' \
         AND +t.availability = 'indexed'"
    ));
    /// What follows the seed's own test.
    fragment BENCH_SEED_TAIL = " ORDER BY p.plays DESC, p.last_at DESC, p.id LIMIT 1) \
         SELECT v.version AS analysis_version, \
         EXISTS (SELECT 1 FROM library_sound_analyses a JOIN local_tracks lt \
         ON lt.id = a.local_track_id AND lt.stat_revision = a.stat_revision \
         WHERE a.analysis_version = v.version AND a.outcome = 'analysed' \
         AND +lt.availability = 'indexed') AS analysed, \
         seed.track_id, seed.title, seed.artist_name, seed.album_id, seed.album_title, \
         seed.duration_seconds, \
         CASE WHEN seed.album_id IS NULL THEN NULL \
         ELSE (w.local_album_id IS NULL AND NULLIF(TRIM(COALESCE(ale.release_group_mbid, '')), '') IS NULL) \
         END AS art_missing \
         FROM v LEFT JOIN seed ON 1 = 1 \
         LEFT JOIN local_album_artwork w ON w.local_album_id = seed.album_id \
         LEFT JOIN local_album_external_identities ale \
         ON ale.local_album_id = seed.album_id AND ale.provider = 'musicbrainz'";
    /// The bench seed, from the person's library or every track.
    family BENCH_SEED = bench_seed;
    pub(super) row BenchSeedRow for family [bench_seed] {
        analysis_version: i64,
        analysed: bool,
        track_id: Option<String>,
        title: Option<String>,
        artist_name: Option<String>,
        album_id: Option<String>,
        album_title: Option<String>,
        duration_seconds: Option<f64>,
        art_missing: Option<bool>,
    }
    /// Analysed and failed row counts at the serving version plus the cache
    /// mark fields, read strictly from `library_sound_analyses` indexes and
    /// `library_catalog_revision` (zero `local_tracks` scan).
    pub(super) ANALYSED_COUNTS = (concat!(
        "WITH v AS MATERIALIZED (SELECT ",
        serving_version_scalar!("?1"),
        " AS version) \
         SELECT (SELECT version FROM v) AS serving_version, \
         (SELECT COUNT(*) FROM library_sound_analyses \
          WHERE analysis_version = (SELECT version FROM v) \
          AND outcome = 'analysed') AS analysed_tracks, \
         (SELECT COUNT(*) FROM library_sound_analyses \
          INDEXED BY idx_library_sound_analyses_failed \
          WHERE analysis_version = (SELECT version FROM v) \
          AND outcome <> 'analysed') AS failed_tracks, \
         COALESCE((SELECT value FROM library_catalog_revision \
          WHERE singleton = 1), 0) AS catalog_revision, \
         COALESCE((SELECT MAX(rowid) FROM library_sound_analyses), 0) \
          AS newest_row"
    ));
    pub(super) row AnalysedCountsRow for [ANALYSED_COUNTS] {
        serving_version: i64,
        analysed_tracks: i64,
        failed_tracks: i64,
        catalog_revision: i64,
        newest_row: i64,
    }
    /// Distinct albums with at least one valid analysed track at serving
    /// version `?1`, driven from `idx_library_sound_analyses_serving` with PK
    /// seeks on `local_tracks` (used when `SoundIndex` is not resident).
    pub(super) ANALYSED_ALBUM_COUNT = "SELECT COUNT(DISTINCT t.local_album_id) \
                                       FROM library_sound_analyses s \
                                       JOIN local_tracks t ON t.id = s.local_track_id \
                                       AND t.stat_revision = s.stat_revision \
                                       WHERE s.analysis_version = ?1 AND s.outcome = 'analysed' \
                                       AND +t.availability = 'indexed'";
    /// Carry a track's sound analysis forward across a publish whose audio
    /// payload stayed byte-identical, only when the row matches the previous
    /// stat revision.
    pub(super) CARRY_FORWARD_STAT = "UPDATE library_sound_analyses \
                                     SET stat_revision = ?3 \
                                     WHERE local_track_id = ?1 AND stat_revision = ?2";
    /// Carry a track's materialized curated sound tags forward alongside
    /// [`CARRY_FORWARD_STAT`].
    pub(super) CARRY_FORWARD_TAG_STAT = "UPDATE library_track_sound_tags \
                                         SET stat_revision = ?3 \
                                         WHERE local_track_id = ?1 AND stat_revision = ?2";
    /// Delete a track's sound analysis rows at `stat_revision` when a publish
    /// rewrote the file onto the same stat revision without proving audio
    /// stayed byte-identical.
    pub(super) INVALIDATE_STAT = "DELETE FROM library_sound_analyses \
                                  WHERE local_track_id = ?1 AND stat_revision = ?2";
    /// Delete a track's materialized curated sound tags alongside
    /// [`INVALIDATE_STAT`].
    pub(super) INVALIDATE_TAG_STAT = "DELETE FROM library_track_sound_tags \
                                      WHERE local_track_id = ?1 AND stat_revision = ?2";
    /// Total analysed indexed tracks at version `?1` (matching `stat_revision`),
    /// driven from `idx_library_sound_analyses_serving` with unary `+` on
    /// `t.availability` so SQLite joins via `local_tracks` PK.
    pub(super) ANALYSED_TRACKS_ALL = "SELECT COUNT(*) FROM library_sound_analyses s \
                                      JOIN local_tracks t ON t.id = s.local_track_id \
                                      JOIN local_albums a ON a.id = t.local_album_id \
                                      WHERE s.analysis_version = ?1 AND s.outcome = 'analysed' \
                                        AND +t.availability = 'indexed' \
                                        AND a.retired_into_album_id IS NULL \
                                        AND s.stat_revision = t.stat_revision";
    /// Analysed indexed tracks at version `?1` whose `local_album_id` is in JSON array `?2`,
    /// driven from `json_each` -> `idx_local_tracks_album_availability` -> PK `library_sound_analyses`.
    pub(super) ANALYSED_TRACKS_IN_ALBUMS = "SELECT COUNT(*) \
                                            FROM json_each(?2) q \
                                            JOIN local_albums a ON a.id = q.value AND a.retired_into_album_id IS NULL \
                                            JOIN local_tracks t INDEXED BY idx_local_tracks_album_availability \
                                              ON t.local_album_id = a.id AND t.availability = 'indexed' \
                                            JOIN library_sound_analyses s \
                                              ON s.local_track_id = t.id AND s.analysis_version = ?1 \
                                            WHERE s.outcome = 'analysed' \
                                              AND s.stat_revision = t.stat_revision";
    /// Analysed indexed tracks at version `?1` whose track id is in JSON array `?2`,
    /// driven from `json_each` -> PK `local_tracks` -> PK `local_albums` -> PK `library_sound_analyses`.
    pub(super) ANALYSED_TRACKS_IN_TRACKS = "SELECT COUNT(*) \
                                            FROM json_each(?2) q \
                                            JOIN local_tracks t ON t.id = q.value AND +t.availability = 'indexed' \
                                            JOIN local_albums a ON a.id = t.local_album_id AND a.retired_into_album_id IS NULL \
                                            JOIN library_sound_analyses s \
                                              ON s.local_track_id = t.id AND s.analysis_version = ?1 \
                                            WHERE s.outcome = 'analysed' \
                                              AND s.stat_revision = t.stat_revision";
    /// Mastering and audio-health aggregates across all measured indexed tracks on
    /// live albums (every output term requires a matching `library_loudness_measurements`
    /// row, so driving from `m` reaches `local_tracks` and `local_albums` by PK).
    pub(super) MASTERING_STATS_ALL = "SELECT \
        COALESCE(SUM(CASE \
            WHEN m.outcome = 'measured' \
             AND (CASE WHEN LOWER(COALESCE(t.file_format, '')) = 'm4a' AND t.bit_depth IS NOT NULL THEN 'alac' ELSE LOWER(COALESCE(t.file_format, '')) END) IN ('flac','alac','wav','aiff','aif','ape','wv','dsf','dff') \
             AND m.transcode_verdict IS NOT 'suspect' \
             AND m.flac_md5_status IS NOT 'fail' \
             AND COALESCE(m.bit_depth_padded, 0) = 0 \
            THEN 1 ELSE 0 END), 0) AS verified_lossless, \
        COALESCE(SUM(CASE WHEN m.outcome = 'measured' AND m.dr_score IS NOT NULL THEN m.dr_score ELSE 0.0 END), 0.0) AS dr_sum, \
        COALESCE(SUM(CASE WHEN m.outcome = 'measured' AND m.dr_score IS NOT NULL THEN 1 ELSE 0 END), 0) AS dr_count, \
        COALESCE(SUM(CASE \
            WHEN m.flac_md5_status = 'fail' \
              OR m.outcome = 'unmeasurable' \
              OR m.transcode_verdict = 'suspect' \
              OR m.bit_depth_padded = 1 \
            THEN 1 ELSE 0 END), 0) AS audio_health_issues \
        FROM library_loudness_measurements m \
        JOIN local_tracks t ON t.id = m.local_track_id \
          AND t.stat_revision = m.stat_revision \
          AND +t.availability = 'indexed' \
        JOIN local_albums a ON a.id = t.local_album_id \
          AND a.retired_into_album_id IS NULL";
    /// Mastering and audio-health aggregates for indexed tracks whose `local_album_id` is in JSON array `?1`,
    /// driven from `json_each` -> `idx_local_tracks_album_availability` (used both for `Own` libraries
    /// and exact `ALL - IN(hidden)` subtraction in `Whole` mode without correlated `NOT IN`).
    pub(super) MASTERING_STATS_IN_ALBUMS = "SELECT \
        COALESCE(SUM(CASE \
            WHEN m.outcome = 'measured' \
             AND (CASE WHEN LOWER(COALESCE(t.file_format, '')) = 'm4a' AND t.bit_depth IS NOT NULL THEN 'alac' ELSE LOWER(COALESCE(t.file_format, '')) END) IN ('flac','alac','wav','aiff','aif','ape','wv','dsf','dff') \
             AND m.transcode_verdict IS NOT 'suspect' \
             AND m.flac_md5_status IS NOT 'fail' \
             AND COALESCE(m.bit_depth_padded, 0) = 0 \
            THEN 1 ELSE 0 END), 0) AS verified_lossless, \
        COALESCE(SUM(CASE WHEN m.outcome = 'measured' AND m.dr_score IS NOT NULL THEN m.dr_score ELSE 0.0 END), 0.0) AS dr_sum, \
        COALESCE(SUM(CASE WHEN m.outcome = 'measured' AND m.dr_score IS NOT NULL THEN 1 ELSE 0 END), 0) AS dr_count, \
        COALESCE(SUM(CASE \
            WHEN m.local_track_id IS NOT NULL AND ( \
                m.flac_md5_status = 'fail' \
                OR m.outcome = 'unmeasurable' \
                OR m.transcode_verdict = 'suspect' \
                OR m.bit_depth_padded = 1 \
            ) THEN 1 ELSE 0 END), 0) AS audio_health_issues \
        FROM json_each(?1) q \
        JOIN local_albums a ON a.id = q.value AND a.retired_into_album_id IS NULL \
        JOIN local_tracks t INDEXED BY idx_local_tracks_album_availability \
          ON t.local_album_id = a.id AND t.availability = 'indexed' \
        LEFT JOIN library_loudness_measurements m \
          ON m.local_track_id = t.id AND m.stat_revision = t.stat_revision";
    /// Mastering and audio-health aggregates for indexed tracks whose track id
    /// is in JSON array `?1`, driven from `json_each` -> PK `local_tracks`.
    pub(super) MASTERING_STATS_IN_TRACKS = "SELECT \
        COALESCE(SUM(CASE \
            WHEN m.outcome = 'measured' \
             AND (CASE WHEN LOWER(COALESCE(t.file_format, '')) = 'm4a' AND t.bit_depth IS NOT NULL THEN 'alac' ELSE LOWER(COALESCE(t.file_format, '')) END) IN ('flac','alac','wav','aiff','aif','ape','wv','dsf','dff') \
             AND m.transcode_verdict IS NOT 'suspect' \
             AND m.flac_md5_status IS NOT 'fail' \
             AND COALESCE(m.bit_depth_padded, 0) = 0 \
            THEN 1 ELSE 0 END), 0) AS verified_lossless, \
        COALESCE(SUM(CASE WHEN m.outcome = 'measured' AND m.dr_score IS NOT NULL THEN m.dr_score ELSE 0.0 END), 0.0) AS dr_sum, \
        COALESCE(SUM(CASE WHEN m.outcome = 'measured' AND m.dr_score IS NOT NULL THEN 1 ELSE 0 END), 0) AS dr_count, \
        COALESCE(SUM(CASE \
            WHEN m.local_track_id IS NOT NULL AND ( \
                m.flac_md5_status = 'fail' \
                OR m.outcome = 'unmeasurable' \
                OR m.transcode_verdict = 'suspect' \
                OR m.bit_depth_padded = 1 \
            ) THEN 1 ELSE 0 END), 0) AS audio_health_issues \
        FROM json_each(?1) q \
        JOIN local_tracks t ON t.id = q.value AND +t.availability = 'indexed' \
        JOIN local_albums a ON a.id = t.local_album_id AND a.retired_into_album_id IS NULL \
        LEFT JOIN library_loudness_measurements m \
          ON m.local_track_id = t.id AND m.stat_revision = t.stat_revision";
    pub(super) row MasteringStatsRow for [
        MASTERING_STATS_ALL,
        MASTERING_STATS_IN_ALBUMS,
        MASTERING_STATS_IN_TRACKS
    ] {
        verified_lossless: i64,
        dr_sum: f64,
        dr_count: i64,
        audio_health_issues: i64,
    }
}

/// Silence unused import warning when `CuratedSoundTag` is only referenced via
/// parameter binding in sibling modules.
const _: Option<CuratedSoundTag> = None;

/// `TRACK_DISPLAYS`.
pub(super) fn track_displays(kept: Keep) -> String {
    format!(
        "SELECT t.id AS track_id, t.title AS title, \
         COALESCE(NULLIF(t.artist_name, ''), t.album_artist_name, '') AS artist_name, \
         t.local_album_id AS album_id, t.album_title AS album_title, \
         t.duration_seconds AS duration_seconds, \
         t.disc_number AS disc_number, \
         t.track_number AS track_number \
         FROM local_tracks t \
         WHERE t.id IN (SELECT value FROM json_each(?1)){}",
        keep(kept)
    )
}

/// `BENCH_SEED`.
pub(super) fn bench_seed(kept: Keep) -> String {
    format!("{BENCH_SEED_HEAD}{}{BENCH_SEED_TAIL}", keep(kept))
}

/// The read rule on track `t` when `kept` is the person's library.
fn keep(kept: Keep) -> &'static str {
    match kept {
        Keep::Everything => "",
        Keep::Mine => concat!(" AND ", crate::view_sees_album!("t", "local_album_id")),
        Keep::MineSongs => concat!(" AND ", crate::view_sees_track!("t")),
    }
}
