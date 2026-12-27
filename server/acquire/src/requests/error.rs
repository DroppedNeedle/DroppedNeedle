//! Requests domain errors.
//!
//! Services and stores return [`RequestsError`]; only its one mapping onto
//! `ApiError` in [`super::http`] chooses a status.

use serde_json::Value;

pub use droppedneedle_kernel::error::{QUOTA_EXCEEDED, STORAGE_FULL};
/// A song asked for that an indexed library track already is. Maps to 409.
pub const ALREADY_IN_LIBRARY: &str = "ALREADY_IN_LIBRARY";

/// What a requests operation can fail with.
#[derive(Debug)]
pub enum RequestsError {
    /// No usable credential.
    Unauthorized { message: String },
    /// Credential lacks rights.
    Forbidden { message: String },
    /// Missing resource.
    NotFound,
    /// Bad input with a user-safe message.
    InvalidInput { message: String },
    /// Valid input against the wrong state.
    Conflict { message: String },
    /// Request-count quota spent.
    QuotaExceeded { message: String, details: Value },
    /// Storage budget full.
    StorageFull { message: String, details: Value },
    /// The song asked for is already in the library: nothing was filed.
    AlreadyInLibrary,
    /// The database stayed locked past its busy timeout. Retryable.
    Busy { operation: String },
    /// An outside service, by its lowercase key, did not answer.
    /// Retryable; the cause is for the log only.
    Unavailable {
        provider: &'static str,
        retry_after: Option<u64>,
        cause: String,
    },
    /// Server fault. The cause is for the log only.
    Internal { cause: String },
}

impl RequestsError {
    /// A server fault with its cause for the log.
    pub fn internal(cause: &dyn std::fmt::Display) -> Self {
        Self::Internal {
            cause: cause.to_string(),
        }
    }
}
