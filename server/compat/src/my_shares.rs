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

use crate::library::api_error;
use crate::settings::LiveSettings;
use crate::shared::address::{ListenerConfig, share_address};
use crate::shares::{GUEST_LINK_MS, MAX_SHARE_TRACKS, ShareKind, ShareRow, new_passcode};
use crate::subsonic::ids::IdKind;
use crate::subsonic::share::{Unshareable, clamp_expiry, role_may_share, songs_for};
use crate::subsonic::store::SubsonicStore;
use droppedneedle_media::playback::jam::{JamError, JamView};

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

/// A Jam's guest link, as its host sees it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct GuestLink {
    /// The full link on the server's stated `https` public address; null
    /// when none is stated, and the web UI builds it from `path`.
    pub url: Option<String>,
    /// The link below the server's address: `/share/<id>?sig=<signature>`.
    pub path: String,
    /// The 6-digit code a guest gives to join. A QR code of the link with
    /// `#code=<code>` after it joins without typing it.
    pub code: String,
    /// When it stops opening, unix milliseconds.
    pub expires_at: i64,
    /// It took too many wrong codes and opens no more; a new link replaces it.
    pub locked: bool,
    /// The guests who joined, first joined first.
    pub guests: Vec<JamGuest>,
}

/// Someone who joined a Jam through its guest link.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct JamGuest {
    /// The guest.
    pub id: i64,
    /// The name they gave.
    pub name: String,
}

/// A Jam's guest link, and whether its host may make one.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct JamGuestLink {
    /// True when the host may make a guest link now: share links are on,
    /// and they are an admin or trusted user who may download.
    pub can_share: bool,
    /// The link; null when the Jam has none.
    pub link: Option<GuestLink>,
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
            .map_err(api_error)?;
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

impl ShareLinks {
    /// Jam `jam_id`, which `user_id` must host.
    async fn hosted(&self, user_id: &str, jam_id: &str) -> Result<JamView, ApiError> {
        let jam = self
            .store
            .jams()
            .get(user_id, jam_id)
            .await
            .map_err(|error| match error {
                JamError::NotFound => ApiError::not_found(),
                other => ApiError::internal(format!("Jam read failed: {other}")),
            })?;
        if !jam.you_host {
            return Err(ApiError::forbidden("Only the host can do that"));
        }
        Ok(jam)
    }

    /// The guests of Jam `jam_id`'s guest link, if it has one.
    async fn guest_ids(&self, jam_id: &str) -> Result<Vec<i64>, ApiError> {
        let shares = self.store.shares();
        let Some(row) = shares.guest_link(jam_id).await.map_err(store)? else {
            return Ok(Vec::new());
        };
        let guests = shares.guests(row.id).await.map_err(store)?;
        Ok(guests.into_iter().map(|guest| guest.id).collect())
    }

    /// Takes the waiting songs of guests no longer on Jam `jam_id` out.
    async fn guests_gone(&self, jam_id: &str, guest_ids: Vec<i64>) -> Result<(), ApiError> {
        self.store
            .jams()
            .guests_gone(jam_id, guest_ids)
            .await
            .map_err(|error| ApiError::internal(format!("guest songs not taken out: {error}")))
    }

    /// Jam `jam_id`'s guest link as its host sees it.
    async fn guest_link(&self, jam_id: &str) -> Result<Option<GuestLink>, ApiError> {
        let shares = self.store.shares();
        let Some(row) = shares.guest_link(jam_id).await.map_err(store)? else {
            return Ok(None);
        };
        let guests = shares.guests(row.id).await.map_err(store)?;
        let base = share_address(&self.settings, &self.listener, None);
        let path = self.store.share_links().link("", row.id);
        Ok(Some(GuestLink {
            url: base.map(|base| format!("{base}{path}")),
            path,
            code: row.passcode.clone().unwrap_or_default(),
            expires_at: row.expires_at,
            locked: !crate::subsonic::guest::is_open_guest_link(&row),
            guests: guests
                .into_iter()
                .map(|guest| JamGuest {
                    id: guest.id,
                    name: guest.name,
                })
                .collect(),
        }))
    }
}

fn store(error: StoreError) -> ApiError {
    match error {
        StoreError::Busy(cause) => ApiError::unavailable(Unavailable::ServerBusy, cause),
        StoreError::Internal(cause) => ApiError::internal(cause),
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
            Unshareable::Store(error) => api_error(error),
        })?;
    let now = links.store.clock().now_ms();
    let expires = clamp_expiry(&links.settings.subsonic(), now, body.expires_at)
        .ok_or_else(|| ApiError::invalid_input("The expiry must be in the future"))?;
    let shares = links.store.shares();
    let name = shared.name.unwrap_or_default();
    let id = shares
        .create(
            caller.user_id(),
            &name,
            shared.kind,
            &shared.songs,
            now,
            expires,
        )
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

