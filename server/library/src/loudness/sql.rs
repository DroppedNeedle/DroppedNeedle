//! The loudness loop's and the levelling route's statements.

/// Shared SQL `CASE` expression computing an album's compact mastering
/// integrity status over indexed tracks alias `t` joined to
/// `library_loudness_measurements lm`.
///
/// Honors per-track and per-album admin dismissals in
/// `library_audio_health_dismissals` (using separate indexed lookups), never
/// stamps un-dismissed `upsampled_hires` albums as `'verified'`, and requires
/// ALL indexed tracks on the album to be lossless and v3-verified.
#[macro_export]
macro_rules! album_integrity_sql {
    () => {
        "CASE \
         WHEN MAX(CASE WHEN lm.outcome = 'unmeasurable' OR (lm.measure_version >= 3 AND lm.flac_md5_status = 'fail') THEN 1 ELSE 0 END) = 1 THEN 'corrupt' \
         WHEN MAX(CASE WHEN lm.measure_version >= 3 AND lm.transcode_verdict = 'suspect' \
         AND NOT EXISTS (SELECT 1 FROM library_audio_health_dismissals d WHERE d.local_track_id = t.id AND d.category = 'suspect_transcode') \
         AND NOT EXISTS (SELECT 1 FROM library_audio_health_dismissals d WHERE d.local_album_id = t.local_album_id AND d.category = 'suspect_transcode') \
         THEN 1 ELSE 0 END) = 1 THEN 'suspect' \
         WHEN MAX(CASE WHEN lm.measure_version >= 3 AND lm.bit_depth_padded = 1 \
         AND NOT EXISTS (SELECT 1 FROM library_audio_health_dismissals d WHERE d.local_track_id = t.id AND d.category = 'padded_bit_depth') \
         AND NOT EXISTS (SELECT 1 FROM library_audio_health_dismissals d WHERE d.local_album_id = t.local_album_id AND d.category = 'padded_bit_depth') \
         THEN 1 ELSE 0 END) = 1 THEN 'padded' \
         WHEN COUNT(*) > 0 \
         AND COUNT(*) = SUM(CASE WHEN ((t.file_format = 'flac' AND lm.measure_version >= 3 AND lm.outcome = 'measured' AND lm.flac_md5_status = 'pass') \
         OR ((t.file_format = 'wav' OR (t.file_format = 'm4a' AND t.bit_depth IS NOT NULL)) AND lm.measure_version >= 3 AND lm.outcome = 'measured')) \
         AND (lm.transcode_verdict IS NOT 'upsampled_hires' \
              OR EXISTS (SELECT 1 FROM library_audio_health_dismissals d WHERE d.local_track_id = t.id AND d.category = 'upsampled_hires') \
              OR EXISTS (SELECT 1 FROM library_audio_health_dismissals d WHERE d.local_album_id = t.local_album_id AND d.category = 'upsampled_hires')) \
         THEN 1 ELSE 0 END) THEN 'verified' \
         ELSE NULL END"
    };
}

use super::LoudnessOutcome;
use crate::tags::forensics::{FlacMd5Status, TranscodeVerdict};

