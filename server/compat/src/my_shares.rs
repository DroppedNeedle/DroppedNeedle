//! The web app's share links (`/me/shares`): make a link to a song, an
//! album or a playlist, list one's own, and delete one. The same shares as
//! the Subsonic share calls, under the same rules
//! ([`crate::subsonic::share`]): off until an admin turns them on, made
//! only by admins and trusted users the download setting admits, and every
//! one expiring. Unlike the Subsonic calls they work while the OpenSubsonic
//! API is off. Anyone signed in may list and delete their own, so a person
//! who lost the right to share can still take their links down.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use droppedneedle_auth::{Curator, User};
use droppedneedle_catalog::collections::db::StoreError;
use droppedneedle_kernel::error::{ApiError, Unavailable};
use droppedneedle_kernel::extract::ValidJson;
use droppedneedle_kernel::mount::{Routes, routes};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::library::CompatError;
use crate::settings::LiveSettings;
use crate::shared::address::{ListenerConfig, share_address};
use crate::shares::{MAX_SHARE_TRACKS, ShareRow};
use crate::subsonic::ids::IdKind;
use crate::subsonic::share::{Unshareable, clamp_expiry, role_may_share, songs_for};
use crate::subsonic::store::SubsonicStore;

/// What a share is made of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ShareKind {
    /// One library song, by track id.
    Track,
    /// Every song of a library album, by album id.
    Album,
    /// Every library song of a playlist the caller may see, by playlist id.
    Playlist,
}

/// A new share.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct NewShare {
    /// What it shares.
    pub kind: ShareKind,
    /// The song, album or playlist.
    pub id: String,
    /// When it stops opening, unix milliseconds; the longest the admin
    /// allows when missing or later.
    pub expires_at: Option<i64>,
}

/// One of the caller's shares.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MyShare {
    /// The share.
    pub id: i64,
    /// The full link on the server's stated `https` public address; null
    /// when none is stated, and the web UI builds it from `path`.
    pub url: Option<String>,
    /// The link below the server's address: `/share/<id>?sig=<signature>`.
    pub path: String,
    /// What it shows first: the name of the song, album or playlist it was
    /// made from, else its first song's title.
    pub title: String,
    /// Its songs still in the library.
    pub song_count: usize,
    /// When it was made, unix milliseconds.
    pub created_at: i64,
    /// When it stops opening, unix milliseconds.
    pub expires_at: i64,
    /// Its page's last visit, unix milliseconds.
    pub last_visited_at: Option<i64>,
    /// Its page's visits.
    pub visit_count: i64,
}

/// The caller's shares, and whether they may make one.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MyShares {
    /// True when the caller may make a share now: shares are on, and they
    /// are an admin or trusted user who may download.
    pub can_share: bool,
    /// The longest a share lasts, in days.
    pub max_days: i64,
    /// Their shares, newest first.
    pub shares: Vec<MyShare>,
}

/// What the share routes read.
#[derive(Clone)]
pub struct ShareLinks {
    store: SubsonicStore,
    settings: LiveSettings,
    listener: ListenerConfig,
}

impl ShareLinks {
    /// The routes' state over the Subsonic store and the live settings.
    pub fn new(store: SubsonicStore, settings: LiveSettings, listener: ListenerConfig) -> Self {
        Self {
            store,
            settings,
            listener,
        }
    }

    /// Whether someone with `role` may make a share now. The OpenSubsonic
    /// API's switch plays no part: web shares stand on their own.
    fn may_share(&self, role: &str) -> bool {
        let settings = self.settings.subsonic();
        settings.shares_enabled && role_may_share(&settings, role)
    }

    /// Each share as the web app shows it, with the library's tracks read
    /// once for all of them.
    async fn views(&self, shares: Vec<(ShareRow, Vec<String>)>) -> Result<Vec<MyShare>, ApiError> {
        let every: Vec<String> = shares
            .iter()
            .flat_map(|(_, songs)| songs.iter().cloned())
            .collect();
        let found = self
            .store
            .get_tracks_by_file_ids(&every)
            .await
            .map_err(compat)?;
        let base = share_address(&self.settings, &self.listener, None);
        Ok(shares
            .into_iter()
            .map(|(row, songs)| {
                let shown: Vec<_> = songs.iter().filter_map(|id| found.get(id)).collect();
                let title = if row.description.is_empty() {
                    shown
                        .first()
                        .map(|track| track.title.clone())
                        .unwrap_or_default()
                } else {
                    row.description.clone()
                };
                let path = self.store.share_links().link("", row.id);
                MyShare {
                    id: row.id,
                    url: base.as_ref().map(|base| format!("{base}{path}")),
                    path,
                    title,
                    song_count: shown.len(),
                    created_at: row.created_at,
                    expires_at: row.expires_at,
                    last_visited_at: row.last_visited_at,
                    visit_count: row.visit_count,
                }
            })
            .collect())
    }
}

