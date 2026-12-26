//! Import route errors and their one mapping onto [`ApiError`].
//!
//! 4xx answers keep their codes and user-safe messages; 401 carries the
//! `Bearer` challenge. A Lidarr that refused the key or the request, or
//! is not at its address, is a 409 with a fixed sentence saying which.
//! Any other upstream failure keeps its 502 with the fixed body, a busy
//! database is `SERVER_BUSY`, and every cause goes to the log only,
//! written once by the request boundary.

use axum::http::StatusCode;
use droppedneedle_kernel::error::ApiError;

/// No connection or settings stored for this import (Lidarr/Spotify).
pub const IMPORT_NOT_CONFIGURED: &str = "IMPORT_NOT_CONFIGURED";
/// The Spotify link was made before Liked Songs could be read.
pub const SPOTIFY_RECONNECT_NEEDED: &str = "SPOTIFY_RECONNECT_NEEDED";
/// Lidarr refused the stored key or the request, or is not at its address.
pub const LIDARR_MISCONFIGURED: &str = "LIDARR_MISCONFIGURED";

/// Every failure the imports routes can return to a caller.
#[derive(Debug)]
pub enum ImportsError {
    /// Unknown id. Fixed message, no details.
    NotFound,
    /// Upstream refused access to the requested resource (403).
    Forbidden {
        /// What was refused, in plain language.
        message: String,
    },
    /// Bad input. The message is shown to the user.
    InvalidInput {
        /// What was wrong.
        message: String,
    },
    /// One field's value was refused (400 with `{field, reason}` details).
    InvalidField {
        /// Wire field name.
        field: String,
        /// Plain-language reason.
        reason: String,
    },
    /// Valid input against the wrong state.
    Conflict {
        /// What was wrong.
        message: String,
    },
    /// The Spotify link cannot read Liked Songs: connect again.
    ReconnectNeeded,
    /// Import has no stored connection.
    NotConfigured {
        /// Which import is missing, e.g. "Lidarr is not connected".
        message: String,
    },
    /// Lidarr refused the stored key or the request, or is not at the
    /// stored address (409). Reconfigure, do not retry. The caller is
    /// signed in, so no Bearer challenge.
    LidarrMisconfigured {
        /// The fixed sentence saying what to check.
        message: String,
    },
    /// Upstream error or unreachable (502).
    Unavailable {
        /// What failed, for the log only.
        cause: String,
    },
    /// Spotify is rate limiting this server (503 with the wait).
    SpotifyPaced {
        /// Whole seconds Spotify asked for, when it said.
        retry_after: Option<u64>,
    },
    /// The database was too busy, or stopping, to take a write (503
    /// `SERVER_BUSY`).
    Busy {
        /// What waited, for the log only.
        cause: String,
    },
    /// Server fault.
    Internal {
        /// What went wrong, for the log only.
        cause: String,
    },
}

impl ImportsError {
    /// A 500 with its cause for the log.
    pub fn internal(cause: &dyn std::fmt::Display) -> Self {
        Self::Internal {
            cause: cause.to_string(),
        }
    }
}

impl From<ImportsError> for ApiError {
    fn from(error: ImportsError) -> Self {
        match error {
            ImportsError::NotFound => ApiError::not_found(),
            ImportsError::Forbidden { message } => ApiError::forbidden(message),
            ImportsError::InvalidInput { message } => ApiError::invalid_input(message),
            ImportsError::InvalidField { field, reason } => {
                droppedneedle_kernel::runtime_config::settings_error::SettingsError::InvalidField {
                    field,
                    reason,
                }
                .into()
            }
            ImportsError::Conflict { message } => ApiError::conflict(message),
            ImportsError::ReconnectNeeded => ApiError::new(
                StatusCode::CONFLICT,
                SPOTIFY_RECONNECT_NEEDED,
                "Reconnect Spotify in Profile > Linked accounts to import Liked Songs.",
            ),
            ImportsError::NotConfigured { message } => {
                ApiError::new(StatusCode::BAD_REQUEST, IMPORT_NOT_CONFIGURED, message)
            }
            ImportsError::LidarrMisconfigured { message } => {
                ApiError::new(StatusCode::CONFLICT, LIDARR_MISCONFIGURED, message)
            }
            ImportsError::Unavailable { cause } => ApiError::fault(StatusCode::BAD_GATEWAY, cause),
            ImportsError::SpotifyPaced { retry_after } => ApiError::unavailable(
                droppedneedle_kernel::error::Unavailable::Provider {
                    provider: droppedneedle_providers::spotify::SOURCE,
                    retry_after,
                },
                "spotify is rate limiting this server",
            ),
            ImportsError::Busy { cause } => {
                ApiError::unavailable(droppedneedle_kernel::error::Unavailable::ServerBusy, cause)
            }
            ImportsError::Internal { cause } => ApiError::internal(cause),
        }
    }
}