droppedneedle_kernel::sql! {
    /// Up to `?2` indexed tracks under roots `?1` that have NO measurement for
    /// their current bytes at all (excludes already-measured v2 rows waiting
    /// for v3 backfill so sound analysis is never starved).
    pub(super) DUE_UNMEASURED = "SELECT t.id, t.root_id, t.file_path, t.relative_path, t.stat_revision, \
                                 t.file_size_bytes, t.file_mtime_ns \
                                 FROM local_tracks t \
                                 LEFT JOIN library_loudness_measurements m ON m.local_track_id = t.id \
                                 WHERE t.availability = 'indexed' \
                                 AND t.stat_revision <> '' \
                                 AND t.root_id IN (SELECT value FROM json_each(?1)) \
                                 AND (m.local_track_id IS NULL OR m.stat_revision IS NOT t.stat_revision) \
                                 ORDER BY t.tags_read_at DESC, t.search_key DESC LIMIT ?2";
    /// Up to `?2` indexed tracks under roots `?1` already measured at a version
    /// below `?3` (`outcome = 'measured'`). Driven strictly by
    /// `idx_loudness_version_outcome` so 100k libraries seek due v2->v3 rows in
    /// sub-millisecond time instead of scanning `local_tracks`.
    pub(super) DUE_UPGRADE = "SELECT t.id, t.root_id, t.file_path, t.relative_path, t.stat_revision, \
                              t.file_size_bytes, t.file_mtime_ns \
                              FROM library_loudness_measurements m INDEXED BY idx_loudness_version_outcome \
                              CROSS JOIN local_tracks t ON t.id = m.local_track_id \
                              WHERE m.measure_version < ?3 AND m.outcome = 'measured' \
                              AND +t.availability = 'indexed' \
                              AND t.stat_revision <> '' \
                              AND m.stat_revision = t.stat_revision \
                              AND t.root_id IN (SELECT value FROM json_each(?1)) \
                              LIMIT ?2";
    pub(super) row DueTrack for [DUE_UNMEASURED, DUE_UPGRADE] {
        id: String,
        root_id: String,
        file_path: String,
        relative_path: String,
        stat_revision: String,
        file_size_bytes: i64,
        file_mtime_ns: i64,
    }
    /// Look up one indexed track and any fresh measurement for on-the-fly
    /// acquisition DR measurement.
    pub(super) TRACK_FOR_MEASURE = "SELECT t.id, t.root_id, t.file_path, t.relative_path, t.stat_revision, \
                                    t.file_size_bytes, t.file_mtime_ns, \
                                    m.outcome, m.measure_version, m.dr_score \
                                    FROM local_tracks t \
                                    LEFT JOIN library_loudness_measurements m \
                                    ON m.local_track_id = t.id AND m.stat_revision = t.stat_revision \
                                    WHERE t.id = ?1 AND t.availability = 'indexed' AND t.stat_revision <> ''";
    pub(super) row TrackForMeasure for [TRACK_FOR_MEASURE] {
        id: String,
        root_id: String,
        file_path: String,
        relative_path: String,
        stat_revision: String,
        file_size_bytes: i64,
        file_mtime_ns: i64,
        outcome: Option<LoudnessOutcome>,
        measure_version: Option<i64>,
        dr_score: Option<f64>,
    }
    /// Look up one indexed track's file path, stat revision, and stored cutoff
    /// for on-demand spectrogram generation. When `?2` is true (restricted user),
    /// requires the album to be `added` in `library_user_albums` for `?3` and the
    /// track not to be hidden by `library_user_track_marks`.
    pub(super) TRACK_FOR_SPECTROGRAM = "SELECT t.id, t.file_path, t.relative_path, t.stat_revision, \
                                        CASE WHEN m.measure_version >= 3 AND m.outcome = 'measured' \
                                             THEN m.spectral_cutoff_hz END AS spectral_cutoff_hz \
                                        FROM local_tracks t \
                                        LEFT JOIN library_loudness_measurements m \
                                        ON m.local_track_id = t.id AND m.stat_revision = t.stat_revision \
                                        WHERE t.id = ?1 AND t.availability = 'indexed' AND t.stat_revision <> '' \
                                        AND (?2 = 0 OR (EXISTS ( \
                                            SELECT 1 FROM library_user_albums h \
                                            WHERE h.user_id = ?3 AND h.local_album_id = t.local_album_id \
                                              AND h.state = 'added') \
                                          AND NOT EXISTS ( \
                                            SELECT 1 FROM library_user_track_marks hm \
                                            WHERE hm.user_id = ?3 AND hm.local_track_id = t.id \
                                              AND hm.state IN ('absent', 'asked', 'removed'))))";
    pub(super) row TrackForSpectrogram for [TRACK_FOR_SPECTROGRAM] {
        id: String,
        file_path: String,
        relative_path: String,
        stat_revision: String,
        spectral_cutoff_hz: Option<i64>,
    }
    /// Keep track `?1`'s measurement (`?3` to `?23`), only while its file is
    /// still at stat revision `?2`: a file the scan has read again since is
    /// measured again instead. Always writes the honest outcome (including
    /// `unmeasurable` when a v3 decode exposes a truncated or corrupt file
    /// that v2 previously accepted).
    pub(super) KEEP = "INSERT INTO library_loudness_measurements AS m \
                       (local_track_id, stat_revision, outcome, peak, blocks, measured_at, \
                        sound_start_ms, fade_start_ms, sound_end_ms, measure_version, \
                        dr_score, lra_lu, true_peak_dbtp, flac_md5_status, transcode_verdict, \
                        spectral_cutoff_hz, transcode_confidence, bit_depth_padded, \
                        effective_bit_depth, unmeasurable_reason, waveform, \
                        spectral_profile, plr_db) \
                       SELECT id, stat_revision, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, \
                       ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23 \
                       FROM local_tracks WHERE id = ?1 AND stat_revision = ?2 \
                       ON CONFLICT (local_track_id) DO UPDATE SET \
                       stat_revision = excluded.stat_revision, \
                       outcome = excluded.outcome, \
                       peak = excluded.peak, \
                       blocks = excluded.blocks, \
                       measured_at = excluded.measured_at, \
                       sound_start_ms = excluded.sound_start_ms, \
                       fade_start_ms = excluded.fade_start_ms, \
                       sound_end_ms = excluded.sound_end_ms, \
                       dr_score = excluded.dr_score, \
                       lra_lu = excluded.lra_lu, \
                       true_peak_dbtp = excluded.true_peak_dbtp, \
                       flac_md5_status = excluded.flac_md5_status, \
                       transcode_verdict = excluded.transcode_verdict, \
                       spectral_cutoff_hz = excluded.spectral_cutoff_hz, \
                       transcode_confidence = excluded.transcode_confidence, \
                       bit_depth_padded = excluded.bit_depth_padded, \
                       effective_bit_depth = excluded.effective_bit_depth, \
                       unmeasurable_reason = excluded.unmeasurable_reason, \
                       waveform = excluded.waveform, \
                       spectral_profile = excluded.spectral_profile, \
                       plr_db = excluded.plr_db, \
                       measure_version = excluded.measure_version";
    /// Every indexed track of indexed track `?1`'s album, with its
    /// ReplayGain tags and its measurement of its current bytes, if any,
    /// with that measurement's sound edges, mastering metrics, and version.
    /// Waveform and spectral profile bytes are fetched only for track `?1` itself.
    /// No rows when `?1` is not an indexed track.
    pub(super) ALBUM_LEVELS = "SELECT t.id, t.replaygain_track_gain AS tag_track_gain, \
                               t.replaygain_track_peak AS tag_track_peak, \
                               t.replaygain_album_gain AS tag_album_gain, \
                               t.replaygain_album_peak AS tag_album_peak, \
                               m.outcome, m.peak, m.blocks, m.sound_start_ms, \
                               m.fade_start_ms, m.sound_end_ms, m.measure_version, \
                               m.dr_score, m.lra_lu, m.true_peak_dbtp, m.plr_db, \
                               m.flac_md5_status, m.transcode_verdict, \
                               m.spectral_cutoff_hz, m.bit_depth_padded, \
                               m.effective_bit_depth, \
                               CASE WHEN t.id = ?1 THEN m.waveform ELSE NULL END AS waveform, \
                               CASE WHEN t.id = ?1 THEN m.spectral_profile ELSE NULL END AS spectral_profile \
                               FROM local_tracks t \
                               LEFT JOIN library_loudness_measurements m \
                               ON m.local_track_id = t.id AND m.stat_revision = t.stat_revision \
                               WHERE t.availability = 'indexed' AND t.local_album_id = \
                               (SELECT local_album_id FROM local_tracks \
                               WHERE id = ?1 AND availability = 'indexed')";
    pub(super) row AlbumLevel for [ALBUM_LEVELS] {
        id: String,
        tag_track_gain: Option<f64>,
        tag_track_peak: Option<f64>,
        tag_album_gain: Option<f64>,
        tag_album_peak: Option<f64>,
        outcome: Option<LoudnessOutcome>,
        peak: Option<f64>,
        blocks: Option<Vec<u8>>,
        sound_start_ms: Option<i64>,
        fade_start_ms: Option<i64>,
        sound_end_ms: Option<i64>,
        measure_version: Option<i64>,
        dr_score: Option<f64>,
        lra_lu: Option<f64>,
        true_peak_dbtp: Option<f64>,
        plr_db: Option<f64>,
        flac_md5_status: Option<FlacMd5Status>,
        transcode_verdict: Option<TranscodeVerdict>,
        spectral_cutoff_hz: Option<i64>,
        bit_depth_padded: Option<bool>,
        effective_bit_depth: Option<i64>,
        waveform: Option<Vec<u8>>,
        spectral_profile: Option<Vec<u8>>,
    }
    /// Carry a track's measured loudness forward across a publish whose audio
    /// payload stayed byte-identical, only when the row matches the previous
    /// stat revision.
    pub(super) CARRY_FORWARD_STAT = "UPDATE library_loudness_measurements \
                                     SET stat_revision = ?3 \
                                     WHERE local_track_id = ?1 AND stat_revision = ?2";
    /// Delete a track's loudness row at `stat_revision` when a publish rewrote
    /// the file onto the same stat revision without proving audio stayed
    /// byte-identical.
    pub(super) INVALIDATE_STAT = "DELETE FROM library_loudness_measurements \
                                  WHERE local_track_id = ?1 AND stat_revision = ?2";
    /// Delete loudness rows for an explicit JSON array of track ids so the
    /// background worker re-measures them.
    pub(super) REMEASURE_TRACKS = "DELETE FROM library_loudness_measurements \
                                   WHERE local_track_id IN (SELECT value FROM json_each(?1))";
    /// Read up to `?1` unmeasurable track ids from `idx_loudness_issues_unmeasurable`
    /// so `all_unmeasurable` remeasure deletes in bounded <= 500-row writer turns.
    pub(super) UNMEASURABLE_IDS_BATCH = "SELECT local_track_id \
                                         FROM library_loudness_measurements \
                                         INDEXED BY idx_loudness_issues_unmeasurable \
                                         WHERE outcome = 'unmeasurable' \
                                         LIMIT ?1";
}
