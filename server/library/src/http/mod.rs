//! Library HTTP: models, handlers, and routes under `/api/v3/library`.

use droppedneedle_kernel::error::ApiError;

pub mod artist_link;
pub mod audio_health;
pub mod contrib;
pub mod corrections;
pub mod cover;
pub mod duplicates;
pub mod edition;
pub mod error;
pub mod handlers;
pub mod history;
pub mod loudness;
pub mod management;
pub mod management_genres;
pub mod management_tools;
pub mod models;
pub mod operations;
pub mod reconcile;
pub mod recycle_bin;
pub mod removal;
pub mod repairs;
pub mod reviews;
pub mod routes;
pub mod scan;
pub mod sound;
pub mod track_sound;

/// Run store-backed work on a blocking thread and return its raw result.
pub(crate) async fn spawn_raw<T, E>(
    work: impl FnOnce() -> Result<T, E> + Send + 'static,
) -> Result<Result<T, E>, tokio::task::JoinError>
where
    T: Send + 'static,
    E: Send + 'static,
{
    tokio::task::spawn_blocking(work).await
}

/// Run store-backed work on a blocking thread: the library stores are
/// synchronous SQLite and must not stall the async workers. The work's
/// error answers through `ApiError: From<E>`.
pub(crate) async fn blocking<T, E>(
    work: impl FnOnce() -> Result<T, E> + Send + 'static,
) -> Result<T, ApiError>
where
    T: Send + 'static,
    E: Send + 'static,
    ApiError: From<E>,
{
    spawn_raw(work)
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::from)
}