fn store(error: StoreError) -> ApiError {
    match error {
        StoreError::Busy(cause) => ApiError::unavailable(Unavailable::ServerBusy, cause),
        StoreError::Internal(cause) => ApiError::internal(cause),
    }
}

fn compat(error: CompatError) -> ApiError {
    match error {
        CompatError::Busy(cause) => ApiError::unavailable(Unavailable::ServerBusy, cause),
        CompatError::NotFound => ApiError::not_found(),
        other => ApiError::internal(format!("share read failed: {other:?}")),
    }
}

/// Your share links, and whether you may make one.
#[utoipa::path(
    get,
    tag = "users",
    path = "/api/v3/me/shares",
    responses(
        (status = 200, description = "The caller's shares", body = MyShares),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn list_my_shares(
    State(links): State<ShareLinks>,
    User(caller): User,
) -> Result<Json<MyShares>, ApiError> {
    let rows = links
        .store
        .shares()
        .list_with_tracks(caller.user_id())
        .await
        .map_err(store)?;
    let shares = links.views(rows).await?;
    Ok(Json(MyShares {
        can_share: links.may_share(caller.role().as_str()),
        max_days: links.settings.subsonic().share_max_days,
        shares,
    }))
}

/// Make a share link to a song, an album or a playlist.
#[utoipa::path(
    post,
    tag = "users",
    path = "/api/v3/me/shares",
    request_body = NewShare,
    responses(
        (status = 201, description = "The new share", body = MyShare),
        (status = 400, description = "The expiry is past, or more than 500 songs (INVALID_INPUT)"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Sharing is off, or the caller is not an admin or trusted user who may download (FORBIDDEN)"),
        (status = 404, description = "Nothing to share (NOT_FOUND)"),
    )
)]
pub async fn create_my_share(
    State(links): State<ShareLinks>,
    caller: Curator,
    ValidJson(body): ValidJson<NewShare>,
) -> Result<(StatusCode, Json<MyShare>), ApiError> {
    let caller = caller.into_principal();
    if !links.may_share(caller.role().as_str()) {
        return Err(ApiError::forbidden(
            "Share links are off, or only admins and trusted users who may download can share",
        ));
    }
    let kind = match body.kind {
        ShareKind::Track => IdKind::Track,
        ShareKind::Album => IdKind::Album,
        ShareKind::Playlist => IdKind::Playlist,
    };
    let shared = songs_for(&links.store, caller.user_id(), vec![(kind, body.id)])
        .await
        .map_err(|why| match why {
            Unshareable::NotFound(_) => ApiError::not_found(),
            Unshareable::TooMany => {
                ApiError::invalid_input(format!("A share holds at most {MAX_SHARE_TRACKS} songs"))
            }
            Unshareable::Store(error) => compat(error),
        })?;
    let now = links.store.clock().now_ms();
    let expires = clamp_expiry(&links.settings.subsonic(), now, body.expires_at)
        .ok_or_else(|| ApiError::invalid_input("The expiry must be in the future"))?;
    let shares = links.store.shares();
    let name = shared.name.unwrap_or_default();
    let id = shares
        .create(caller.user_id(), &name, &shared.songs, now, expires)
        .await
        .map_err(store)?;
    let row = shares
        .get(id)
        .await
        .map_err(store)?
        .ok_or_else(ApiError::not_found)?;
    let made = links
        .views(vec![(row, shared.songs)])
        .await?
        .pop()
        .ok_or_else(ApiError::not_found)?;
    Ok((StatusCode::CREATED, Json(made)))
}

/// Delete one of your share links: it stops opening at once.
#[utoipa::path(
    delete,
    tag = "users",
    path = "/api/v3/me/shares/{share_id}",
    params(("share_id" = i64, Path, description = "The share")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "No share of the caller's has that id (NOT_FOUND)"),
    )
)]
pub async fn delete_my_share(
    State(links): State<ShareLinks>,
    User(caller): User,
    Path(share_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let deleted = links
        .store
        .shares()
        .delete(share_id, caller.user_id(), false)
        .await
        .map_err(store)?;
    if deleted {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found())
    }
}

/// The caller's own share links: anyone signed in lists and deletes their
/// own, and only a curator makes one.
pub fn routes() -> Routes<ShareLinks> {
    Routes::new()
        .user(routes!(list_my_shares))
        .curator(routes!(create_my_share))
        .user(routes!(delete_my_share))
}
