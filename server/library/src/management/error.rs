//! Error type for Library Management operations.

/// Why a management request was refused.
#[derive(Debug, thiserror::Error)]
pub enum ManagementError {
    #[error("{0}")]
    NotFound(&'static str),
    #[error("{0}")]
    Invalid(String),
    /// Valid request against state that moved or does not allow it.
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Forbidden(&'static str),
    /// A request that cannot be acted on as sent, with its own code (400).
    #[error("{}", .0.message)]
    Refused(crate::reasons::Reason),
    #[error("store: {0}")]
    Store(String),
    /// The database was too busy to answer, or is shutting down.
    #[error("busy: {0}")]
    Busy(String),
    /// No recycle bin is known while a setting cannot be read or the
    /// configured bin cannot be reached: the work waits, as on a busy
    /// database. The bins' source logs this once per cause, so a wait on
    /// it is not logged again. The reason says why.
    #[error("{}", .0.message)]
    BinsUnknown(crate::reasons::Reason),
}

impl From<droppedneedle_kernel::db::DbError> for ManagementError {
    fn from(error: droppedneedle_kernel::db::DbError) -> Self {
        use droppedneedle_kernel::db::DbError;
        match error {
            DbError::Busy { .. } | DbError::TxTimeout { .. } | DbError::LaneClosed => {
                Self::Busy(error.to_string())
            }
            other => Self::Store(other.to_string()),
        }
    }
}

impl From<rusqlite::Error> for ManagementError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(error.to_string())
    }
}

impl From<serde_json::Error> for ManagementError {
    fn from(error: serde_json::Error) -> Self {
        Self::Store(error.to_string())
    }
}