/// The guest link of a Jam you host, and whether you may make one.
#[utoipa::path(
    get,
    tag = "jams",
    path = "/api/v3/jams/{jam_id}/guest-link",
    params(("jam_id" = String, Path, description = "The Jam")),
    responses(
        (status = 200, description = "The Jam's guest link", body = JamGuestLink),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Only the host can do that (FORBIDDEN)"),
        (status = 404, description = "No such Jam has the caller in it (NOT_FOUND)"),
    )
)]
pub async fn get_guest_link(
    State(links): State<ShareLinks>,
    User(caller): User,
    Path(jam_id): Path<String>,
) -> Result<Json<JamGuestLink>, ApiError> {
    links.hosted(caller.user_id(), &jam_id).await?;
    Ok(Json(JamGuestLink {
        can_share: links.may_share(caller.role().as_str()),
        link: links.guest_link(&jam_id).await?,
    }))
}

/// Make a guest link to a Jam you host, with a new code, in place of the
/// one it had: that link stops opening, and its guests are cut off.
#[utoipa::path(
    post,
    tag = "jams",
    path = "/api/v3/jams/{jam_id}/guest-link",
    params(("jam_id" = String, Path, description = "The Jam")),
    responses(
        (status = 201, description = "The new guest link", body = GuestLink),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Sharing is off, the caller may not share, or is not the host (FORBIDDEN)"),
        (status = 404, description = "No such Jam has the caller in it (NOT_FOUND)"),
    )
)]
pub async fn make_guest_link(
    State(links): State<ShareLinks>,
    caller: Curator,
    Path(jam_id): Path<String>,
) -> Result<(StatusCode, Json<GuestLink>), ApiError> {
    let caller = caller.into_principal();
    let jam = links.hosted(caller.user_id(), &jam_id).await?;
    if !links.may_share(caller.role().as_str()) {
        return Err(ApiError::forbidden(
            "Share links are off, or only admins and trusted users who may download can share",
        ));
    }
    let replaced = links.guest_ids(&jam_id).await?;
    let now = links.store.clock().now_ms();
    let longest = clamp_expiry(&links.settings.subsonic(), now, None)
        .ok_or_else(|| ApiError::internal("no expiry for a new guest link"))?;
    let code = new_passcode().map_err(|_| ApiError::internal("no random source for a code"))?;
    links
        .store
        .shares()
        .make_guest_link(
            caller.user_id(),
            &jam_id,
            &format!("Guest link: {}", jam.name),
            &code,
            now,
            longest.min(now + GUEST_LINK_MS),
        )
        .await
        .map_err(store)?;
    links.guests_gone(&jam_id, replaced).await?;
    let link = links
        .guest_link(&jam_id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    Ok((StatusCode::CREATED, Json(link)))
}

/// Turn off the guest link of a Jam you host: it stops opening, and its
/// guests are cut off. Their songs the host let in stay in the Jam; those
/// still waiting for the host's OK go.
#[utoipa::path(
    delete,
    tag = "jams",
    path = "/api/v3/jams/{jam_id}/guest-link",
    params(("jam_id" = String, Path, description = "The Jam")),
    responses(
        (status = 204, description = "Turned off, or there was none"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Only the host can do that (FORBIDDEN)"),
        (status = 404, description = "No such Jam has the caller in it (NOT_FOUND)"),
    )
)]
pub async fn end_guest_link(
    State(links): State<ShareLinks>,
    User(caller): User,
    Path(jam_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    links.hosted(caller.user_id(), &jam_id).await?;
    let gone = links.guest_ids(&jam_id).await?;
    links
        .store
        .shares()
        .end_guest_link(&jam_id)
        .await
        .map_err(store)?;
    links.guests_gone(&jam_id, gone).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Take a guest off the guest link of a Jam you host: they are cut off at
/// once. Their songs the host let in stay in the Jam; those still waiting
/// for the host's OK go.
#[utoipa::path(
    delete,
    tag = "jams",
    path = "/api/v3/jams/{jam_id}/guest-link/guests/{guest_id}",
    params(
        ("jam_id" = String, Path, description = "The Jam"),
        ("guest_id" = i64, Path, description = "The guest"),
    ),
    responses(
        (status = 204, description = "Taken off, or they were not on it"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Only the host can do that (FORBIDDEN)"),
        (status = 404, description = "No such Jam has the caller in it (NOT_FOUND)"),
    )
)]
pub async fn remove_guest(
    State(links): State<ShareLinks>,
    User(caller): User,
    Path((jam_id, guest_id)): Path<(String, i64)>,
) -> Result<StatusCode, ApiError> {
    links.hosted(caller.user_id(), &jam_id).await?;
    let shares = links.store.shares();
    if let Some(row) = shares.guest_link(&jam_id).await.map_err(store)? {
        shares.remove_guest(row.id, guest_id).await.map_err(store)?;
        links.guests_gone(&jam_id, vec![guest_id]).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The caller's own share links: anyone signed in lists and deletes their
/// own, and only a curator makes one. A Jam's host manages its guest link,
/// which only a curator who may share makes, as a share link.
pub fn routes() -> Routes<ShareLinks> {
    Routes::new()
        .user(routes!(list_my_shares))
        .curator(routes!(create_my_share))
        .user(routes!(delete_my_share))
        .user(routes!(get_guest_link))
        .curator(routes!(make_guest_link))
        .user(routes!(end_guest_link))
        .user(routes!(remove_guest))
}
