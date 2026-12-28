//! Admin Audio Health queries: backfill progress, sparse category counts,
//! and split first-page / cursor-page keyset listings driven strictly by the
//! partial indexes added in migration 0247.

use crate::tags::forensics::{FlacMd5Status, TranscodeVerdict, UnmeasurableReason};

macro_rules! health_select {
    ($index:literal, $predicate:literal, $cursor_clause:literal, $limit:literal) => {
        concat!(
            "SELECT m.local_track_id AS track_id, t.local_album_id AS album_id, \
             t.title AS track_title, COALESCE(a.title, '') AS album_title, \
             COALESCE(NULLIF(trim(t.artist_name), ''), COALESCE(an.display_name, a.album_artist_name, '')) AS artist_name, \
             t.relative_path AS relative_path, t.file_format AS file_format, \
             t.sample_rate AS sample_rate, t.bit_depth AS bit_depth, \
             m.measured_at AS event_at, \
             m.unmeasurable_reason AS unmeasurable_reason, \
             m.flac_md5_status AS flac_md5_status, \
             m.transcode_verdict AS transcode_verdict, \
             m.spectral_cutoff_hz AS spectral_cutoff_hz, \
             m.transcode_confidence AS transcode_confidence, \
             m.effective_bit_depth AS effective_bit_depth, \
             m.dr_score AS dr_score, \
             0 AS playback_fail_count \
             FROM library_loudness_measurements m INDEXED BY ",
            $index,
            " CROSS JOIN local_tracks t ON t.id = m.local_track_id \
             CROSS JOIN local_albums a ON a.id = t.local_album_id \
             LEFT JOIN local_artists an ON an.id = a.album_artist_id \
             WHERE ",
            $predicate,
            $cursor_clause,
            " AND +t.availability = 'indexed' \
             AND m.stat_revision = t.stat_revision \
             ORDER BY m.measured_at DESC, m.local_track_id DESC \
             LIMIT ",
            $limit
        )
    };
}

macro_rules! health_count {
    ($index:literal, $predicate:literal) => {
        concat!(
            "SELECT COUNT(*) AS count \
             FROM library_loudness_measurements m INDEXED BY ",
            $index,
            " CROSS JOIN local_tracks t ON t.id = m.local_track_id \
             WHERE ",
            $predicate,
            " AND +t.availability = 'indexed' \
             AND m.stat_revision = t.stat_revision"
        )
    };
}

