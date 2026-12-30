//! A track's levelling numbers, mastering telemetry, and on-demand spectrogram.
//!
//! - `GET /library/tracks/{id}/loudness`: the gains and peaks the player
//!   evens out volume with, measured by the server first and from the
//!   file's ReplayGain tags second, sound edges for crossfade timing, and v3
//!   mastering forensics + dual-envelope waveform + 68-band spectral profile.
//! - `GET /library/tracks/{id}/spectrogram`: on-demand pure-Rust time-frequency
//!   spectrogram matrix with bounded in-memory LRU caching.

use axum::{
    Json,
    extract::{Path, State},
};
use droppedneedle_auth::User;
use droppedneedle_kernel::error::{ApiError, Unavailable};
use droppedneedle_kernel::extract::ValidQuery;
use droppedneedle_kernel::mount::{Routes, routes};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::blocking;
use crate::loudness::{Loudness, LoudnessError, LoudnessSource, TrackLevels};
use crate::tags::forensics::spectrogram::{
    DEFAULT_SPECTROGRAM_HEIGHT, DEFAULT_SPECTROGRAM_WIDTH, SpectrogramView,
};
use crate::tags::forensics::{FlacMd5Status, TranscodeVerdict};
use crate::wiring::LibraryServices;

/// Loudness & spectrogram routes.
pub fn routes() -> Routes<LibraryServices> {
    Routes::new()
        .user(routes!(get_track_loudness))
        .user(routes!(get_track_spectrogram))
}

/// A track's levelling numbers, sound edges, and v3 mastering telemetry.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct TrackLoudnessView {
    /// Gain in dB that brings the track to the -18 LUFS reference.
    pub track_gain_db: Option<f64>,
    /// The track's largest sample, 1.0 being full scale.
    pub track_peak: Option<f64>,
    /// Gain in dB that brings the track's album to the reference.
    pub album_gain_db: Option<f64>,
    /// The album's largest sample.
    pub album_peak: Option<f64>,
    /// Where the song's sound starts.
    pub sound_start_ms: Option<i64>,
    /// Where the song starts to fade out; the same as `sound_end_ms` for a
    /// song that stops hard.
    pub fade_start_ms: Option<i64>,
    /// Where the song's sound ends.
    pub sound_end_ms: Option<i64>,
    /// Pleasurize/TT DR14 dynamic range score.
    pub dr_score: Option<f64>,
    /// Mean DR14 score across v3-measured tracks on the same album.
    pub album_dr_score: Option<f64>,
    /// Minimum DR14 score across v3-measured tracks on the same album.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_dr_min: Option<f64>,
    /// Maximum DR14 score across v3-measured tracks on the same album.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_dr_max: Option<f64>,
    /// EBU R128 Loudness Range (LRA) in LU.
    pub lra_lu: Option<f64>,
    /// ITU-R BS.1770-4 oversampled true peak in dBTP.
    pub true_peak_dbtp: Option<f64>,
    /// Peak-to-Loudness Ratio (`true_peak_dbtp - integrated_lufs`) in dB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plr_db: Option<f64>,
    /// FLAC STREAMINFO MD5 verification status (`null` for non-FLAC).
    pub flac_md5_status: Option<FlacMd5Status>,
    /// Spectral cutoff / transcode analysis verdict (`null` for lossy).
    pub transcode_verdict: Option<TranscodeVerdict>,
    /// Measured upper spectral cutoff in Hz.
    pub spectral_cutoff_hz: Option<i64>,
    /// Quantized 68-band 85th-percentile measured frequency profile (`-120..=0 dBFS` -> `0..=255`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spectral_profile: Option<Vec<u8>>,
    /// True when a >=24-bit integer lossless container only holds <=16-bit PCM.
    pub bit_depth_padded: Option<bool>,
    /// MSB-normalized effective bit depth (`null` for lossy/float/silence).
    pub effective_bit_depth: Option<u8>,
    /// Track-normalized 80-bin peak envelope (`0..=255`) for the waveform seekbar.
    pub waveform_peaks: Option<Vec<u8>>,
    /// Track-normalized 80-bin perceptual RMS envelope (`0..=255`) paired with `waveform_peaks`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waveform_rms: Option<Vec<u8>>,
    /// Where the returned ReplayGain numbers originated (`measured` or `tags`).
    pub loudness_source: Option<LoudnessSource>,
}

