//! Portable equalizer curves saved by a listener. Gain applied to an output
//! device and the switch that enables its equalizer stay on the device.

use std::collections::HashSet;

use axum::{Json, extract::State};
use droppedneedle_auth::User;
use droppedneedle_kernel::{
    db::DbError,
    error::{ApiError, Unavailable},
    extract::ValidJson,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::PlaybackDeps;

/// One named curve on the fixed ten-band equalizer.
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct EqualizerPreset {
    /// Stable UUID chosen by the client.
    pub id: String,
    /// Display name, from 1 to 64 characters, without surrounding whitespace.
    pub name: String,
    /// Gain in dB (-12 through +12) at 31, 62, 125, 250, 500, 1000, 2000,
    /// 4000, 8000 and 16000 Hz, in that order.
    #[schema(min_items = 10, max_items = 10)]
    pub gains_db: [f64; 10],
}

/// The caller's complete preset list. Save the revision read with the list.
/// A new account has an empty list and a null revision.
#[derive(Debug, Default, Deserialize, Serialize, ToSchema)]
pub struct EqualizerPresets {
    /// Opaque revision, or null to create a list for the first time.
    pub revision: Option<String>,
    /// Up to 32 presets, in the listener's chosen order.
    #[schema(max_items = 32)]
    pub presets: Vec<EqualizerPreset>,
}

impl EqualizerPresets {
    pub(super) fn validate(&self) -> Result<(), PresetError> {
        if self.presets.len() > 32 {
            return Err(PresetError::Invalid("Save at most 32 equalizer presets."));
        }
        let mut ids = HashSet::new();
        for preset in &self.presets {
            let id = uuid::Uuid::parse_str(&preset.id)
                .map_err(|_| PresetError::Invalid("Each preset needs a UUID."))?;
            if id.to_string() != preset.id || !ids.insert(id) {
                return Err(PresetError::Invalid(
                    "Use a distinct lowercase, hyphenated UUID for each preset.",
                ));
            }
            if preset.name.trim() != preset.name
                || preset.name.is_empty()
                || preset.name.chars().count() > 64
                || preset.name.chars().any(char::is_control)
            {
                return Err(PresetError::Invalid(
                    "Give each preset a name of 1 to 64 characters without surrounding space or control characters.",
                ));
            }
            if !preset
                .gains_db
                .iter()
                .all(|gain| (-12.0..=12.0).contains(gain))
            {
                return Err(PresetError::Invalid(
                    "Each equalizer band must be between -12 and +12 dB.",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum PresetError {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("Your equalizer presets changed. Read the list again before saving.")]
    Conflict,
    #[error(transparent)]
    Store(#[from] DbError),
}

impl From<PresetError> for ApiError {
    fn from(value: PresetError) -> Self {
        match value {
            PresetError::Invalid(reason) => Self::invalid_input(reason),
            PresetError::Conflict => Self::conflict(value.to_string()),
            PresetError::Store(DbError::Busy { .. }) => {
                Self::unavailable(Unavailable::ServerBusy, value.to_string())
            }
            PresetError::Store(_) => Self::internal(value.to_string()),
        }
    }
}

/// Read the equalizer presets saved on your account.
#[utoipa::path(get, tag = "playback", path = "/api/v3/me/equalizer-presets",
    responses((status = 200, description = "Your equalizer presets", body = EqualizerPresets)))]
pub(super) async fn get_equalizer_presets(
    State(deps): State<PlaybackDeps>,
    User(user): User,
) -> Result<Json<EqualizerPresets>, ApiError> {
    Ok(Json(
        deps.store
            .equalizer_presets(user.user_id())
            .await
            .map_err(PresetError::from)?,
    ))
}

/// Replace your preset list if it still has the revision you read.
#[utoipa::path(put, tag = "playback", path = "/api/v3/me/equalizer-presets",
    request_body = EqualizerPresets, responses(
        (status = 200, description = "The saved list with its new revision", body = EqualizerPresets),
        (status = 400, description = "Invalid preset list"),
        (status = 409, description = "The list has changed since it was read")))]
pub(super) async fn put_equalizer_presets(
    State(deps): State<PlaybackDeps>,
    User(user): User,
    ValidJson(body): ValidJson<EqualizerPresets>,
) -> Result<Json<EqualizerPresets>, ApiError> {
    Ok(Json(
        deps.store
            .save_equalizer_presets(user.user_id(), body)
            .await?,
    ))
}
