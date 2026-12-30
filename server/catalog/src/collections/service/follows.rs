//! Follow and new-release reads.
//!
//! A follow's auto-download state: off, or on and approved (trusted and
//! admin accounts approve themselves), or waiting for an admin, or turned
//! down. Following, the toggle and the verdicts are written by the follows
//! module in acquisition.

use super::CollectionsService;
use crate::collections::error::CollectionsError;
use crate::collections::models::{
    FollowStatusResponse, FollowedArtist, FollowedArtistListResponse, NewReleaseItem,
    NewReleaseListResponse, RecentReleasesQuery, ReleaseWindow, UnseenCountResponse,
};
use crate::collections::state::AutoDownloadState;
use crate::collections::store::FollowStore;
use crate::collections::store::follows::{
    FollowRow, ReleaseFilter, ReleaseRow, ReleaseScope, utc_date,
};
use crate::local::view::LibraryView;

/// Release log window in days: default and largest.
const RECENT_DAYS_DEFAULT: u32 = 30;
const RECENT_DAYS_MAX: u32 = 365;
/// Release log size: default and largest. The page grows by 48 per "load
/// more" and the client stops at 480.
const RECENT_LIMIT_DEFAULT: usize = 8;
const RECENT_LIMIT_MAX: usize = 500;

/// A page size within `1..=max`, or the default when absent.
fn page_size(value: Option<usize>, default: usize, max: usize) -> Result<usize, CollectionsError> {
    match value {
        None => Ok(default),
        Some(size) if (1..=max).contains(&size) => Ok(size),
        Some(_) => Err(CollectionsError::invalid(&format!(
            "limit must be between 1 and {max}"
        ))),
    }
}

/// A follow's state: intent off is off; on is active once approved or when
/// the follower's role approves itself, pending otherwise.
pub(crate) fn derive_state(row: &FollowRow) -> AutoDownloadState {
    let verdict = row.approval_state.unwrap_or(AutoDownloadState::None);
    if row.auto_download {
        // Curators approve themselves and carry no approval row.
        if row.user_role.is_curator() {
            AutoDownloadState::Approved
        } else {
            verdict
        }
    } else if matches!(
        verdict,
        AutoDownloadState::Rejected | AutoDownloadState::Revoked
    ) {
        verdict
    } else {
        AutoDownloadState::None
    }
}

fn status(artist_mbid: &str, row: Option<&FollowRow>) -> FollowStatusResponse {
    match row {
        Some(row) => FollowStatusResponse {
            artist_mbid: artist_mbid.to_owned(),
            followed: true,
            auto_download: row.auto_download,
            auto_download_state: derive_state(row),
        },
        None => FollowStatusResponse {
            artist_mbid: artist_mbid.to_owned(),
            followed: false,
            auto_download: false,
            auto_download_state: AutoDownloadState::None,
        },
    }
}

fn release_items(rows: Vec<ReleaseRow>, total: usize) -> NewReleaseListResponse {
    let items = rows
        .into_iter()
        .map(|row| NewReleaseItem {
            release_group_mbid: row.release_group_mbid,
            title: row.title,
            artist_name: row.artist_name,
            artist_mbid: row.artist_mbid,
            primary_type: row.primary_type,
            first_release_date: row.first_release_date,
            in_library: row.in_library,
            place: row.place,
            local_album_id: row.local_album_id,
        })
        .collect::<Vec<_>>();
    NewReleaseListResponse { items, total }
}

/// `YYYY-MM-DD` of the day `days` before `now` (unix seconds), UTC; the
/// epoch's day for a time outside the years -9999 to 9999.
fn date_days_ago(now: i64, days: i64) -> String {
    utc_date(now - days * 86_400)
}

/// One artist's follow status for `user_id`, read from `follows` alone.
pub async fn follow_status(
    follows: &FollowStore,
    user_id: &str,
    artist_mbid: &str,
) -> Result<FollowStatusResponse, CollectionsError> {
    let row = follows.get(user_id, artist_mbid).await?;
    Ok(status(artist_mbid, row.as_ref()))
}

impl CollectionsService<'_> {
    /// One artist's follow status for the caller.
    pub async fn follow_status(
        &self,
        user_id: &str,
        artist_mbid: &str,
    ) -> Result<FollowStatusResponse, CollectionsError> {
        follow_status(&self.state.stores.follows, user_id, artist_mbid).await
    }

    /// The caller's followed artists, newest first.
    pub async fn list_followed(
        &self,
        user_id: &str,
    ) -> Result<FollowedArtistListResponse, CollectionsError> {
        let artists = self
            .state
            .stores
            .follows
            .list(user_id)
            .await?
            .into_iter()
            .map(|row| FollowedArtist {
                auto_download_state: derive_state(&row),
                artist_mbid: row.artist_mbid,
                name: row.artist_name,
                auto_download: row.auto_download,
                followed_at: row.followed_at,
            })
            .collect();
        Ok(FollowedArtistListResponse { artists })
    }

    /// The release log: everything followed artists released in the last
    /// `days` days, albums already in the library flagged `in_library`
    /// unless the caller hides them. Undated rows fall back to when they
    /// were discovered.
    pub async fn recent_releases(
        &self,
        view: &LibraryView,
        query: &RecentReleasesQuery,
    ) -> Result<NewReleaseListResponse, CollectionsError> {
        let now = self.state.stores.follows.now_real();
        let scope = match query.window.unwrap_or_default() {
            ReleaseWindow::Recent => {
                let days = query.days.unwrap_or(RECENT_DAYS_DEFAULT);
                if !(1..=RECENT_DAYS_MAX).contains(&days) {
                    return Err(CollectionsError::invalid(&format!(
                        "days must be between 1 and {RECENT_DAYS_MAX}"
                    )));
                }
                let days = i64::from(days);
                let cutoff_ts = now - (days * 86_400) as f64;
                ReleaseScope::Recent {
                    from: date_days_ago(now as i64, days),
                    to: date_days_ago(now as i64, 0),
                    discovered: cutoff_ts,
                }
            }
            ReleaseWindow::Upcoming => ReleaseScope::Upcoming {
                after: date_days_ago(now as i64, 0),
            },
        };
        let filter = ReleaseFilter {
            scope,
            owned_too: query.include_owned.unwrap_or(true),
            limit: page_size(query.limit, RECENT_LIMIT_DEFAULT, RECENT_LIMIT_MAX)?,
            offset: 0,
        };
        let (rows, total) = self.state.stores.follows.releases(view, &filter).await?;
        Ok(release_items(rows, total))
    }

    /// Releases discovered since the caller last looked.
    pub async fn unseen_count(
        &self,
        view: &LibraryView,
    ) -> Result<UnseenCountResponse, CollectionsError> {
        let count = self.state.stores.follows.unseen_count(view).await?;
        Ok(UnseenCountResponse { count })
    }

    /// Mark everything seen.
    pub async fn mark_seen(&self, user_id: &str) -> Result<UnseenCountResponse, CollectionsError> {
        self.state.stores.follows.mark_seen(user_id).await?;
        Ok(UnseenCountResponse { count: 0 })
    }
}
