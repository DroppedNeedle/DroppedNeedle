//! Admin Audio Health queries: backfill progress, sparse category counts,
//! smart 30-day playback failure radar, admin dismissals, and split
//! first-page / cursor-page keyset listings driven strictly by the partial
//! indexes added in migrations 0247 and 0248.

use droppedneedle_kernel::db::statement::ListLen;

use crate::tags::forensics::{FlacMd5Status, TranscodeVerdict, UnmeasurableReason};

macro_rules! not_dismissed {
    ($cat:literal) => {
        concat!(
            " AND NOT EXISTS (SELECT 1 FROM library_audio_health_dismissals dt \
               WHERE dt.local_track_id = t.id AND dt.category = '",
            $cat,
            "') \
             AND NOT EXISTS (SELECT 1 FROM library_audio_health_dismissals da \
               WHERE da.local_album_id = t.local_album_id AND da.category = '",
            $cat,
            "')"
        )
    };
}

macro_rules! active_playback_failed_exists {
    ($cutoff_bind:literal) => {
        concat!(
            "EXISTS ( \
               SELECT 1 FROM ( \
                 SELECT e.local_track_id AS tid, MAX(e.ended_at) AS last_fail \
                 FROM media_playback_events e INDEXED BY idx_media_playback_events_failed_track \
                 LEFT JOIN library_audio_health_dismissals dt \
                   ON dt.local_track_id = t.id AND dt.category = 'playback_failed' \
                 LEFT JOIN library_audio_health_dismissals da \
                   ON da.local_album_id = t.local_album_id AND da.category = 'playback_failed' \
                 WHERE e.ended_by = 'failed' \
                   AND e.local_track_id = t.id \
                   AND e.ended_at >= ",
            $cutoff_bind,
            " AND e.ended_at >= MAX( \
                       t.imported_at, \
                       COALESCE(CASE WHEN m.outcome = 'measured' AND m.flac_md5_status IS NOT 'fail' THEN m.measured_at END, 0) \
                   ) \
                   AND e.ended_at > COALESCE(dt.dismissed_at, 0) \
                   AND e.ended_at > COALESCE(da.dismissed_at, 0) \
                 GROUP BY e.local_track_id \
                 HAVING COUNT(*) >= 2 \
               ) rf \
               WHERE NOT EXISTS ( \
                   SELECT 1 FROM media_playback_events ok INDEXED BY idx_media_playback_events_finished_track \
                   WHERE ok.local_track_id = rf.tid \
                     AND ok.ended_by = 'finished' \
                     AND ok.ended_at > rf.last_fail \
               ) \
             )"
        )
    };
}

macro_rules! failed_tracks_cte {
    ($cutoff_bind:literal) => {
        concat!(
            "WITH raw_failed AS ( \
               SELECT e.local_track_id AS track_id, COUNT(*) AS playback_fail_count, MAX(e.ended_at) AS event_at \
               FROM media_playback_events e INDEXED BY idx_media_playback_events_failed_track \
               CROSS JOIN local_tracks t ON t.id = e.local_track_id \
               LEFT JOIN library_loudness_measurements m \
                 ON m.local_track_id = t.id AND m.stat_revision = t.stat_revision \
               LEFT JOIN library_audio_health_dismissals dt \
                 ON dt.local_track_id = t.id AND dt.category = 'playback_failed' \
               LEFT JOIN library_audio_health_dismissals da \
                 ON da.local_album_id = t.local_album_id AND da.category = 'playback_failed' \
               WHERE e.ended_by = 'failed' \
                 AND e.local_track_id IS NOT NULL \
                 AND e.ended_at >= ",
            $cutoff_bind,
            " AND +t.availability = 'indexed' \
                 AND e.ended_at >= MAX( \
                     t.imported_at, \
                     COALESCE(CASE WHEN m.outcome = 'measured' AND m.flac_md5_status IS NOT 'fail' THEN m.measured_at END, 0) \
                 ) \
                 AND e.ended_at > COALESCE(dt.dismissed_at, 0) \
                 AND e.ended_at > COALESCE(da.dismissed_at, 0) \
               GROUP BY e.local_track_id \
               HAVING COUNT(*) >= 2 \
             ), \
             failed_tracks AS MATERIALIZED ( \
               SELECT rf.track_id, rf.playback_fail_count, rf.event_at \
               FROM raw_failed rf \
               WHERE NOT EXISTS ( \
                   SELECT 1 FROM media_playback_events ok INDEXED BY idx_media_playback_events_finished_track \
                   WHERE ok.local_track_id = rf.track_id \
                     AND ok.ended_by = 'finished' \
                     AND ok.ended_at > rf.event_at \
               ) \
             ) "
        )
    };
}

