//! Rating sharing: a person's choice to keep their track ratings alike on
//! every verified copy of a recording.
//!
//! Ratings stay in `catalog_user_ratings`, so every reader (smart
//! playlists, rating filters, Discover, lists on rotation, the apps) sees
//! shared stars unchanged. A sharing person's rating of a recording is one
//! `catalog_recording_ratings` row; the 0223 triggers spread it onto every
//! verified copy as `shared = 1`, keeping a displaced direct rating in
//! `own_rating` / `own_rated_at`, and put that back when a copy stops being
//! the recording.
//!
//! Invariant: `shared = 1` only on a track with a `library_track_recordings`
//! row, of a person with a `catalog_rating_sharing` row. Recording rows
//! live only under that row, so turning sharing off drops them in one
//! statement and nothing stale comes back on the next switch-on. Turning
//! it off keeps every copy's current stars as a direct rating.
//!
//! Turning it on queues [`job::SHARE`], which converges the copies the
//! person already rated: the most recently rated copy wins, the higher
//! rating on a tie. `source_gates.rs` lists every writer of these tables.

pub mod http;
pub mod job;
pub(crate) mod sql;

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::error::CollectionsError;
use super::state::CollectionsState;

/// Whether the caller shares ratings across copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RatingSharing {
    /// True while their track ratings are kept alike on every verified
    /// copy of a recording.
    pub enabled: bool,
}

/// Body that turns rating sharing on or off.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
pub struct RatingSharingBody {
    /// True turns it on.
    pub enabled: bool,
}

/// What turning rating sharing on would change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RatingSharingConflicts {
    /// Verified recordings whose rated copies hold different ratings.
    pub conflicts: u32,
}

/// Whether `user_id` shares ratings across copies.
pub async fn status(
    state: &CollectionsState,
    user_id: &str,
) -> Result<RatingSharing, CollectionsError> {
    let user = user_id.to_owned();
    let since = state
        .db
        .read("ratings.sharing", move |conn| {
            Ok(conn
                .query_row(sql::SHARING_SINCE.text(), [&user], |row| {
                    row.get::<_, i64>(0)
                })
                .optional()?)
        })
        .await?;
    Ok(RatingSharing {
        enabled: since.is_some(),
    })
}

/// Turn sharing on or off for `user_id`; either is a no-op when already
/// so. On queues the job that converges their rated copies, in the same
/// write. Off keeps every copy's current stars as a direct rating, drops
/// their recording ratings and cancels a job still running.
pub async fn set(
    state: &CollectionsState,
    user_id: &str,
    enabled: bool,
) -> Result<RatingSharing, CollectionsError> {
    let now = state.db.now_ms();
    let (queue, user) = (state.jobs.clone(), user_id.to_owned());
    state
        .db
        .write_queueing("ratings.sharing.set", move |tx| {
            if enabled {
                if tx.execute(sql::SHARING_ON.text(), params![user, now])? == 1 {
                    job::queue_share(&queue, tx, &user, now)?;
                }
            } else if let Some(since) = tx
                .query_row(sql::SHARING_SINCE.text(), [&user], |row| {
                    row.get::<_, i64>(0)
                })
                .optional()?
            {
                tx.execute(sql::UNSHARE_USER.text(), [&user])?;
                tx.execute(sql::SHARING_OFF.text(), [&user])?;
                queue.cancel(tx, job::SHARE, &job::share_key(&user, since))?;
            }
            Ok(())
        })
        .await?;
    Ok(RatingSharing { enabled })
}

/// How many verified recordings `user_id` rated copies of differently: what
/// turning sharing on would settle. Read on the long pool, since it walks
/// every track rating the person has.
pub async fn conflicts(
    state: &CollectionsState,
    user_id: &str,
) -> Result<RatingSharingConflicts, CollectionsError> {
    let user = user_id.to_owned();
    let count = state
        .db
        .read_long("ratings.sharing.conflicts", move |conn| {
            Ok(conn.query_row(sql::CONFLICTS.text(), [&user], |row| row.get::<_, i64>(0))?)
        })
        .await?;
    Ok(RatingSharingConflicts {
        conflicts: u32::try_from(count).unwrap_or(u32::MAX),
    })
}
