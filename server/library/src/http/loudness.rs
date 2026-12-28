//! A track's levelling numbers and mastering telemetry for the web player.
//!
//! - `GET /library/tracks/{id}/loudness`: the gains and peaks the player
//!   evens out volume with, measured by the server first and from the
//!   file's ReplayGain tags second, sound edges for crossfade timing, and v3
//!   mastering forensics + 80-bin waveform peaks. Open to every signed-in
//!   user, as the track is catalog data.

use axum::{
    Json,
    extract::{Path, State},
};
use droppedneedle_auth::User;
use droppedneedle_kernel::error::{ApiError, Unavailable};
use droppedneedle_kernel::mount::{Routes, routes};
use serde::Serialize;
use utoipa::ToSchema;

use super::blocking;
use crate::loudness::{Loudness, LoudnessError, LoudnessSource, TrackLevels};
use crate::tags::forensics::{FlacMd5Status, TranscodeVerdict};
use crate::wiring::LibraryServices;

/// Loudness routes.
pub fn routes() -> Routes<LibraryServices> {
    Routes::new().user(routes!(get_track_loudness))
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
    /// EBU R128 Loudness Range (LRA) in LU.
    pub lra_lu: Option<f64>,
    /// ITU-R BS.1770-4 oversampled true peak in dBTP.
    pub true_peak_dbtp: Option<f64>,
    /// FLAC STREAMINFO MD5 verification status (`null` for non-FLAC).
    pub flac_md5_status: Option<FlacMd5Status>,
    /// Spectral cutoff / transcode analysis verdict (`null` for lossy).
    pub transcode_verdict: Option<TranscodeVerdict>,
    /// Measured upper spectral cutoff in Hz.
    pub spectral_cutoff_hz: Option<i64>,
    /// True when a >=24-bit integer lossless container only holds <=16-bit PCM.
    pub bit_depth_padded: Option<bool>,
    /// MSB-normalized effective bit depth (`null` for lossy/float/silence).
    pub effective_bit_depth: Option<u8>,
    /// Track-normalized 80-bin peak envelope (`0..=255`) for the waveform seekbar.
    pub waveform_peaks: Option<Vec<u8>>,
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
            lra_lu: levels.lra_lu,
            true_peak_dbtp: levels.true_peak_dbtp,
            flac_md5_status: levels.flac_md5_status,
            transcode_verdict: levels.transcode_verdict,
            spectral_cutoff_hz: levels.spectral_cutoff_hz,
            bit_depth_padded: levels.bit_depth_padded,
            effective_bit_depth: levels.effective_bit_depth,
            waveform_peaks: levels.waveform_peaks,
            loudness_source: levels.loudness_source,
        }
    }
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