impl From<TrackLevels> for TrackLoudnessView {
    fn from(levels: TrackLevels) -> Self {
        Self {
            track_gain_db: levels.track_gain_db,
            track_peak: levels.track_peak,
            album_gain_db: levels.album_gain_db,
            album_peak: levels.album_peak,
            sound_start_ms: levels.edges.map(|edges| edges.sound_start_ms),
            fade_start_ms: levels.edges.map(|edges| edges.fade_start_ms),
            sound_end_ms: levels.edges.map(|edges| edges.sound_end_ms),
            dr_score: levels.dr_score,
            album_dr_score: levels.album_dr_score,
            album_dr_min: levels.album_dr_min,
            album_dr_max: levels.album_dr_max,
            lra_lu: levels.lra_lu,
            true_peak_dbtp: levels.true_peak_dbtp,
            plr_db: levels.plr_db,
            flac_md5_status: levels.flac_md5_status,
            transcode_verdict: levels.transcode_verdict,
            spectral_cutoff_hz: levels.spectral_cutoff_hz,
            spectral_profile: levels.spectral_profile,
            bit_depth_padded: levels.bit_depth_padded,
            effective_bit_depth: levels.effective_bit_depth,
            waveform_peaks: levels.waveform_peaks,
            waveform_rms: levels.waveform_rms,
            loudness_source: levels.loudness_source,
        }
    }
}

/// Optional dimension query parameters for on-demand spectrogram endpoints.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SpectrogramQuery {
    /// Time columns (`64..=480`, default `240`).
    pub width: Option<u32>,
    /// Linear frequency rows (`32..=192`, default `96`).
    pub height: Option<u32>,
}

impl From<LoudnessError> for ApiError {
    fn from(error: LoudnessError) -> Self {
        match error {
            LoudnessError::Busy(cause) => ApiError::unavailable(Unavailable::ServerBusy, cause),
            LoudnessError::Unavailable(cause) => {
                ApiError::unavailable(Unavailable::ServerBusy, cause)
            }
            LoudnessError::Failed(cause) => ApiError::internal(cause),
        }
    }
}

/// A track's gains, peaks, sound edges, and mastering forensics.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/tracks/{id}/loudness",
    params(("id" = String, Path, description = "Local track id")),
    responses(
        (status = 200, description = "The track's levelling numbers and mastering metrics", body = TrackLoudnessView),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown track, or one not in the library now"),
    )
)]
pub async fn get_track_loudness(
    State(loudness): State<Loudness>,
    _caller: User,
    Path(track_id): Path<String>,
) -> Result<Json<TrackLoudnessView>, ApiError> {
    let levels = blocking(move || loudness.levels(&track_id))
        .await?
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(levels.into()))
}

/// On-demand pure-Rust time-frequency spectrogram for an indexed library track.
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/tracks/{id}/spectrogram",
    params(
        ("id" = String, Path, description = "Local track id"),
        SpectrogramQuery,
    ),
    responses(
        (status = 200, description = "Time-frequency spectrogram matrix", body = SpectrogramView),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown track, or unavailable to this user"),
        (status = 503, description = "Track file temporarily unreadable or timed out"),
    )
)]
pub async fn get_track_spectrogram(
    State(loudness): State<Loudness>,
    User(principal): User,
    Path(track_id): Path<String>,
    ValidQuery(query): ValidQuery<SpectrogramQuery>,
) -> Result<Json<SpectrogramView>, ApiError> {
    use crate::loudness::spectrogram::TrackSpectrogramLookup;

    let width = query.width.unwrap_or(DEFAULT_SPECTROGRAM_WIDTH);
    let height = query.height.unwrap_or(DEFAULT_SPECTROGRAM_HEIGHT);
    let lookup_loudness = loudness.clone();
    let lookup = blocking(move || {
        lookup_loudness.lookup_track_spectrogram(&principal, &track_id, width, height)
    })
    .await?
    .ok_or_else(ApiError::not_found)?;
    let pending = match lookup {
        TrackSpectrogramLookup::Hit(view) => return Ok(Json(view)),
        TrackSpectrogramLookup::Miss(pending) => pending,
    };
    let permit = loudness
        .spectrogram_cache()
        .acquire_permit()
        .await
        .map_err(|_| LoudnessError::Busy("spectrogram worker pool is busy".to_owned()))?;
    let view = blocking(move || {
        let _permit = permit;
        loudness.compute_track_spectrogram(pending)
    })
    .await?;
    Ok(Json(view))
}
