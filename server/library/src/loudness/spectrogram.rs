//! On-demand spectrogram lookup and bounded LRU caching for library tracks.

use std::path::Path;

use droppedneedle_auth::Principal;
use droppedneedle_kernel::db::Db;

use super::{LoudnessError, sql};
use crate::tags::TrackFile;
use crate::tags::forensics::spectrogram::{
    SPECTROGRAM_TIMEOUT, SpectrogramCache, SpectrogramError, SpectrogramView, clamp_dimensions,
    compute_spectrogram,
};

/// Result of checking DB visibility and the LRU cache before acquiring a
/// bounded decode+FFT concurrency permit.
pub enum TrackSpectrogramLookup {
    /// Cached spectrogram ready to return immediately.
    Hit(SpectrogramView),
    /// Cache miss; carries the verified DB metadata needed to decode on a
    /// blocking thread once a concurrency permit is held.
    Miss(PendingTrackSpectrogram),
}

/// Verified track metadata ready for bounded spectrogram computation.
pub struct PendingTrackSpectrogram {
    id: String,
    stat_revision: String,
    file_path: String,
    relative_path: String,
    spectral_cutoff_hz: Option<i64>,
    width: u32,
    height: u32,
}

/// Look up an indexed track (honoring restricted-user visibility) and check
/// the clamped LRU cache. Blocking DB read only; never touches disk audio.
pub(super) fn lookup_track_spectrogram(
    db: &Db,
    cache: &SpectrogramCache,
    caller: &Principal,
    track_id: &str,
    width: u32,
    height: u32,
) -> Result<Option<TrackSpectrogramLookup>, LoudnessError> {
    let (width, height) = clamp_dimensions(width, height);
    let restricted = caller.restricted();
    let user_id = caller.user_id().to_owned();
    let row = db.read_blocking("library.track_spectrogram_lookup", |conn| {
        let mut stmt = conn.prepare_cached(sql::TRACK_FOR_SPECTROGRAM.text())?;
        let mut rows = stmt.query(rusqlite::params![track_id, restricted, user_id])?;
        match rows.next()? {
            Some(row) => sql::TrackForSpectrogram::read(row)
                .map(Some)
                .map_err(LoudnessError::from),
            None => Ok(None),
        }
    })?;
    let Some(row) = row else {
        return Ok(None);
    };
    if let Some(hit) = cache.get(&row.id, &row.stat_revision, width, height) {
        return Ok(Some(TrackSpectrogramLookup::Hit(hit)));
    }
    Ok(Some(TrackSpectrogramLookup::Miss(
        PendingTrackSpectrogram {
            id: row.id,
            stat_revision: row.stat_revision,
            file_path: row.file_path,
            relative_path: row.relative_path,
            spectral_cutoff_hz: row.spectral_cutoff_hz,
            width,
            height,
        },
    )))
}

/// Compute (or return freshly-cached) on-demand spectrogram for a previously
/// authorized track while holding a bounded concurrency permit. Blocking.
pub(super) fn compute_track_spectrogram(
    cache: &SpectrogramCache,
    pending: PendingTrackSpectrogram,
) -> Result<SpectrogramView, LoudnessError> {
    if let Some(hit) = cache.get(
        &pending.id,
        &pending.stat_revision,
        pending.width,
        pending.height,
    ) {
        return Ok(hit);
    }
    let Some(file) = TrackFile::in_library(Path::new(&pending.file_path), &pending.relative_path)
    else {
        return Err(LoudnessError::Unavailable(
            "track path could not be confined to its library root".to_owned(),
        ));
    };
    let view = compute_spectrogram(
        file,
        pending.width,
        pending.height,
        pending.spectral_cutoff_hz,
        SPECTROGRAM_TIMEOUT,
    )
    .map_err(|err| match err {
        SpectrogramError::Unreadable | SpectrogramError::OutOfTime => {
            LoudnessError::Unavailable(err.to_string())
        }
        SpectrogramError::Busy => LoudnessError::Busy(err.to_string()),
        SpectrogramError::Undecodable | SpectrogramError::Unavailable => {
            LoudnessError::Failed(err.to_string())
        }
    })?;
    cache.insert(
        pending.id,
        pending.stat_revision,
        pending.width,
        pending.height,
        view.clone(),
    );
    Ok(view)
}