droppedneedle_kernel::sql! {
    /// Total indexed tracks from the pre-aggregated format stats table (O(1)).
    pub(super) TOTAL_INDEXED = "SELECT COALESCE(SUM(indexed_tracks), 0) AS count \
                                FROM catalog_track_format_stats";
    /// Tracks measured at >= `?1` (covering index scan on `idx_loudness_version_outcome`).
    pub(super) MEASURED_V3 = "SELECT COUNT(*) AS count \
                              FROM library_loudness_measurements INDEXED BY idx_loudness_version_outcome \
                              WHERE measure_version >= ?1 AND outcome = 'measured'";
    /// Tracks with corrupt FLAC MD5 currently indexed at matching stat revision.
    pub(super) COUNT_CORRUPT_MD5 = (health_count!(
        "idx_loudness_issues_corrupt_md5",
        "m.flac_md5_status = 'fail'"
    ));
    /// Unmeasurable tracks currently indexed at matching stat revision.
    pub(super) COUNT_UNMEASURABLE = (health_count!(
        "idx_loudness_issues_unmeasurable",
        "m.outcome = 'unmeasurable'"
    ));
    /// Suspect lossless transcode tracks currently indexed at matching stat revision.
    pub(super) COUNT_SUSPECT_TRANSCODE = (health_count!(
        "idx_loudness_issues_transcode",
        "m.transcode_verdict = 'suspect'"
    ));
    /// Padded 24-bit tracks currently indexed at matching stat revision.
    pub(super) COUNT_PADDED_BIT_DEPTH = (health_count!(
        "idx_loudness_issues_padded",
        "m.bit_depth_padded = 1"
    ));
    /// Distinct indexed tracks with recorded playback failures since import.
    pub(super) COUNT_PLAYBACK_FAILED = "WITH failed_tracks AS MATERIALIZED ( \
                                        SELECT e.local_track_id AS track_id, MAX(e.ended_at) AS event_at \
                                        FROM media_playback_events e INDEXED BY idx_media_playback_events_failed_track \
                                        WHERE e.ended_by = 'failed' AND e.local_track_id IS NOT NULL \
                                        GROUP BY e.local_track_id) \
                                        SELECT COUNT(*) AS count \
                                        FROM failed_tracks f \
                                        CROSS JOIN local_tracks t ON t.id = f.track_id \
                                        WHERE +t.availability = 'indexed' \
                                        AND f.event_at >= t.imported_at";
    pub(super) row CountRow for [
        TOTAL_INDEXED,
        MEASURED_V3,
        COUNT_CORRUPT_MD5,
        COUNT_UNMEASURABLE,
        COUNT_SUSPECT_TRANSCODE,
        COUNT_PADDED_BIT_DEPTH,
        COUNT_PLAYBACK_FAILED
    ] {
        count: i64,
    }

    pub(super) LIST_CORRUPT_MD5_FIRST = (health_select!(
        "idx_loudness_issues_corrupt_md5",
        "m.flac_md5_status = 'fail'",
        "",
        "?1"
    ));
    pub(super) LIST_CORRUPT_MD5_CURSOR = (health_select!(
        "idx_loudness_issues_corrupt_md5",
        "m.flac_md5_status = 'fail'",
        " AND m.measured_at <= ?1 AND (m.measured_at < ?1 OR m.local_track_id < ?2)",
        "?3"
    ));

    pub(super) LIST_UNMEASURABLE_FIRST = (health_select!(
        "idx_loudness_issues_unmeasurable",
        "m.outcome = 'unmeasurable'",
        "",
        "?1"
    ));
    pub(super) LIST_UNMEASURABLE_CURSOR = (health_select!(
        "idx_loudness_issues_unmeasurable",
        "m.outcome = 'unmeasurable'",
        " AND m.measured_at <= ?1 AND (m.measured_at < ?1 OR m.local_track_id < ?2)",
        "?3"
    ));

    pub(super) LIST_SUSPECT_TRANSCODE_FIRST = (health_select!(
        "idx_loudness_issues_transcode",
        "m.transcode_verdict = 'suspect'",
        "",
        "?1"
    ));
    pub(super) LIST_SUSPECT_TRANSCODE_CURSOR = (health_select!(
        "idx_loudness_issues_transcode",
        "m.transcode_verdict = 'suspect'",
        " AND m.measured_at <= ?1 AND (m.measured_at < ?1 OR m.local_track_id < ?2)",
        "?3"
    ));
    pub(super) LIST_SUSPECT_TRANSCODE_ALL_FIRST = (health_select!(
        "idx_loudness_issues_transcode",
        "m.transcode_verdict = 'suspect' AND m.flac_md5_status IS NOT 'fail' \
         AND NOT EXISTS (SELECT 1 FROM media_playback_events e INDEXED BY idx_media_playback_events_failed_track \
         WHERE e.ended_by = 'failed' AND e.local_track_id = t.id AND e.ended_at >= t.imported_at)",
        "",
        "?1"
    ));
    pub(super) LIST_SUSPECT_TRANSCODE_ALL_CURSOR = (health_select!(
        "idx_loudness_issues_transcode",
        "m.transcode_verdict = 'suspect' AND m.flac_md5_status IS NOT 'fail' \
         AND NOT EXISTS (SELECT 1 FROM media_playback_events e INDEXED BY idx_media_playback_events_failed_track \
         WHERE e.ended_by = 'failed' AND e.local_track_id = t.id AND e.ended_at >= t.imported_at)",
        " AND m.measured_at <= ?1 AND (m.measured_at < ?1 OR m.local_track_id < ?2)",
        "?3"
    ));

    pub(super) LIST_PADDED_BIT_DEPTH_FIRST = (health_select!(
        "idx_loudness_issues_padded",
        "m.bit_depth_padded = 1",
        "",
        "?1"
    ));
    pub(super) LIST_PADDED_BIT_DEPTH_CURSOR = (health_select!(
        "idx_loudness_issues_padded",
        "m.bit_depth_padded = 1",
        " AND m.measured_at <= ?1 AND (m.measured_at < ?1 OR m.local_track_id < ?2)",
        "?3"
    ));
    pub(super) LIST_PADDED_BIT_DEPTH_ALL_FIRST = (health_select!(
        "idx_loudness_issues_padded",
        "m.bit_depth_padded = 1 AND m.flac_md5_status IS NOT 'fail' AND m.transcode_verdict IS NOT 'suspect' \
         AND NOT EXISTS (SELECT 1 FROM media_playback_events e INDEXED BY idx_media_playback_events_failed_track \
         WHERE e.ended_by = 'failed' AND e.local_track_id = t.id AND e.ended_at >= t.imported_at)",
        "",
        "?1"
    ));
    pub(super) LIST_PADDED_BIT_DEPTH_ALL_CURSOR = (health_select!(
        "idx_loudness_issues_padded",
        "m.bit_depth_padded = 1 AND m.flac_md5_status IS NOT 'fail' AND m.transcode_verdict IS NOT 'suspect' \
         AND NOT EXISTS (SELECT 1 FROM media_playback_events e INDEXED BY idx_media_playback_events_failed_track \
         WHERE e.ended_by = 'failed' AND e.local_track_id = t.id AND e.ended_at >= t.imported_at)",
        " AND m.measured_at <= ?1 AND (m.measured_at < ?1 OR m.local_track_id < ?2)",
        "?3"
    ));

    pub(super) LIST_PLAYBACK_FAILED_FIRST = "WITH failed_tracks AS MATERIALIZED ( \
        SELECT e.local_track_id AS track_id, COUNT(*) AS playback_fail_count, MAX(e.ended_at) AS event_at \
        FROM media_playback_events e INDEXED BY idx_media_playback_events_failed_track \
        WHERE e.ended_by = 'failed' AND e.local_track_id IS NOT NULL \
        GROUP BY e.local_track_id) \
        SELECT f.track_id, t.local_album_id AS album_id, \
        t.title AS track_title, COALESCE(a.title, '') AS album_title, \
        COALESCE(NULLIF(trim(t.artist_name), ''), COALESCE(an.display_name, a.album_artist_name, '')) AS artist_name, \
        t.relative_path AS relative_path, t.file_format AS file_format, \
        t.sample_rate AS sample_rate, t.bit_depth AS bit_depth, \
        f.event_at AS event_at, \
        m.unmeasurable_reason AS unmeasurable_reason, \
        m.flac_md5_status AS flac_md5_status, \
        m.transcode_verdict AS transcode_verdict, \
        m.spectral_cutoff_hz AS spectral_cutoff_hz, \
        m.transcode_confidence AS transcode_confidence, \
        m.effective_bit_depth AS effective_bit_depth, \
        m.dr_score AS dr_score, \
        f.playback_fail_count AS playback_fail_count \
        FROM failed_tracks f \
        CROSS JOIN local_tracks t ON t.id = f.track_id \
        CROSS JOIN local_albums a ON a.id = t.local_album_id \
        LEFT JOIN local_artists an ON an.id = a.album_artist_id \
        LEFT JOIN library_loudness_measurements m ON m.local_track_id = t.id AND m.stat_revision = t.stat_revision \
        WHERE +t.availability = 'indexed' \
        AND f.event_at >= t.imported_at \
        ORDER BY f.event_at DESC, f.track_id DESC \
        LIMIT ?1";

    pub(super) LIST_PLAYBACK_FAILED_CURSOR = "WITH failed_tracks AS MATERIALIZED ( \
        SELECT e.local_track_id AS track_id, COUNT(*) AS playback_fail_count, MAX(e.ended_at) AS event_at \
        FROM media_playback_events e INDEXED BY idx_media_playback_events_failed_track \
        WHERE e.ended_by = 'failed' AND e.local_track_id IS NOT NULL \
        GROUP BY e.local_track_id) \
        SELECT f.track_id, t.local_album_id AS album_id, \
        t.title AS track_title, COALESCE(a.title, '') AS album_title, \
        COALESCE(NULLIF(trim(t.artist_name), ''), COALESCE(an.display_name, a.album_artist_name, '')) AS artist_name, \
        t.relative_path AS relative_path, t.file_format AS file_format, \
        t.sample_rate AS sample_rate, t.bit_depth AS bit_depth, \
        f.event_at AS event_at, \
        m.unmeasurable_reason AS unmeasurable_reason, \
        m.flac_md5_status AS flac_md5_status, \
        m.transcode_verdict AS transcode_verdict, \
        m.spectral_cutoff_hz AS spectral_cutoff_hz, \
        m.transcode_confidence AS transcode_confidence, \
        m.effective_bit_depth AS effective_bit_depth, \
        m.dr_score AS dr_score, \
        f.playback_fail_count AS playback_fail_count \
        FROM failed_tracks f \
        CROSS JOIN local_tracks t ON t.id = f.track_id \
        CROSS JOIN local_albums a ON a.id = t.local_album_id \
        LEFT JOIN local_artists an ON an.id = a.album_artist_id \
        LEFT JOIN library_loudness_measurements m ON m.local_track_id = t.id AND m.stat_revision = t.stat_revision \
        WHERE +t.availability = 'indexed' \
        AND f.event_at >= t.imported_at \
        AND (f.event_at < ?1 OR (f.event_at = ?1 AND f.track_id < ?2)) \
        ORDER BY f.event_at DESC, f.track_id DESC \
        LIMIT ?3";

    pub(super) LIST_PLAYBACK_FAILED_ALL_FIRST = "WITH failed_tracks AS MATERIALIZED ( \
        SELECT e.local_track_id AS track_id, COUNT(*) AS playback_fail_count, MAX(e.ended_at) AS event_at \
        FROM media_playback_events e INDEXED BY idx_media_playback_events_failed_track \
        WHERE e.ended_by = 'failed' AND e.local_track_id IS NOT NULL \
        GROUP BY e.local_track_id) \
        SELECT f.track_id, t.local_album_id AS album_id, \
        t.title AS track_title, COALESCE(a.title, '') AS album_title, \
        COALESCE(NULLIF(trim(t.artist_name), ''), COALESCE(an.display_name, a.album_artist_name, '')) AS artist_name, \
        t.relative_path AS relative_path, t.file_format AS file_format, \
        t.sample_rate AS sample_rate, t.bit_depth AS bit_depth, \
        f.event_at AS event_at, \
        m.unmeasurable_reason AS unmeasurable_reason, \
        m.flac_md5_status AS flac_md5_status, \
        m.transcode_verdict AS transcode_verdict, \
        m.spectral_cutoff_hz AS spectral_cutoff_hz, \
        m.transcode_confidence AS transcode_confidence, \
        m.effective_bit_depth AS effective_bit_depth, \
        m.dr_score AS dr_score, \
        f.playback_fail_count AS playback_fail_count \
        FROM failed_tracks f \
        CROSS JOIN local_tracks t ON t.id = f.track_id \
        CROSS JOIN local_albums a ON a.id = t.local_album_id \
        LEFT JOIN local_artists an ON an.id = a.album_artist_id \
        LEFT JOIN library_loudness_measurements m ON m.local_track_id = t.id AND m.stat_revision = t.stat_revision \
        WHERE +t.availability = 'indexed' \
        AND f.event_at >= t.imported_at \
        AND m.flac_md5_status IS NOT 'fail' \
        AND m.outcome IS NOT 'unmeasurable' \
        ORDER BY f.event_at DESC, f.track_id DESC \
        LIMIT ?1";

    pub(super) LIST_PLAYBACK_FAILED_ALL_CURSOR = "WITH failed_tracks AS MATERIALIZED ( \
        SELECT e.local_track_id AS track_id, COUNT(*) AS playback_fail_count, MAX(e.ended_at) AS event_at \
        FROM media_playback_events e INDEXED BY idx_media_playback_events_failed_track \
        WHERE e.ended_by = 'failed' AND e.local_track_id IS NOT NULL \
        GROUP BY e.local_track_id) \
        SELECT f.track_id, t.local_album_id AS album_id, \
        t.title AS track_title, COALESCE(a.title, '') AS album_title, \
        COALESCE(NULLIF(trim(t.artist_name), ''), COALESCE(an.display_name, a.album_artist_name, '')) AS artist_name, \
        t.relative_path AS relative_path, t.file_format AS file_format, \
        t.sample_rate AS sample_rate, t.bit_depth AS bit_depth, \
        f.event_at AS event_at, \
        m.unmeasurable_reason AS unmeasurable_reason, \
        m.flac_md5_status AS flac_md5_status, \
        m.transcode_verdict AS transcode_verdict, \
        m.spectral_cutoff_hz AS spectral_cutoff_hz, \
        m.transcode_confidence AS transcode_confidence, \
        m.effective_bit_depth AS effective_bit_depth, \
        m.dr_score AS dr_score, \
        f.playback_fail_count AS playback_fail_count \
        FROM failed_tracks f \
        CROSS JOIN local_tracks t ON t.id = f.track_id \
        CROSS JOIN local_albums a ON a.id = t.local_album_id \
        LEFT JOIN local_artists an ON an.id = a.album_artist_id \
        LEFT JOIN library_loudness_measurements m ON m.local_track_id = t.id AND m.stat_revision = t.stat_revision \
        WHERE +t.availability = 'indexed' \
        AND f.event_at >= t.imported_at \
        AND m.flac_md5_status IS NOT 'fail' \
        AND m.outcome IS NOT 'unmeasurable' \
        AND (f.event_at < ?1 OR (f.event_at = ?1 AND f.track_id < ?2)) \
        ORDER BY f.event_at DESC, f.track_id DESC \
        LIMIT ?3";

    pub(super) row HealthFindingRow for [
        LIST_CORRUPT_MD5_FIRST,
        LIST_CORRUPT_MD5_CURSOR,
        LIST_UNMEASURABLE_FIRST,
        LIST_UNMEASURABLE_CURSOR,
        LIST_SUSPECT_TRANSCODE_FIRST,
        LIST_SUSPECT_TRANSCODE_CURSOR,
        LIST_SUSPECT_TRANSCODE_ALL_FIRST,
        LIST_SUSPECT_TRANSCODE_ALL_CURSOR,
        LIST_PADDED_BIT_DEPTH_FIRST,
        LIST_PADDED_BIT_DEPTH_CURSOR,
        LIST_PADDED_BIT_DEPTH_ALL_FIRST,
        LIST_PADDED_BIT_DEPTH_ALL_CURSOR,
        LIST_PLAYBACK_FAILED_FIRST,
        LIST_PLAYBACK_FAILED_CURSOR,
        LIST_PLAYBACK_FAILED_ALL_FIRST,
        LIST_PLAYBACK_FAILED_ALL_CURSOR
    ] {
        track_id: String,
        album_id: String,
        track_title: String,
        album_title: String,
        artist_name: String,
        relative_path: String,
        file_format: Option<String>,
        sample_rate: Option<i64>,
        bit_depth: Option<i64>,
        event_at: i64,
        unmeasurable_reason: Option<UnmeasurableReason>,
        flac_md5_status: Option<FlacMd5Status>,
        transcode_verdict: Option<TranscodeVerdict>,
        spectral_cutoff_hz: Option<i64>,
        transcode_confidence: Option<f64>,
        effective_bit_depth: Option<i64>,
        dr_score: Option<f64>,
        playback_fail_count: i64,
    }
}
