//! Seed-arm covering-index probes and residual single-rule predicates for
//! smart track filters. Kept under `rules/sql/` so `raw_sql_stays_in_sql_files`
//! holds while keeping `rules/sql/mod.rs` well below the 1200-line ceiling.

use super::TrackSeedProbe;
use crate::local::sql::track_codec;

/// Capped (`LIMIT 5001`) covering-index probe for one positive track seed arm.
pub fn track_seed_probe(probe: TrackSeedProbe) -> String {
    match probe {
        TrackSeedProbe::Favorite => "SELECT COUNT(*) FROM ( \
            SELECT fav.item_id \
            FROM catalog_user_favorites fav \
            WHERE fav.user_id = ? AND fav.item_kind = 'track' \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::Rating => "SELECT COUNT(*) FROM ( \
            SELECT ur.item_id \
            FROM catalog_user_ratings ur INDEXED BY idx_catalog_user_ratings_user_kind_rating \
            WHERE ur.user_id = ? AND ur.item_kind = 'track' \
              AND ur.rating BETWEEN ? AND ? \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::Artist => "SELECT COUNT(*) FROM ( \
            SELECT ta.local_track_id \
            FROM local_track_artists ta INDEXED BY idx_local_track_artists_reverse \
            WHERE ta.local_artist_id = ? \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::Artists => "SELECT COUNT(*) FROM ( \
            SELECT DISTINCT ta.local_track_id \
            FROM json_each(?) ar \
            CROSS JOIN local_track_artists ta INDEXED BY idx_local_track_artists_reverse \
                ON ta.local_artist_id = ar.value \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::Genre => "SELECT COUNT(*) FROM ( \
            SELECT g.local_track_id \
            FROM local_track_genres g INDEXED BY idx_local_track_genres_folded \
            WHERE g.folded_name = ? \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::Year => "SELECT COUNT(*) FROM ( \
            SELECT ty.id \
            FROM local_tracks ty INDEXED BY idx_local_tracks_year_id \
            WHERE ty.availability = 'indexed' \
              AND ty.year BETWEEN ? AND ? \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::Plays => "SELECT COUNT(*) FROM ( \
            SELECT h.local_track_id \
            FROM library_play_history h INDEXED BY idx_play_history_user_track \
            WHERE h.user_id = ? AND h.local_track_id >= '' \
            GROUP BY h.local_track_id \
            HAVING COUNT(*) BETWEEN ? AND ? \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::Recent => "SELECT COUNT(*) FROM ( \
            SELECT DISTINCT h.local_track_id \
            FROM library_play_history h INDEXED BY idx_play_history_user_played_track \
            WHERE h.user_id = ? AND h.played_at >= ? AND h.local_track_id IS NOT NULL \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::Added => "SELECT COUNT(*) FROM ( \
            SELECT tn.id \
            FROM local_tracks tn INDEXED BY idx_local_tracks_recent \
            WHERE tn.availability = 'indexed' AND tn.imported_at >= ? \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::AlbumArtist => "SELECT COUNT(*) FROM ( \
            SELECT tb.id \
            FROM local_albums la2 INDEXED BY idx_local_albums_artist_id \
            CROSS JOIN local_tracks tb INDEXED BY idx_local_tracks_album_order \
                ON tb.local_album_id = la2.id \
            WHERE la2.album_artist_id = ? \
            UNION \
            SELECT tc.id \
            FROM local_album_artists lb2 INDEXED BY idx_local_album_artists_reverse \
            CROSS JOIN local_tracks tc INDEXED BY idx_local_tracks_album_order \
                ON tc.local_album_id = lb2.local_album_id \
            WHERE lb2.local_artist_id = ? \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::SoundTag => "SELECT COUNT(*) FROM ( \
            SELECT st.local_track_id \
            FROM library_track_sound_tags st INDEXED BY idx_library_track_sound_tags_lookup \
            WHERE st.analysis_version = ? AND st.tag_slug = ? \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::DynamicRange => "SELECT COUNT(*) FROM ( \
            SELECT lm.local_track_id \
            FROM library_loudness_measurements lm INDEXED BY idx_loudness_dr \
            WHERE lm.measure_version >= 3 AND lm.outcome = 'measured' \
              AND lm.dr_score IS NOT NULL \
              AND lm.dr_score BETWEEN (? / 10.0) AND (? / 10.0) \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::LoudnessRange => "SELECT COUNT(*) FROM ( \
            SELECT lm.local_track_id \
            FROM library_loudness_measurements lm INDEXED BY idx_loudness_lra \
            WHERE lm.measure_version >= 3 AND lm.outcome = 'measured' \
              AND lm.lra_lu IS NOT NULL \
              AND lm.lra_lu BETWEEN (? / 10.0) AND (? / 10.0) \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::TruePeak => "SELECT COUNT(*) FROM ( \
            SELECT lm.local_track_id \
            FROM library_loudness_measurements lm INDEXED BY idx_loudness_true_peak \
            WHERE lm.measure_version >= 3 AND lm.outcome = 'measured' \
              AND lm.true_peak_dbtp IS NOT NULL \
              AND lm.true_peak_dbtp BETWEEN (? / 10.0) AND (? / 10.0) \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::Plr => "SELECT COUNT(*) FROM ( \
            SELECT lm.local_track_id \
            FROM library_loudness_measurements lm INDEXED BY idx_loudness_plr \
            WHERE lm.measure_version >= 3 AND lm.outcome = 'measured' \
              AND lm.plr_db IS NOT NULL \
              AND lm.plr_db BETWEEN (? / 10.0) AND (? / 10.0) \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::CorruptMd5 => "SELECT COUNT(*) FROM ( \
            SELECT lm.local_track_id \
            FROM library_loudness_measurements lm INDEXED BY idx_loudness_issues_corrupt_md5 \
            WHERE lm.flac_md5_status = 'fail' \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::SuspectTranscode => "SELECT COUNT(*) FROM ( \
            SELECT lm.local_track_id \
            FROM library_loudness_measurements lm INDEXED BY idx_loudness_issues_transcode \
            WHERE lm.transcode_verdict = 'suspect' \
            LIMIT 5001 \
        )"
        .to_owned(),
        TrackSeedProbe::PaddedBitDepth => "SELECT COUNT(*) FROM ( \
            SELECT lm.local_track_id \
            FROM library_loudness_measurements lm INDEXED BY idx_loudness_issues_padded \
            WHERE lm.bit_depth_padded = 1 \
            LIMIT 5001 \
        )"
        .to_owned(),
    }
}

/// Residual single-rule predicate over `t` (`local_tracks`) and `r`
/// (`residual_rules`). Binds `user_id` eight times (rating unrated, rating
/// range, favorite, play_count zero, play_count range, last_played never,
/// last_played in_last, last_played not_in_last).
pub(super) fn track_rule_pred() -> &'static str {
    concat!(
        "CASE r.k \
        WHEN 'rating' THEN CASE \
            WHEN r.op = 'is_unrated' THEN NOT EXISTS ( \
                SELECT 1 FROM catalog_user_ratings ur \
                WHERE ur.user_id = ? AND ur.item_kind = 'track' AND ur.item_id = t.id \
            ) \
            ELSE EXISTS ( \
                SELECT 1 FROM catalog_user_ratings ur \
                WHERE ur.user_id = ? AND ur.item_kind = 'track' AND ur.item_id = t.id \
                  AND ur.rating BETWEEN r.n1 AND r.n2 \
            ) \
        END \
        WHEN 'favorite' THEN (EXISTS ( \
            SELECT 1 FROM catalog_user_favorites fav_r \
            WHERE fav_r.user_id = ? AND fav_r.item_kind = 'track' AND fav_r.item_id = t.id \
        ) = r.n1) \
        WHEN 'artist' THEN (EXISTS ( \
            SELECT 1 FROM local_track_artists ta_r \
            WHERE ta_r.local_track_id = t.id AND ta_r.local_artist_id = r.s \
        ) = r.n1) \
        WHEN 'artist_in' THEN ((t.id IN (SELECT track_id FROM taste_tracks)) = r.n1) \
        WHEN 'album_artist' THEN ((EXISTS ( \
            SELECT 1 FROM local_albums aa_r \
            WHERE aa_r.id = t.local_album_id AND aa_r.album_artist_id = r.s \
        ) OR EXISTS ( \
            SELECT 1 FROM local_album_artists laa_r \
            WHERE laa_r.local_album_id = t.local_album_id AND laa_r.local_artist_id = r.s \
        )) = r.n1) \
        WHEN 'genre' THEN (EXISTS ( \
            SELECT 1 FROM local_track_genres g_r \
            WHERE g_r.local_track_id = t.id AND g_r.folded_name = r.s \
        ) = r.n1) \
        WHEN 'year' THEN (t.year IS NOT NULL AND t.year BETWEEN r.n1 AND r.n2) \
        WHEN 'duration' THEN (t.duration_seconds IS NOT NULL \
            AND t.duration_seconds BETWEEN r.n1 AND r.n2) \
        WHEN 'date_added' THEN CASE \
            WHEN r.op = 'in_last' THEN t.imported_at >= r.n1 \
            ELSE t.imported_at < r.n1 \
        END \
        WHEN 'play_count' THEN CASE \
            WHEN r.n1 = 0 AND r.n2 = 0 THEN NOT EXISTS ( \
                SELECT 1 FROM library_play_history h INDEXED BY idx_play_history_user_track \
                WHERE h.user_id = ? AND h.local_track_id = t.id \
            ) \
            ELSE (( \
                SELECT COUNT(*) FROM library_play_history h INDEXED BY idx_play_history_user_track \
                WHERE h.user_id = ? AND h.local_track_id = t.id \
            ) BETWEEN r.n1 AND r.n2) \
        END \
        WHEN 'last_played' THEN CASE \
            WHEN r.op = 'never' THEN NOT EXISTS ( \
                SELECT 1 FROM library_play_history h INDEXED BY idx_play_history_user_track \
                WHERE h.user_id = ? AND h.local_track_id = t.id \
            ) \
            WHEN r.op = 'in_last' THEN EXISTS ( \
                SELECT 1 FROM library_play_history h INDEXED BY idx_play_history_user_track \
                WHERE h.user_id = ? AND h.local_track_id = t.id AND h.played_at >= r.n1 \
            ) \
            WHEN r.op = 'not_in_last' THEN NOT EXISTS ( \
                SELECT 1 FROM library_play_history h INDEXED BY idx_play_history_user_track \
                WHERE h.user_id = ? AND h.local_track_id = t.id AND h.played_at >= r.n1 \
            ) \
            ELSE 0 \
        END \
        WHEN 'lossless' THEN ((instr(r.s, ',' || LOWER(",
        track_codec!("t"),
        ") || ',') > 0) = r.n1) \
        WHEN 'sound_tag' THEN (r.n2 > 0 AND (EXISTS ( \
            SELECT 1 FROM library_track_sound_tags st_r \
            WHERE st_r.local_track_id = t.id \
              AND st_r.analysis_version = r.n2 \
              AND st_r.tag_slug = r.s \
              AND st_r.stat_revision = t.stat_revision \
        ) = r.n1)) \
        WHEN 'dynamic_range' THEN EXISTS ( \
            SELECT 1 FROM library_loudness_measurements lm_r \
            WHERE lm_r.local_track_id = t.id \
              AND lm_r.stat_revision = t.stat_revision \
              AND lm_r.measure_version >= 3 \
              AND lm_r.outcome = 'measured' \
              AND lm_r.dr_score IS NOT NULL \
              AND lm_r.dr_score BETWEEN (r.n1 / 10.0) AND (r.n2 / 10.0) \
        ) \
        WHEN 'loudness_range' THEN EXISTS ( \
            SELECT 1 FROM library_loudness_measurements lm_r \
            WHERE lm_r.local_track_id = t.id \
              AND lm_r.stat_revision = t.stat_revision \
              AND lm_r.measure_version >= 3 \
              AND lm_r.outcome = 'measured' \
              AND lm_r.lra_lu IS NOT NULL \
              AND lm_r.lra_lu BETWEEN (r.n1 / 10.0) AND (r.n2 / 10.0) \
        ) \
        WHEN 'true_peak' THEN EXISTS ( \
            SELECT 1 FROM library_loudness_measurements lm_r \
            WHERE lm_r.local_track_id = t.id \
              AND lm_r.stat_revision = t.stat_revision \
              AND lm_r.measure_version >= 3 \
              AND lm_r.outcome = 'measured' \
              AND lm_r.true_peak_dbtp IS NOT NULL \
              AND lm_r.true_peak_dbtp BETWEEN (r.n1 / 10.0) AND (r.n2 / 10.0) \
        ) \
        WHEN 'plr' THEN EXISTS ( \
            SELECT 1 FROM library_loudness_measurements lm_r \
            WHERE lm_r.local_track_id = t.id \
              AND lm_r.stat_revision = t.stat_revision \
              AND lm_r.measure_version >= 3 \
              AND lm_r.outcome = 'measured' \
              AND lm_r.plr_db IS NOT NULL \
              AND lm_r.plr_db BETWEEN (r.n1 / 10.0) AND (r.n2 / 10.0) \
        ) \
        WHEN 'audio_health' THEN EXISTS ( \
            SELECT 1 FROM library_loudness_measurements lm_r \
            WHERE lm_r.local_track_id = t.id \
              AND lm_r.stat_revision = t.stat_revision \
              AND lm_r.measure_version >= 3 \
              AND lm_r.outcome = 'measured' \
              AND CASE r.s \
                  WHEN 'verified_lossless' THEN \
                      LOWER(",
        track_codec!("t"),
        ") IN ('flac', 'alac', 'wav', 'aiff', 'aif', 'ape', 'wv') \
                      AND COALESCE(lm_r.flac_md5_status, 'unset') != 'fail' \
                      AND lm_r.transcode_verdict = 'clean' \
                      AND COALESCE(lm_r.bit_depth_padded, 0) = 0 \
                  WHEN 'clean' THEN \
                      COALESCE(lm_r.flac_md5_status, 'unset') != 'fail' \
                      AND COALESCE(lm_r.transcode_verdict, 'clean') NOT IN ('suspect', 'upsampled_hires') \
                      AND COALESCE(lm_r.bit_depth_padded, 0) = 0 \
                  WHEN 'suspect_transcode' THEN lm_r.transcode_verdict = 'suspect' \
                  WHEN 'corrupt_md5' THEN lm_r.flac_md5_status = 'fail' \
                  WHEN 'padded_bit_depth' THEN lm_r.bit_depth_padded = 1 \
                  ELSE 0 \
              END \
        ) \
        ELSE 0 \
    END"
    )
}