macro_rules! health_select {
    ($index:literal, $predicate:expr, $cursor_clause:literal, $limit:literal) => {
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
    ($index:literal, $predicate:expr) => {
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
    /// Indexed tracks measured at >= `?1`, computed via covering-index count
    /// minus sparse non-indexed (`missing`/`excluded`) rows so 100k libraries
    /// never dereference fat BLOB rows on Audio Health page loads.
    pub(super) MEASURED_V3 = "SELECT MAX( \
                                  0, \
                                  (SELECT COUNT(*) \
                                   FROM library_loudness_measurements INDEXED BY idx_loudness_version_outcome \
                                   WHERE measure_version >= ?1 AND outcome = 'measured') \
                                  - (SELECT COUNT(*) \
                                     FROM local_tracks t INDEXED BY idx_local_tracks_non_indexed \
                                     CROSS JOIN library_loudness_measurements m ON m.local_track_id = t.id \
                                     WHERE t.availability != 'indexed' \
                                       AND m.measure_version >= ?1 \
                                       AND m.outcome = 'measured') \
                              ) AS count";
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
    /// Active non-dismissed suspect lossless transcodes currently indexed.
    pub(super) COUNT_SUSPECT_TRANSCODE = (health_count!(
        "idx_loudness_issues_transcode",
        concat!("m.transcode_verdict = 'suspect'", not_dismissed!("suspect_transcode"))
    ));
    /// Active non-dismissed suspect transcodes not already covered by higher-priority categories.
    pub(super) COUNT_SUSPECT_TRANSCODE_DISJOINT = (health_count!(
        "idx_loudness_issues_transcode",
        concat!(
            "m.transcode_verdict = 'suspect' AND m.flac_md5_status IS NOT 'fail' AND NOT ",
            active_playback_failed_exists!("?1"),
            not_dismissed!("suspect_transcode")
        )
    ));
    /// Active non-dismissed padded 24-bit tracks currently indexed.
    pub(super) COUNT_PADDED_BIT_DEPTH = (health_count!(
        "idx_loudness_issues_padded",
        concat!("m.bit_depth_padded = 1", not_dismissed!("padded_bit_depth"))
    ));
    /// Active non-dismissed padded tracks not already covered by higher-priority categories.
    pub(super) COUNT_PADDED_BIT_DEPTH_DISJOINT = (health_count!(
        "idx_loudness_issues_padded",
        concat!(
            "m.bit_depth_padded = 1 AND m.flac_md5_status IS NOT 'fail' \
             AND (m.transcode_verdict IS NOT 'suspect' OR EXISTS (SELECT 1 FROM library_audio_health_dismissals dt WHERE dt.local_track_id = t.id AND dt.category = 'suspect_transcode') OR EXISTS (SELECT 1 FROM library_audio_health_dismissals da WHERE da.local_album_id = t.local_album_id AND da.category = 'suspect_transcode')) \
             AND NOT ",
            active_playback_failed_exists!("?1"),
            not_dismissed!("padded_bit_depth")
        )
    ));
    /// Active non-dismissed upsampled hi-res tracks (informational).
    pub(super) COUNT_UPSAMPLED_HIRES = (health_count!(
        "idx_loudness_issues_upsampled",
        concat!("m.transcode_verdict = 'upsampled_hires'", not_dismissed!("upsampled_hires"))
    ));
    /// Active non-dismissed upsampled hi-res tracks not covered by higher-priority categories.
    pub(super) COUNT_UPSAMPLED_HIRES_DISJOINT = (health_count!(
        "idx_loudness_issues_upsampled",
        concat!(
            "m.transcode_verdict = 'upsampled_hires' AND m.flac_md5_status IS NOT 'fail' \
             AND (m.bit_depth_padded IS NOT 1 OR EXISTS (SELECT 1 FROM library_audio_health_dismissals dt WHERE dt.local_track_id = t.id AND dt.category = 'padded_bit_depth') OR EXISTS (SELECT 1 FROM library_audio_health_dismissals da WHERE da.local_album_id = t.local_album_id AND da.category = 'padded_bit_depth')) \
             AND NOT ",
            active_playback_failed_exists!("?1"),
            not_dismissed!("upsampled_hires")
        )
    ));
    /// Distinct indexed tracks with >=2 active unrecovered playback failures in the last 30 days.
    pub(super) COUNT_PLAYBACK_FAILED = (concat!(
        failed_tracks_cte!("?1"),
        "SELECT COUNT(*) AS count FROM failed_tracks"
    ));
    /// Distinct active playback-failed tracks NOT already counted as corrupt_md5 or unmeasurable
    /// so `attention_count` never double-counts overlapping tracks.
    pub(super) COUNT_PLAYBACK_FAILED_ATTENTION = (concat!(
        failed_tracks_cte!("?1"),
        "SELECT COUNT(*) AS count \
         FROM failed_tracks f \
         CROSS JOIN local_tracks t ON t.id = f.track_id \
         LEFT JOIN library_loudness_measurements m \
           ON m.local_track_id = t.id AND m.stat_revision = t.stat_revision \
         WHERE m.flac_md5_status IS NOT 'fail' AND m.outcome IS NOT 'unmeasurable'"
    ));
    pub(super) row CountRow for [
        TOTAL_INDEXED,
        MEASURED_V3,
        COUNT_CORRUPT_MD5,
        COUNT_UNMEASURABLE,
        COUNT_SUSPECT_TRANSCODE,
        COUNT_SUSPECT_TRANSCODE_DISJOINT,
        COUNT_PADDED_BIT_DEPTH,
        COUNT_PADDED_BIT_DEPTH_DISJOINT,
        COUNT_UPSAMPLED_HIRES,
        COUNT_UPSAMPLED_HIRES_DISJOINT,
        COUNT_PLAYBACK_FAILED,
        COUNT_PLAYBACK_FAILED_ATTENTION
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
        concat!("m.transcode_verdict = 'suspect'", not_dismissed!("suspect_transcode")),
        "",
        "?1"
    ));
    pub(super) LIST_SUSPECT_TRANSCODE_CURSOR = (health_select!(
        "idx_loudness_issues_transcode",
        concat!("m.transcode_verdict = 'suspect'", not_dismissed!("suspect_transcode")),
        " AND m.measured_at <= ?1 AND (m.measured_at < ?1 OR m.local_track_id < ?2)",
        "?3"
    ));
    pub(super) LIST_SUSPECT_TRANSCODE_ALL_FIRST = (health_select!(
        "idx_loudness_issues_transcode",
        concat!(
            "m.transcode_verdict = 'suspect' AND m.flac_md5_status IS NOT 'fail' AND NOT ",
            active_playback_failed_exists!("?1"),
            not_dismissed!("suspect_transcode")
        ),
        "",
        "?2"
    ));
    pub(super) LIST_SUSPECT_TRANSCODE_ALL_CURSOR = (health_select!(
        "idx_loudness_issues_transcode",
        concat!(
            "m.transcode_verdict = 'suspect' AND m.flac_md5_status IS NOT 'fail' AND NOT ",
            active_playback_failed_exists!("?1"),
            not_dismissed!("suspect_transcode")
        ),
        " AND m.measured_at <= ?2 AND (m.measured_at < ?2 OR m.local_track_id < ?3)",
        "?4"
    ));

    pub(super) LIST_PADDED_BIT_DEPTH_FIRST = (health_select!(
        "idx_loudness_issues_padded",
        concat!("m.bit_depth_padded = 1", not_dismissed!("padded_bit_depth")),
        "",
        "?1"
    ));
    pub(super) LIST_PADDED_BIT_DEPTH_CURSOR = (health_select!(
        "idx_loudness_issues_padded",
        concat!("m.bit_depth_padded = 1", not_dismissed!("padded_bit_depth")),
        " AND m.measured_at <= ?1 AND (m.measured_at < ?1 OR m.local_track_id < ?2)",
        "?3"
    ));
    pub(super) LIST_PADDED_BIT_DEPTH_ALL_FIRST = (health_select!(
        "idx_loudness_issues_padded",
        concat!(
            "m.bit_depth_padded = 1 AND m.flac_md5_status IS NOT 'fail' \
             AND (m.transcode_verdict IS NOT 'suspect' OR EXISTS (SELECT 1 FROM library_audio_health_dismissals dt WHERE dt.local_track_id = t.id AND dt.category = 'suspect_transcode') OR EXISTS (SELECT 1 FROM library_audio_health_dismissals da WHERE da.local_album_id = t.local_album_id AND da.category = 'suspect_transcode')) \
             AND NOT ",
            active_playback_failed_exists!("?1"),
            not_dismissed!("padded_bit_depth")
        ),
        "",
        "?2"
    ));
    pub(super) LIST_PADDED_BIT_DEPTH_ALL_CURSOR = (health_select!(
        "idx_loudness_issues_padded",
        concat!(
            "m.bit_depth_padded = 1 AND m.flac_md5_status IS NOT 'fail' \
             AND (m.transcode_verdict IS NOT 'suspect' OR EXISTS (SELECT 1 FROM library_audio_health_dismissals dt WHERE dt.local_track_id = t.id AND dt.category = 'suspect_transcode') OR EXISTS (SELECT 1 FROM library_audio_health_dismissals da WHERE da.local_album_id = t.local_album_id AND da.category = 'suspect_transcode')) \
             AND NOT ",
            active_playback_failed_exists!("?1"),
            not_dismissed!("padded_bit_depth")
        ),
        " AND m.measured_at <= ?2 AND (m.measured_at < ?2 OR m.local_track_id < ?3)",
        "?4"
    ));

    pub(super) LIST_UPSAMPLED_HIRES_FIRST = (health_select!(
        "idx_loudness_issues_upsampled",
        concat!("m.transcode_verdict = 'upsampled_hires'", not_dismissed!("upsampled_hires")),
        "",
        "?1"
    ));
    pub(super) LIST_UPSAMPLED_HIRES_CURSOR = (health_select!(
        "idx_loudness_issues_upsampled",
        concat!("m.transcode_verdict = 'upsampled_hires'", not_dismissed!("upsampled_hires")),
        " AND m.measured_at <= ?1 AND (m.measured_at < ?1 OR m.local_track_id < ?2)",
        "?3"
    ));
    pub(super) LIST_UPSAMPLED_HIRES_ALL_FIRST = (health_select!(
        "idx_loudness_issues_upsampled",
        concat!(
            "m.transcode_verdict = 'upsampled_hires' AND m.flac_md5_status IS NOT 'fail' \
             AND (m.bit_depth_padded IS NOT 1 OR EXISTS (SELECT 1 FROM library_audio_health_dismissals dt WHERE dt.local_track_id = t.id AND dt.category = 'padded_bit_depth') OR EXISTS (SELECT 1 FROM library_audio_health_dismissals da WHERE da.local_album_id = t.local_album_id AND da.category = 'padded_bit_depth')) \
             AND NOT ",
            active_playback_failed_exists!("?1"),
            not_dismissed!("upsampled_hires")
        ),
        "",
        "?2"
    ));
    pub(super) LIST_UPSAMPLED_HIRES_ALL_CURSOR = (health_select!(
        "idx_loudness_issues_upsampled",
        concat!(
            "m.transcode_verdict = 'upsampled_hires' AND m.flac_md5_status IS NOT 'fail' \
             AND (m.bit_depth_padded IS NOT 1 OR EXISTS (SELECT 1 FROM library_audio_health_dismissals dt WHERE dt.local_track_id = t.id AND dt.category = 'padded_bit_depth') OR EXISTS (SELECT 1 FROM library_audio_health_dismissals da WHERE da.local_album_id = t.local_album_id AND da.category = 'padded_bit_depth')) \
             AND NOT ",
            active_playback_failed_exists!("?1"),
            not_dismissed!("upsampled_hires")
        ),
        " AND m.measured_at <= ?2 AND (m.measured_at < ?2 OR m.local_track_id < ?3)",
        "?4"
    ));

    pub(super) LIST_PLAYBACK_FAILED_FIRST = (concat!(
        failed_tracks_cte!("?1"),
        "SELECT f.track_id, t.local_album_id AS album_id, \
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
         ORDER BY f.event_at DESC, f.track_id DESC \
         LIMIT ?2"
    ));

    pub(super) LIST_PLAYBACK_FAILED_CURSOR = (concat!(
        failed_tracks_cte!("?1"),
        "SELECT f.track_id, t.local_album_id AS album_id, \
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
         WHERE f.event_at < ?2 OR (f.event_at = ?2 AND f.track_id < ?3) \
         ORDER BY f.event_at DESC, f.track_id DESC \
         LIMIT ?4"
    ));

    pub(super) LIST_PLAYBACK_FAILED_ALL_FIRST = (concat!(
        failed_tracks_cte!("?1"),
        "SELECT f.track_id, t.local_album_id AS album_id, \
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
         WHERE m.flac_md5_status IS NOT 'fail' \
           AND m.outcome IS NOT 'unmeasurable' \
         ORDER BY f.event_at DESC, f.track_id DESC \
         LIMIT ?2"
    ));

    pub(super) LIST_PLAYBACK_FAILED_ALL_CURSOR = (concat!(
        failed_tracks_cte!("?1"),
        "SELECT f.track_id, t.local_album_id AS album_id, \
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
         WHERE m.flac_md5_status IS NOT 'fail' \
           AND m.outcome IS NOT 'unmeasurable' \
           AND (f.event_at < ?2 OR (f.event_at = ?2 AND f.track_id < ?3)) \
         ORDER BY f.event_at DESC, f.track_id DESC \
         LIMIT ?4"
    ));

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
        LIST_UPSAMPLED_HIRES_FIRST,
        LIST_UPSAMPLED_HIRES_CURSOR,
        LIST_UPSAMPLED_HIRES_ALL_FIRST,
        LIST_UPSAMPLED_HIRES_ALL_CURSOR,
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

    pub(super) UPSERT_TRACK_DISMISSAL = "INSERT INTO library_audio_health_dismissals \
                                         (local_track_id, local_album_id, category, dismissed_at) \
                                         VALUES (?1, NULL, ?2, ?3) \
                                         ON CONFLICT (local_track_id, category) WHERE local_track_id IS NOT NULL \
                                         DO UPDATE SET dismissed_at = excluded.dismissed_at";
    pub(super) UPSERT_ALBUM_DISMISSAL = "INSERT INTO library_audio_health_dismissals \
                                         (local_track_id, local_album_id, category, dismissed_at) \
                                         VALUES (NULL, ?1, ?2, ?3) \
                                         ON CONFLICT (local_album_id, category) WHERE local_album_id IS NOT NULL \
                                         DO UPDATE SET dismissed_at = excluded.dismissed_at";
    pub(super) DELETE_TRACK_DISMISSAL = "DELETE FROM library_audio_health_dismissals \
                                         WHERE local_track_id = ?1 AND category = ?2";
    pub(super) DELETE_ALBUM_DISMISSAL = "DELETE FROM library_audio_health_dismissals \
                                         WHERE local_album_id = ?1 AND category = ?2";
    pub(super) TRACK_EXISTS = "SELECT EXISTS (SELECT 1 FROM local_tracks WHERE id = ?1) AS count";
    pub(super) ALBUM_EXISTS = "SELECT EXISTS (SELECT 1 FROM local_albums WHERE id = ?1) AS count";

    /// Album identities and match flags for the albums in `ids`.
    family ALBUM_IDENTITIES_BY_IDS = album_identities_by_ids;
    /// Track replace metadata for the tracks in `ids`.
    family TRACK_REPLACE_META_BY_IDS = track_replace_meta_by_ids;
    /// Live albums owning any of `groups` (lowered release-group MBIDs).
    family ALBUM_IDS_BY_GROUPS = album_ids_by_groups;

    /// One album identity `ALBUM_IDENTITIES_BY_IDS` reads.
    pub(super) row AlbumIdentityRow for family [album_identities_by_ids] {
        local_album_id: String,
        release_group_mbid: String,
        release_mbid: Option<String>,
        is_named_group_differs: i64,
        is_chosen_edition_unfitted: i64,
        has_custom_edition: i64,
    }

    /// One track replace metadata `TRACK_REPLACE_META_BY_IDS` reads.
    pub(super) row TrackReplaceMetaRow for family [track_replace_meta_by_ids] {
        id: String,
        local_album_id: String,
        availability: String,
        title: String,
        album_title: String,
        artist_name: String,
        local_disc_number: i64,
        local_track_number: i64,
        medium_position: Option<i64>,
        release_track_position: Option<i64>,
        track_release_mbid: Option<String>,
        release_track_mbid: Option<String>,
        embedded_release_track_mbid: Option<String>,
        recording_mbid: Option<String>,
    }

    /// One album id `ALBUM_IDS_BY_GROUPS` reads.
    pub(super) row AlbumIdByGroupRow for family [album_ids_by_groups] {
        group_mbid: String,
        local_album_id: String,
    }
}

/// Album identities and match flags for the albums in `ids`.
pub(super) fn album_identities_by_ids(ids: ListLen) -> String {
    format!(
        "SELECT ai.local_album_id, ai.release_group_mbid, ai.release_mbid, \
         ({}) AS is_named_group_differs, \
         ({}) AS is_chosen_edition_unfitted, \
         EXISTS (SELECT 1 FROM library_custom_edition_active ce \
                 WHERE ce.local_album_id = ai.local_album_id) AS has_custom_edition \
         FROM local_album_external_identities ai \
         WHERE ai.provider = 'musicbrainz' \
           AND ai.local_album_id IN ({})",
        crate::named_group_guess!("ai.local_album_id"),
        crate::chosen_edition_unfitted!("ai.local_album_id"),
        ids.marks()
    )
}

/// Track replace metadata for the tracks in `ids`.
pub(super) fn track_replace_meta_by_ids(ids: ListLen) -> String {
    format!(
        "SELECT t.id, t.local_album_id, t.availability, t.title, \
         COALESCE(a.title, '') AS album_title, \
         COALESCE(NULLIF(trim(an.display_name), ''), COALESCE(a.album_artist_name, t.artist_name, '')) AS artist_name, \
         t.disc_number AS local_disc_number, t.track_number AS local_track_number, \
         ti.medium_position, ti.release_track_position, \
         ti.release_mbid AS track_release_mbid, \
         ti.release_track_mbid, t.embedded_release_track_mbid, \
         {} AS recording_mbid \
         FROM local_tracks t \
         CROSS JOIN local_albums a ON a.id = t.local_album_id \
         LEFT JOIN local_artists an ON an.id = a.album_artist_id \
         LEFT JOIN local_track_external_identities ti \
           ON ti.local_track_id = t.id AND ti.provider = 'musicbrainz' \
         WHERE t.id IN ({})",
        crate::recording_mbid!("ti", "t"),
        ids.marks()
    )
}

/// Live albums owning any of `groups` (lowered release-group MBIDs).
pub(super) fn album_ids_by_groups(groups: ListLen) -> String {
    format!(
        "SELECT lower(ai.release_group_mbid) AS group_mbid, ai.local_album_id \
         FROM local_album_external_identities ai \
         CROSS JOIN local_albums a ON a.id = ai.local_album_id \
         WHERE ai.provider = 'musicbrainz' \
           AND +a.retired_into_album_id IS NULL \
           AND NOT ({}) \
           AND lower(ai.release_group_mbid) IN ({})",
        crate::named_group_guess!("ai.local_album_id"),
        groups.marks()
    )
}
