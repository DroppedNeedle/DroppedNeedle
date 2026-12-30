//! Shared error type and protocol conversions for the Subsonic and Jellyfin
//! compat layers.

use droppedneedle_catalog::collections::error::CollectionsError;
use droppedneedle_catalog::jam::JamError;
use droppedneedle_catalog::local::stores::StoreError;
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::error::{ApiError, Unavailable};

/// A compat read or write failed. Client faults keep their kind so each
/// protocol answers its own code (Subsonic 70/50/10/0, Jellyfin
/// 404/403/400/409); server faults go to the log only and answer the
/// fixed internal message, a busy database as 503 with `Retry-After` and
/// anything else as 500.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompatError {
    /// The item does not exist (or is another user's private playlist).
    NotFound,
    /// The item is not the caller's to change.
    Forbidden,
    /// Bad input; the message is user-safe.
    Invalid(String),
    /// Valid input against the wrong state; the message is user-safe.
    Conflict(String),
    /// The database was too busy to answer in time; the text is for the
    /// log only.
    Busy(String),
    /// Server fault; the text is for the log only.
    Internal(String),
}

impl std::fmt::Display for CompatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("not found"),
            Self::Forbidden => f.write_str("not allowed"),
            Self::Invalid(message)
            | Self::Conflict(message)
            | Self::Busy(message)
            | Self::Internal(message) => f.write_str(message),
        }
    }
}

/// A compat failure as a `/api/v3` route answers it: busy as 503, a
/// missing item as 404, anything else as 500.
pub(crate) fn api_error(error: CompatError) -> ApiError {
    match error {
        CompatError::Busy(cause) => ApiError::unavailable(Unavailable::ServerBusy, cause),
        CompatError::NotFound => ApiError::not_found(),
        other => ApiError::internal(format!("compat read failed: {other:?}")),
    }
}

impl From<DbError> for CompatError {
    fn from(error: DbError) -> Self {
        match error {
            DbError::Busy { .. } => Self::Busy(error.to_string()),
            other => Self::Internal(other.to_string()),
        }
    }
}

impl From<StoreError> for CompatError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Busy(_) => Self::Busy(error.to_string()),
            StoreError::Internal(_) => Self::Internal(error.to_string()),
        }
    }
}

impl From<droppedneedle_catalog::collections::db::StoreError> for CompatError {
    fn from(error: droppedneedle_catalog::collections::db::StoreError) -> Self {
        use droppedneedle_catalog::collections::db::StoreError as CollectionsStoreError;
        match error {
            CollectionsStoreError::Busy(_) => Self::Busy(error.to_string()),
            CollectionsStoreError::Internal(_) => Self::Internal(error.to_string()),
        }
    }
}

impl From<CollectionsError> for CompatError {
    fn from(error: CollectionsError) -> Self {
        match error {
            CollectionsError::NotFound => Self::NotFound,
            CollectionsError::Forbidden { .. } => Self::Forbidden,
            CollectionsError::InvalidInput { message } => Self::Invalid(message),
            CollectionsError::Conflict { message } => Self::Conflict(message),
            CollectionsError::Busy { operation } => {
                Self::Busy(format!("collections database busy during {operation}"))
            }
            CollectionsError::Internal { cause } => {
                Self::Internal(format!("collections failed: {cause}"))
            }
        }
    }
}

impl From<JamError> for CompatError {
    fn from(error: JamError) -> Self {
        match error {
            JamError::NotFound => Self::NotFound,
            JamError::NotAllowed(_) => Self::Forbidden,
            // A conflict too: it would go out as code 0, which Feishin takes
            // for a success, so a full Jam would seem to have taken the song.
            JamError::Invalid(_) | JamError::PlaysElsewhere | JamError::Conflict(_) => {
                Self::Invalid(error.to_string())
            }
            JamError::Db(error) => error.into(),
            JamError::Library(error) => error.into(),
        }
    }
}

impl CompatError {
    /// The Subsonic code and user-safe message for a client fault (not
    /// found, not allowed, bad input); `None` for a server fault, which is
    /// logged and answered with code 0 and the fixed message.
    pub fn client_error(&self) -> Option<(u8, String)> {
        use crate::subsonic::error::{GENERIC, NOT_AUTHORIZED, NOT_FOUND, PARAM_MISSING};
        match self {
            Self::NotFound => Some((NOT_FOUND, "The requested data was not found.".to_owned())),
            Self::Forbidden => Some((
                NOT_AUTHORIZED,
                "User is not authorized for the given operation.".to_owned(),
            )),
            Self::Invalid(message) => Some((PARAM_MISSING, message.clone())),
            Self::Conflict(message) => Some((GENERIC, message.clone())),
            Self::Busy(_) | Self::Internal(_) => None,
        }
    }

    /// The error of a step taken after the request already wrote. A busy
    /// answer tells an app nothing was done and to ask again, which would
    /// repeat the write, so busy here answers as a failure.
    pub fn after_write(self) -> Self {
        match self {
            Self::Busy(cause) => Self::Internal(format!("{cause}, after the request wrote")),
            other => other,
        }
    }
}

impl From<CompatError> for crate::jellyfin::views::WriteRefusal {
    fn from(error: CompatError) -> Self {
        use crate::jellyfin::views::WriteRefusal;
        match error {
            CompatError::NotFound => WriteRefusal::NotFound,
            CompatError::Forbidden => WriteRefusal::Forbidden,
            CompatError::Invalid(_) => WriteRefusal::Invalid,
            CompatError::Conflict(_) => WriteRefusal::Conflict,
            CompatError::Busy(cause) => WriteRefusal::Busy(cause),
            CompatError::Internal(cause) => WriteRefusal::Failed(cause),
        }
    }
}

impl From<CompatError> for crate::jellyfin::views::ReadFailed {
    fn from(error: CompatError) -> Self {
        match error {
            CompatError::Busy(cause) => Self::Busy(cause),
            other => Self::Failed(other.to_string()),
        }
    }
}
