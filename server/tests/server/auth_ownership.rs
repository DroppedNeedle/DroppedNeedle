//! Two users of the same role, and what each may do to what the other owns.
//!
//! - Path-id rows: user A owns the resource the path names. User B gets
//!   the answer pinned here (403 or 404) and A's resource is unchanged
//!   after B's attempts. An admin gets the answer pinned in the admin
//!   column, on a resource of its own seeding so a destructive admin call
//!   cannot muddy the check. A, the owner, is admitted.
//! - Caller-keyed rows take no other user's id: A writes, B's read shows
//!   none of it, and B's write leaves A's alone. The list is a sample:
//!   playback start, progress and stop, scrobbling, the `/me/*`
//!   preferences and discover's ignore list are caller-keyed the same way.
//! - Body-id rows take a user-owned id in the body. They join by hand: a
//!   new route that takes one adds a row to `BODY_ID_OPERATIONS` and a
//!   check to `body_ids_never_reach_another_users_resources`.
//!
//! The coverage check holds every user and curator operation with a path
//! parameter to a row here or an exemption with its reason, so a new
//! user-owned route fails until it joins. The role matrix (401 and roles)
//! is `auth_e2e::auth_on_every_endpoint`.

use std::collections::HashMap;

use axum::http::StatusCode;
use droppedneedle::docs::ApiDoc;
use droppedneedle_acquire::downloads::{
    state::TaskStatus,
    store::{NewTask, TaskOutcome},
};
use droppedneedle_acquire::held::bulk_job::{HELD_BULK_KIND, HeldBulkJobPayload, StoredBulkAction};
use droppedneedle_acquire::held::store::{
    EntryOrigin, GroupKey, HeldRoot, HeldRows, NewEntry, NewFile,
};
use droppedneedle_acquire::reason::Reason;
use droppedneedle_acquire::requests::ledger::{RequestStatus, WantedWatch, WatchKind, WatchState};
use droppedneedle_acquire::requests::missing_tracks::{
    KIND as MISSING_TRACKS_KIND, MissingTracksPayload,
};
use droppedneedle_acquire::requests::models::RequestKind;
use droppedneedle_acquire::search_jobs::store::{JobPayload, JobStatus, JobStore, NewJob};
use serde_json::{Value, json};
use utoipa::OpenApi as _;

use crate::common::TestApp;

/// A signed-in account.
struct Who {
    id: String,
    username: String,
    auth: String,
}

/// One request as `who`. The limiter is emptied first: the table makes
/// far more calls per user than a person would.
async fn call(
    app: &TestApp,
    who: &Who,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    app.state().auth.limits.reset();
    let (status, _, bytes) = app
        .raw(method, uri, &[("authorization", who.auth.as_str())], body)
        .await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn user(app: &TestApp, username: &str) -> Who {
    let login = app.login_user(username).await;
    Who {
        id: login.user_id,
        username: username.to_owned(),
        auth: login.authorization,
    }
}

async fn trusted(app: &TestApp, admin: &Who, username: &str) -> Who {
    let who = user(app, username).await;
    let (status, body) = call(
        app,
        admin,
        "PUT",
        &format!("/api/v3/admin/users/{}/role", who.id),
        Some(json!({"role": "trusted"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    who
}

/// A resource one user owns, as the path-id rows name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owned {
    SmartPlaylist,
    Playlist,
    PublicPlaylist,
    Batch,
    AppPassword,
    Session,
    Avatar,
    Request,
    Wanted,
    Task,
    Held,
    SearchJob,
    /// An edition's tag write, a management job one of two trusted users
    /// asked for.
    TagWrite,
    /// A request still waiting, which a cancel can reach.
    LiveRequest,
    /// A failed track request.
    TrackRequest,
    /// A held entry of one of two trusted users, which only a curator may
    /// match to an album.
    HeldMatch,
    /// A queued background held bulk import job: owner or admin.
    HeldBulkJob,
    /// A queued many-album "Get missing tracks" press between two trusted
    /// users: whoever pressed it or an admin.
    MissingTracksJob,
    /// A share link, which only its owner deletes through `/me/shares`.
    Share,
    /// A playlist folder, which only its owner sees or changes.
    PlaylistFolder,
    /// A personal custom card and its per-user KV state.
    CustomCard,
    /// A Jam: its host's, with a guest who joined and whose song waits.
    Jam,
    /// A named snapshot of the owner's custom CSS.
    CssTheme,
    /// A CSS theme its owner has shared: every signed-in person reads,
    /// applies and forks it, so the other user is admitted, not refused.
    SharedCssTheme,
    /// An active Sonos speaker session: only its owner controls or stops it.
    SonosSession,
}

const ADMITTED: u16 = 0;

/// Path-id rows: the resource, the operation, B's answer, the admin's
/// answer. `ADMITTED` means anything but 401, 403, 404 or a 5xx. Within a
/// resource, destructive operations come last, since the owner pass runs
/// them in order on one resource.
const PATH_ID_ROWS: &[(Owned, &str, &str, u16, u16)] = &[
    (
        Owned::SmartPlaylist,
        "GET",
        "/api/v3/smart-playlists/{playlist_id}",
        404,
        404,
    ),
    (
        Owned::SmartPlaylist,
        "GET",
        "/api/v3/smart-playlists/{playlist_id}/tracks",
        404,
        404,
    ),
    (
        Owned::SmartPlaylist,
        "PUT",
        "/api/v3/smart-playlists/{playlist_id}",
        404,
        404,
    ),
    (
        Owned::SmartPlaylist,
        "DELETE",
        "/api/v3/smart-playlists/{playlist_id}",
        404,
        404,
    ),
    // Playlists: opening a private one answers its stub to everyone else,
    // admins included, and every other route treats it as not there.
    (
        Owned::Playlist,
        "GET",
        "/api/v3/playlists/{playlist_id}",
        403,
        403,
    ),
    (
        Owned::Playlist,
        "GET",
        "/api/v3/playlists/{playlist_id}/cover",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "GET",
        "/api/v3/playlists/{playlist_id}/export",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "PUT",
        "/api/v3/playlists/{playlist_id}",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "POST",
        "/api/v3/playlists/{playlist_id}/cover",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "POST",
        "/api/v3/playlists/{playlist_id}/resolve-sources",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "GET",
        "/api/v3/playlists/{playlist_id}/request-state",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "GET",
        "/api/v3/playlists/{playlist_id}/sync",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "PUT",
        "/api/v3/playlists/{playlist_id}/sync",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "POST",
        "/api/v3/playlists/{playlist_id}/tracks/{track_id}/spotify-album",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "POST",
        "/api/v3/playlists/{playlist_id}/request-missing",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "POST",
        "/api/v3/playlists/{playlist_id}/request-tracks",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "POST",
        "/api/v3/playlists/{playlist_id}/tracks/{track_id}/request-song",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "POST",
        "/api/v3/playlists/{playlist_id}/tracks",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "PATCH",
        "/api/v3/playlists/{playlist_id}/tracks/reorder",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "PATCH",
        "/api/v3/playlists/{playlist_id}/tracks/{track_id}",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "PATCH",
        "/api/v3/playlists/{playlist_id}/visibility",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "PUT",
        "/api/v3/playlists/{playlist_id}/rotation",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "POST",
        "/api/v3/playlists/{playlist_id}/rotation/copy",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "PUT",
        "/api/v3/playlists/{playlist_id}/folder",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "GET",
        "/api/v3/playlists/{playlist_id}/members",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "PUT",
        "/api/v3/playlists/{playlist_id}/members",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "DELETE",
        "/api/v3/playlists/{playlist_id}/tracks/{track_id}",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "POST",
        "/api/v3/playlists/{playlist_id}/tracks/remove",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "DELETE",
        "/api/v3/playlists/{playlist_id}/cover",
        404,
        404,
    ),
    (
        Owned::Playlist,
        "DELETE",
        "/api/v3/playlists/{playlist_id}",
        404,
        404,
    ),
    // A public playlist: anyone reads it, only its owner changes it.
    (
        Owned::PublicPlaylist,
        "GET",
        "/api/v3/playlists/{playlist_id}",
        200,
        200,
    ),
    (
        Owned::PublicPlaylist,
        "GET",
        "/api/v3/playlists/{playlist_id}/cover",
        200,
        200,
    ),
    (
        Owned::PublicPlaylist,
        "GET",
        "/api/v3/playlists/{playlist_id}/export",
        200,
        200,
    ),
    (
        Owned::PublicPlaylist,
        "PUT",
        "/api/v3/playlists/{playlist_id}",
        403,
        403,
    ),
    (
        Owned::PublicPlaylist,
        "POST",
        "/api/v3/playlists/{playlist_id}/cover",
        403,
        403,
    ),
    // A read: the sources of each entry.
    (
        Owned::PublicPlaylist,
        "POST",
        "/api/v3/playlists/{playlist_id}/resolve-sources",
        200,
        200,
    ),
    (
        Owned::PublicPlaylist,
        "POST",
        "/api/v3/playlists/{playlist_id}/tracks",
        403,
        403,
    ),
    (
        Owned::PublicPlaylist,
        "PATCH",
        "/api/v3/playlists/{playlist_id}/tracks/reorder",
        403,
        403,
    ),
    (
        Owned::PublicPlaylist,
        "PATCH",
        "/api/v3/playlists/{playlist_id}/tracks/{track_id}",
        403,
        403,
    ),
    (
        Owned::PublicPlaylist,
        "PATCH",
        "/api/v3/playlists/{playlist_id}/visibility",
        403,
        403,
    ),
    (
        Owned::PublicPlaylist,
        "PUT",
        "/api/v3/playlists/{playlist_id}/rotation",
        403,
        403,
    ),
    (
        Owned::PublicPlaylist,
        "POST",
        "/api/v3/playlists/{playlist_id}/rotation/copy",
        403,
        403,
    ),
    (
        Owned::PublicPlaylist,
        "GET",
        "/api/v3/playlists/{playlist_id}/members",
        403,
        403,
    ),
    (
        Owned::PublicPlaylist,
        "PUT",
        "/api/v3/playlists/{playlist_id}/members",
        403,
        403,
    ),
    (
        Owned::PublicPlaylist,
        "DELETE",
        "/api/v3/playlists/{playlist_id}/tracks/{track_id}",
        403,
        403,
    ),
    (
        Owned::PublicPlaylist,
        "POST",
        "/api/v3/playlists/{playlist_id}/tracks/remove",
        403,
        403,
    ),
    (
        Owned::PublicPlaylist,
        "DELETE",
        "/api/v3/playlists/{playlist_id}/cover",
        403,
        403,
    ),
    (
        Owned::PublicPlaylist,
        "DELETE",
        "/api/v3/playlists/{playlist_id}",
        403,
        403,
    ),
    // Discovery batches: owner or admin.
    (
        Owned::Batch,
        "GET",
        "/api/v3/discover/batches/{batch_id}",
        404,
        ADMITTED,
    ),
    (
        Owned::Batch,
        "DELETE",
        "/api/v3/discover/batches/{batch_id}",
        404,
        ADMITTED,
    ),
    // App passwords and sessions under the caller's own `/me` and
    // `/auth`: an admin's oversight is under `/admin`.
    (
        Owned::AppPassword,
        "DELETE",
        "/api/v3/me/app-passwords/{id}",
        404,
        404,
    ),
    (
        Owned::Share,
        "DELETE",
        "/api/v3/me/shares/{share_id}",
        404,
        404,
    ),
    // Playlist folders: each person's own, unseen by everyone else.
    (
        Owned::PlaylistFolder,
        "PATCH",
        "/api/v3/playlist-folders/{folder_id}",
        404,
        404,
    ),
    (
        Owned::PlaylistFolder,
        "DELETE",
        "/api/v3/playlist-folders/{folder_id}",
        404,
        404,
    ),
    // Personal custom cards and their KV state: unseen by other users and admins.
    (
        Owned::CustomCard,
        "GET",
        "/api/v3/custom-cards/{card_id}",
        404,
        404,
    ),
    (
        Owned::CustomCard,
        "GET",
        "/api/v3/custom-cards/{card_id}/export",
        404,
        404,
    ),
    (
        Owned::CustomCard,
        "PUT",
        "/api/v3/custom-cards/{card_id}",
        404,
        404,
    ),
    (
        Owned::CustomCard,
        "GET",
        "/api/v3/custom-cards/{card_id}/state",
        404,
        404,
    ),
    (
        Owned::CustomCard,
        "PUT",
        "/api/v3/custom-cards/{card_id}/state/{key}",
        404,
        404,
    ),
    (
        Owned::CustomCard,
        "DELETE",
        "/api/v3/custom-cards/{card_id}/state/{key}",
        404,
        404,
    ),
    (
        Owned::CustomCard,
        "DELETE",
        "/api/v3/custom-cards/{card_id}/state",
        404,
        404,
    ),
    (
        Owned::CustomCard,
        "DELETE",
        "/api/v3/custom-cards/{card_id}",
        404,
        404,
    ),
    // CSS themes: own-only; another person's id answers 404 to everyone else.
    (
        Owned::CssTheme,
        "GET",
        "/api/v3/me/appearance/css-themes/{theme_id}",
        404,
        404,
    ),
    (
        Owned::CssTheme,
        "PUT",
        "/api/v3/me/appearance/css-themes/{theme_id}",
        404,
        404,
    ),
    (
        Owned::CssTheme,
        "POST",
        "/api/v3/me/appearance/css-themes/{theme_id}/apply",
        404,
        404,
    ),
    (
        Owned::CssTheme,
        "DELETE",
        "/api/v3/me/appearance/css-themes/{theme_id}",
        404,
        404,
    ),
    // Shared CSS themes by id: admitted for every signed-in person, owner,
    // other user and admin alike; the appearance journey pins the 404 a
    // private, disabled or unknown id answers on these paths, and that the
    // shared list itself holds only other people's themes.
    (
        Owned::SharedCssTheme,
        "POST",
        "/api/v3/me/appearance/shared-css-themes/{theme_id}/apply",
        ADMITTED,
        ADMITTED,
    ),
    (
        Owned::SharedCssTheme,
        "POST",
        "/api/v3/me/appearance/shared-css-themes/{theme_id}/fork",
        ADMITTED,
        ADMITTED,
    ),
    (
        Owned::Session,
        "DELETE",
        "/api/v3/auth/sessions/{id}",
        404,
        404,
    ),
    // Avatars: self or admin.
    (
        Owned::Avatar,
        "GET",
        "/api/v3/users/{id}/avatar",
        403,
        ADMITTED,
    ),
    // Requests (A's has failed): a requester or an admin. Each answers
    // another user as for an unknown id; retry and cancel whatever the
    // status, so they are tried on a failed and on a waiting request.
    (
        Owned::Request,
        "POST",
        "/api/v3/requests/retry/{musicbrainz_id}",
        404,
        ADMITTED,
    ),
    (
        Owned::Request,
        "DELETE",
        "/api/v3/requests/active/{musicbrainz_id}",
        404,
        ADMITTED,
    ),
    (
        Owned::Request,
        "DELETE",
        "/api/v3/requests/history/{musicbrainz_id}",
        404,
        ADMITTED,
    ),
    (
        Owned::TrackRequest,
        "POST",
        "/api/v3/requests/tracks/{musicbrainz_id}/from-album",
        404,
        ADMITTED,
    ),
    (
        Owned::LiveRequest,
        "POST",
        "/api/v3/requests/retry/{musicbrainz_id}",
        404,
        ADMITTED,
    ),
    (
        Owned::LiveRequest,
        "DELETE",
        "/api/v3/requests/active/{musicbrainz_id}",
        404,
        ADMITTED,
    ),
    (
        Owned::LiveRequest,
        "POST",
        "/api/v3/requests/active/{musicbrainz_id}/dispatch-now",
        404,
        ADMITTED,
    ),
    (
        Owned::Wanted,
        "POST",
        "/api/v3/requests/wanted/{musicbrainz_id}/seen",
        404,
        ADMITTED,
    ),
    (
        Owned::Wanted,
        "POST",
        "/api/v3/requests/wanted/{musicbrainz_id}/resume",
        404,
        ADMITTED,
    ),
    (
        Owned::Wanted,
        "POST",
        "/api/v3/requests/wanted/{musicbrainz_id}/stop",
        404,
        ADMITTED,
    ),
    (
        Owned::Wanted,
        "DELETE",
        "/api/v3/requests/wanted/{musicbrainz_id}",
        404,
        ADMITTED,
    ),
    // Download tasks: owner or admin.
    (
        Owned::Task,
        "POST",
        "/api/v3/downloads/tasks/{task_id}/next-source",
        403,
        ADMITTED,
    ),
    (
        Owned::Task,
        "POST",
        "/api/v3/downloads/tasks/{task_id}/retry",
        403,
        ADMITTED,
    ),
    (
        Owned::Task,
        "POST",
        "/api/v3/downloads/tasks/{task_id}/cancel",
        403,
        ADMITTED,
    ),
    // Held entries: owner or admin.
    (
        Owned::Held,
        "GET",
        "/api/v3/held/files/{file_id}/audio",
        404,
        ADMITTED,
    ),
    (
        Owned::Held,
        "POST",
        "/api/v3/held/{entry_id}/recheck",
        404,
        ADMITTED,
    ),
    (
        Owned::Held,
        "POST",
        "/api/v3/held/{entry_id}/import",
        404,
        ADMITTED,
    ),
    (
        Owned::Held,
        "POST",
        "/api/v3/held/{entry_id}/discard",
        404,
        ADMITTED,
    ),
    // Matching a held entry, between two trusted users: owner or admin.
    (
        Owned::HeldMatch,
        "POST",
        "/api/v3/held/{entry_id}/match",
        404,
        ADMITTED,
    ),
    // Queued held bulk job: owner or admin; another user sees 404.
    (
        Owned::HeldBulkJob,
        "GET",
        "/api/v3/held/bulk/{job_id}",
        404,
        ADMITTED,
    ),
    // A "Get missing tracks" press, between two trusted users: the
    // presser or an admin; another curator sees 404.
    (
        Owned::MissingTracksJob,
        "GET",
        "/api/v3/requests/missing-tracks/{job_id}",
        404,
        ADMITTED,
    ),
    // Search jobs: the owner, or an admin reviewing it for them.
    (
        Owned::SearchJob,
        "GET",
        "/api/v3/downloads/search/{job_id}",
        403,
        ADMITTED,
    ),
    (
        Owned::SearchJob,
        "POST",
        "/api/v3/downloads/search/{job_id}/pick",
        403,
        ADMITTED,
    ),
    (
        Owned::SearchJob,
        "POST",
        "/api/v3/downloads/search/{job_id}/dismiss",
        403,
        ADMITTED,
    ),
    (
        Owned::SearchJob,
        "POST",
        "/api/v3/downloads/search/{job_id}/cancel",
        403,
        ADMITTED,
    ),
    // An edition's tag write, between two trusted users: writer or admin.
    (
        Owned::TagWrite,
        "GET",
        "/api/v3/library/albums/{album_id}/edition/tags/{job_id}",
        404,
        ADMITTED,
    ),
    (
        Owned::TagWrite,
        "POST",
        "/api/v3/library/albums/{album_id}/edition/tags/{job_id}/apply",
        404,
        ADMITTED,
    ),
    (
        Owned::TagWrite,
        "POST",
        "/api/v3/library/albums/{album_id}/edition/tags/{job_id}/undo",
        404,
        ADMITTED,
    ),
    // Nobody outside a Jam reaches it, admins included.
    (
        Owned::Jam,
        "POST",
        "/api/v3/jam/people/{person_id}",
        404,
        404,
    ),
    (
        Owned::Jam,
        "DELETE",
        "/api/v3/jam/people/{person_id}",
        404,
        404,
    ),
    // Active Sonos speaker sessions belong only to the user who started them.
    (
        Owned::SonosSession,
        "POST",
        "/api/v3/sonos/sessions/{session_id}/command",
        404,
        404,
    ),
    (
        Owned::SonosSession,
        "PUT",
        "/api/v3/sonos/sessions/{session_id}/queue",
        404,
        404,
    ),
    (
        Owned::SonosSession,
        "PUT",
        "/api/v3/sonos/sessions/{session_id}/group",
        404,
        404,
    ),
    (
        Owned::SonosSession,
        "POST",
        "/api/v3/sonos/sessions/{session_id}/stop",
        404,
        404,
    ),
];

/// Caller-keyed operations with a path parameter that names no user: each
/// is driven by `caller_keyed_state_stays_with_its_caller`.
const CALLER_KEYED_OPERATIONS: &[(&str, &str)] = &[
    ("PUT", "/api/v3/favorites/{kind}/{item_id}"),
    ("PUT", "/api/v3/ratings/{kind}/{item_id}"),
    ("PUT", "/api/v3/artists/{artist_mbid}/follow"),
    ("PUT", "/api/v3/artists/{artist_mbid}/auto-download"),
    ("GET", "/api/v3/remotes/{source}/connection"),
    ("PUT", "/api/v3/remotes/{source}/connection"),
    ("DELETE", "/api/v3/remotes/{source}/connection"),
    ("DELETE", "/api/v3/discover/feedback/{target}/{mbid}"),
    ("GET", "/api/v3/discover/picks/{release_group_mbid}/why"),
    ("DELETE", "/api/v3/discover/tunings/{kind}/{target}"),
    ("PUT", "/api/v3/discover/later/{release_group_mbid}"),
    ("DELETE", "/api/v3/discover/later/{release_group_mbid}"),
    ("PUT", "/api/v3/discover/stated-artists/{artist_mbid}"),
    ("DELETE", "/api/v3/discover/stated-artists/{artist_mbid}"),
    ("PUT", "/api/v3/library/albums/{album_id}/looks-wrong"),
    ("GET", "/api/v3/library/albums/{id}/similar-by-ear"),
    ("GET", "/api/v3/sound/map/album/{id}/tracks"),
    ("GET", "/api/v3/me/year-in-review/{year}"),
    ("GET", "/api/v3/me/layouts/{page}"),
    ("PUT", "/api/v3/me/layouts/{page}"),
    ("DELETE", "/api/v3/me/layouts/{page}"),
    ("GET", "/api/v3/me/layouts/{page}/inherited"),
    ("PUT", "/api/v3/me/connections/scrobble-servers/{id}"),
    ("PATCH", "/api/v3/me/connections/scrobble-servers/{id}"),
    ("DELETE", "/api/v3/me/connections/scrobble-servers/{id}"),
    ("PUT", "/api/v3/me/notifications/targets/{kind}"),
    ("POST", "/api/v3/me/notifications/targets/{kind}/re-enable"),
];

/// Operations that take a user-owned id in the body, each driven by
/// `body_ids_never_reach_another_users_resources`. Joined by hand.
const BODY_ID_OPERATIONS: &[(&str, &str)] = &[
    ("POST", "/api/v3/requests/batches/cancel"),
    ("POST", "/api/v3/held/recheck"),
    ("POST", "/api/v3/held/bulk"),
    ("POST", "/api/v3/discover/playlist-suggestions"),
    ("PUT", "/api/v3/me/layouts/{page}"),
    ("DELETE", "/api/v3/jam/songs"),
    ("POST", "/api/v3/jam/songs/place"),
    ("PUT", "/api/v3/jam/playing"),
    ("POST", "/api/v3/jam/playing/ask"),
    ("POST", "/api/v3/sound/map/inspect"),
    ("POST", "/api/v3/sound/map/tracks"),
    ("POST", "/api/v3/sound/journey"),
    ("POST", "/api/v3/sound/dj/picks"),
];

/// Resource families whose reads (GET and HEAD) hold nothing one user
/// owns. Every other operation under them is a row or an exact exemption.
const EXEMPT_READS: &[(&str, &str)] = &[
    ("/api/v3/albums/", "shared catalog albums"),
    ("/api/v3/artists/", "shared catalog artists"),
    ("/api/v3/covers/", "shared cover art"),
    (
        "/api/v3/download/local/",
        "library files, shared by everyone",
    ),
    ("/api/v3/home/genre/", "shared catalog genres"),
    ("/api/v3/library/albums/", "shared library albums"),
    ("/api/v3/library/artists/", "shared library artists"),
    (
        "/api/v3/library/contributions/",
        "contributions, shared by curators",
    ),
    (
        "/api/v3/library/reviews/",
        "library reviews, shared by curators",
    ),
    ("/api/v3/library/scan/runs/", "library scans, shared"),
    ("/api/v3/library/tracks/", "shared library tracks"),
    (
        "/api/v3/plugins/ext/",
        "a plugin's own routes: the plugin checks its caller",
    ),
    (
        "/api/v3/remotes/{source}/",
        "the caller's own remote server account",
    ),
    ("/api/v3/search/", "shared catalog search"),
    (
        "/api/v3/stream/",
        "library audio or the caller's own remote server",
    ),
    (
        "/api/v3/youtube/",
        "YouTube links, shared by everyone on the server",
    ),
];

const SHARED_ALBUM: &str = "acts on a shared library album; curators act on any";
const SHARED_CONTRIBUTION: &str =
    "contributions are shared by curators: the actor is recorded, not checked";
const SHARED_REVIEW: &str = "library reviews are shared by curators";
const SHARED_LINK: &str = "YouTube links are shared by everyone on the server";
const PLUGIN_ROUTE: &str = "a plugin's own route: the plugin checks its caller";

/// Writes under an exempt family that hold nothing one user owns.
const EXACT_EXEMPTIONS: &[(&str, &str, &str)] = &[
    (
        "POST",
        "/api/v3/jam/invites/{jam_id}",
        "only the invitee answers it; the Jam journey checks it",
    ),
    (
        "DELETE",
        "/api/v3/jam/invites/{jam_id}",
        "only the invitee answers it; the Jam journey checks it",
    ),
    (
        "DELETE",
        "/api/v3/playlists/{playlist_id}/members/me",
        "removes only the caller's own membership (reads_collections checks it)",
    ),
    (
        "POST",
        "/api/v3/albums/{album_id}/edition/acquire",
        "acquires a shared catalog album for the library",
    ),
    (
        "POST",
        "/api/v3/albums/{album_id}/refresh",
        "refreshes shared catalog metadata",
    ),
    (
        "PUT",
        "/api/v3/library/artists/{id}/musicbrainz-link",
        "a shared library artist's MusicBrainz link, set by curators",
    ),
    (
        "DELETE",
        "/api/v3/library/artists/{id}/musicbrainz-link",
        "a shared library artist's MusicBrainz link, set by curators",
    ),
    (
        "PUT",
        "/api/v3/library/albums/{album_id}/edition",
        SHARED_ALBUM,
    ),
    (
        "DELETE",
        "/api/v3/library/albums/{album_id}/edition",
        SHARED_ALBUM,
    ),
    (
        "POST",
        "/api/v3/library/albums/{album_id}/edition/confirm",
        SHARED_ALBUM,
    ),
    (
        "DELETE",
        "/api/v3/library/albums/{album_id}/looks-wrong",
        SHARED_ALBUM,
    ),
    (
        "POST",
        "/api/v3/library/albums/{album_id}/edition/extras/remove",
        SHARED_ALBUM,
    ),
    (
        "POST",
        "/api/v3/library/albums/{album_id}/removals/{removal_id}/put-back",
        SHARED_ALBUM,
    ),
    (
        "PUT",
        "/api/v3/library/albums/{album_id}/edition/files/{track_id}",
        SHARED_ALBUM,
    ),
    (
        "DELETE",
        "/api/v3/library/albums/{album_id}/edition/files/{track_id}",
        SHARED_ALBUM,
    ),
    (
        "POST",
        "/api/v3/library/albums/{album_id}/edition/undo",
        SHARED_ALBUM,
    ),
    ("POST", "/api/v3/library/folds/{fold_id}/undo", SHARED_ALBUM),
    (
        "POST",
        "/api/v3/library/artist-repairs/{repair_id}/undo",
        SHARED_ALBUM,
    ),
    (
        "POST",
        "/api/v3/library/albums/{album_id}/edition/tags",
        SHARED_ALBUM,
    ),
    (
        "POST",
        "/api/v3/library/albums/{id}/contributions",
        SHARED_ALBUM,
    ),
    ("PUT", "/api/v3/library/albums/{id}/cover", SHARED_ALBUM),
    (
        "POST",
        "/api/v3/library/albums/{id}/cover/upload",
        SHARED_ALBUM,
    ),
    ("DELETE", "/api/v3/library/albums/{id}/cover", SHARED_ALBUM),
    (
        "POST",
        "/api/v3/library/contributions/{id}/cancel",
        SHARED_CONTRIBUTION,
    ),
    (
        "POST",
        "/api/v3/library/contributions/{id}/discogs/remove",
        SHARED_CONTRIBUTION,
    ),
    (
        "POST",
        "/api/v3/library/contributions/{id}/discogs/search",
        SHARED_CONTRIBUTION,
    ),
    (
        "POST",
        "/api/v3/library/contributions/{id}/discogs/select",
        SHARED_CONTRIBUTION,
    ),
    (
        "PUT",
        "/api/v3/library/contributions/{id}/draft",
        SHARED_CONTRIBUTION,
    ),
    (
        "POST",
        "/api/v3/library/contributions/{id}/musicbrainz/attach",
        SHARED_CONTRIBUTION,
    ),
    (
        "POST",
        "/api/v3/library/contributions/{id}/musicbrainz/duplicates",
        SHARED_CONTRIBUTION,
    ),
    (
        "PUT",
        "/api/v3/library/contributions/{id}/musicbrainz/result",
        SHARED_CONTRIBUTION,
    ),
    (
        "POST",
        "/api/v3/library/contributions/{id}/musicbrainz/seed",
        SHARED_CONTRIBUTION,
    ),
    (
        "POST",
        "/api/v3/library/contributions/{id}/musicbrainz/verify",
        SHARED_CONTRIBUTION,
    ),
    (
        "POST",
        "/api/v3/library/contributions/{id}/rebuild",
        SHARED_CONTRIBUTION,
    ),
    (
        "POST",
        "/api/v3/library/reviews/{id}/approve",
        SHARED_REVIEW,
    ),
    ("POST", "/api/v3/library/reviews/{id}/detach", SHARED_REVIEW),
    ("POST", "/api/v3/library/reviews/{id}/reopen", SHARED_REVIEW),
    (
        "POST",
        "/api/v3/library/reviews/{id}/dismiss",
        SHARED_REVIEW,
    ),
    (
        "POST",
        "/api/v3/library/reviews/{id}/keep-tagged",
        SHARED_REVIEW,
    ),
    (
        "POST",
        "/api/v3/library/reviews/jobs/{job_id}/control",
        "review jobs are a shared curator queue: any curator may pause, resume or stop one",
    ),
    (
        "GET",
        "/api/v3/held/files/{file_id}/spectrogram",
        "curator-only held-file spectrogram inspection",
    ),
    (
        "DELETE",
        "/api/v3/library/tracks/{id}",
        "removes a shared library track",
    ),
    ("POST", "/api/v3/plugins/ext/{name}/{subpath}", PLUGIN_ROUTE),
    (
        "DELETE",
        "/api/v3/plugins/ext/{name}/{subpath}",
        PLUGIN_ROUTE,
    ),
    (
        "POST",
        "/api/v3/remotes/{source}/playlists/{id}/import",
        "imports from the caller's own remote account into a playlist of their own",
    ),
    (
        "POST",
        "/api/v3/acquire/spotify/playlists/{id}/import",
        "imports from the caller's own Spotify account into a playlist of their own",
    ),
    (
        "POST",
        "/api/v3/acquire/listenbrainz/playlists/{id}/import",
        "imports from the caller's own ListenBrainz account into a playlist of their own",
    ),
    ("PUT", "/api/v3/youtube/link/{album_id}", SHARED_LINK),
    ("DELETE", "/api/v3/youtube/link/{album_id}", SHARED_LINK),
    (
        "GET",
        "/api/v3/custom-cards/feeds/{slug}/data",
        "an admin-configured shared feed; card_feeds tests that allow_members = 0 answers 404 to non-admins",
    ),
];

/// The document's user and curator operations, as (method, path).
fn gated_operations() -> Vec<(String, String)> {
    let doc = serde_json::to_value(ApiDoc::openapi()).expect("document serializes");
    let mut operations = Vec::new();
    for (path, item) in doc["paths"].as_object().expect("paths") {
        for (key, operation) in item.as_object().expect("path item") {
            let scope = operation
                .pointer("/security/0/session/0")
                .and_then(Value::as_str);
            if matches!(scope, Some("user" | "curator")) {
                operations.push((key.to_uppercase(), path.clone()));
            }
        }
    }
    operations
}

/// Every user or curator operation with a path parameter is a row here
/// or exempt with a reason, and nothing listed here is stale.
#[test]
fn every_path_id_operation_is_in_the_table_or_exempt() {
    let operations = gated_operations();
    let has = |method: &str, path: &str| {
        operations
            .iter()
            .any(|(m, p)| m.as_str() == method && p.as_str() == path)
    };
    let mut wrong = Vec::new();
    for (_, method, path, _, _) in PATH_ID_ROWS {
        if !has(method, path) {
            wrong.push(format!(
                "row {method} {path} names no user or curator operation"
            ));
        }
    }
    for (method, path) in CALLER_KEYED_OPERATIONS.iter().chain(BODY_ID_OPERATIONS) {
        if !has(method, path) {
            wrong.push(format!(
                "row {method} {path} names no user or curator operation"
            ));
        }
    }
    for (method, path, _) in EXACT_EXEMPTIONS {
        if !has(method, path) {
            wrong.push(format!(
                "exemption {method} {path} names no user or curator operation"
            ));
        }
    }
    for (prefix, _) in EXEMPT_READS {
        if !operations.iter().any(|(_, p)| p.starts_with(prefix)) {
            wrong.push(format!(
                "exempt family {prefix} has no user or curator operation"
            ));
        }
    }
    for (method, path) in &operations {
        if !path.contains('{') {
            continue;
        }
        let listed = PATH_ID_ROWS
            .iter()
            .any(|(_, m, p, _, _)| m == method && p == path)
            || CALLER_KEYED_OPERATIONS
                .iter()
                .any(|(m, p)| m == method && p == path)
            || EXACT_EXEMPTIONS
                .iter()
                .any(|(m, p, _)| m == method && p == path);
        let read = method == "GET" || method == "HEAD";
        let exempt_read = read
            && EXEMPT_READS
                .iter()
                .any(|(prefix, _)| path.starts_with(prefix));
        if !listed && !exempt_read {
            wrong.push(format!(
                "{method} {path} takes a path id: add an ownership row or an exemption with its reason"
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The ids one seeded resource fills its rows' paths with.
type Ids = HashMap<&'static str, String>;

fn fill(template: &str, ids: &Ids) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let end = rest.find('}').expect("balanced braces");
        let name = &rest[start + 1..end];
        out.push_str(
            ids.get(name)
                .unwrap_or_else(|| panic!("{template}: no id for {name}")),
        );
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

const PNG: &str = "iVBORw0KGgo=";
/// Bytes that differ from the seeded cover, so a cover write that got through
/// shows in the owner's read.
const OTHER_PNG: &str = "AQIDBA==";

fn track() -> Value {
    json!({"track_name": "One", "artist_name": "Someone", "album_name": "Something"})
}

/// A body the operation decodes, so the answer is about ownership and
/// never about the body.
fn body(method: &str, template: &str, ids: &Ids) -> Option<Value> {
    let id = |name: &str| ids.get(name).cloned().unwrap_or_default();
    match (method, template) {
        ("PUT", "/api/v3/smart-playlists/{playlist_id}") => Some(json!({
            "name": "Changed",
            "rule_group": {
                "match": "all",
                "rules": [{"field": "rating", "op": "at_least", "value": 3}]
            }
        })),
        ("PUT", "/api/v3/playlists/{playlist_id}") => Some(json!({"name": "Renamed"})),
        ("POST", "/api/v3/playlists/{playlist_id}/cover") => {
            Some(json!({"content_type": "image/png", "image_base64": OTHER_PNG}))
        }
        ("POST", "/api/v3/playlists/{playlist_id}/tracks") => Some(json!({"tracks": [track()]})),
        ("PATCH", "/api/v3/playlists/{playlist_id}/tracks/reorder") => {
            Some(json!({"track_id": id("track_id"), "new_position": 1}))
        }
        ("PATCH", "/api/v3/playlists/{playlist_id}/tracks/{track_id}") => {
            Some(json!({"source_type": "local"}))
        }
        ("PUT", "/api/v3/playlists/{playlist_id}/members") => Some(json!({"user_ids": []})),
        ("PUT", "/api/v3/playlists/{playlist_id}/folder") => Some(json!({"folder_id": null})),
        ("POST", "/api/v3/sonos/sessions/{session_id}/command") => {
            Some(json!({"action": "jump", "track_index": 99}))
        }
        ("PUT", "/api/v3/sonos/sessions/{session_id}/queue") => {
            Some(json!({"upcoming_track_ids": []}))
        }
        ("PUT", "/api/v3/sonos/sessions/{session_id}/group") => Some(json!({"member_ids": []})),
        ("POST", "/api/v3/sonos/sessions/{session_id}/stop") => Some(json!({"release_only": true})),
        ("PATCH", "/api/v3/playlist-folders/{folder_id}") => Some(json!({"name": "Renamed"})),
        ("PUT", "/api/v3/custom-cards/{card_id}") => Some(json!({
            "expected_revision": 1,
            "title": "Renamed card",
            "description": "Updated copy",
            "stock": "bordered",
            "default_width": "half",
            "default_rows": 1,
            "definition": {
                "kind": "visual",
                "version": 1,
                "sources": [],
                "bands": [{
                    "id": "b1",
                    "ratio": "1",
                    "columns": [{"blocks": [{"id": "k1", "kind": "headline", "text": "Changed"}]}]
                }]
            }
        })),
        ("PUT", "/api/v3/custom-cards/{card_id}/state/{key}") => {
            Some(json!({"value": {"count": 2}}))
        }
        ("PUT", "/api/v3/playlists/{playlist_id}/sync") => Some(json!({"enabled": true})),
        ("PUT", "/api/v3/playlists/{playlist_id}/rotation") => Some(json!({"pinned": true})),
        ("PATCH", "/api/v3/playlists/{playlist_id}/visibility") => {
            Some(json!({"is_public": id("visibility") != "public"}))
        }
        ("POST", "/api/v3/playlists/{playlist_id}/tracks/remove") => {
            Some(json!({"track_ids": [id("track_id")]}))
        }
        ("POST", "/api/v3/playlists/{playlist_id}/request-missing") => {
            Some(json!({"idempotency_key": uuid::Uuid::new_v4().to_string()}))
        }
        ("POST", "/api/v3/playlists/{playlist_id}/request-tracks") => {
            Some(json!({"idempotency_key": uuid::Uuid::new_v4().to_string()}))
        }
        ("POST", "/api/v3/held/{entry_id}/match") => {
            Some(json!({"release_group_mbid": "00000000-0000-0000-0000-0000000000aa"}))
        }
        ("POST", "/api/v3/downloads/tasks/{task_id}/next-source") => {
            Some(json!({"expected_candidate_index": 0}))
        }
        ("POST", "/api/v3/downloads/search/{job_id}/pick") => Some(json!({"candidate_index": 0})),
        ("POST", "/api/v3/library/albums/{album_id}/edition/tags/{job_id}/apply") => Some(json!({
            "preview_token": "not-the-token",
            "expected_row_revision": 0,
            "idempotency_key": format!("apply-{}", id("job_id")),
        })),
        ("POST", "/api/v3/library/albums/{album_id}/edition/tags/{job_id}/undo") => Some(json!({
            "expected_row_revision": 0,
            "idempotency_key": format!("undo-{}", id("job_id")),
        })),
        ("POST", "/api/v3/me/appearance/shared-css-themes/{theme_id}/fork") => {
            // A name of the caller's own, so the owner's fork of their own
            // shared theme is not refused for reusing the original's name.
            let theme_id = id("theme_id");
            let stamp: String = theme_id.chars().take(8).collect();
            Some(json!({"name": format!("Forked {stamp}")}))
        }
        ("POST" | "PUT" | "PATCH", _) => Some(json!({})),
        _ => None,
    }
}

/// Seed one resource of `kind` for `owner`. `n` keeps instances apart.
async fn seed(app: &TestApp, kind: Owned, owner: &Who, n: u32) -> Ids {
    let mut ids = Ids::new();
    match kind {
        Owned::SmartPlaylist => {
            let (status, playlist) = call(
                app,
                owner,
                "POST",
                "/api/v3/smart-playlists",
                Some(json!({
                    "name": format!("Stars {n}"),
                    "rule_group": {
                        "match": "all",
                        "rules": [{"field": "rating", "op": "at_least", "value": 5}]
                    }
                })),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "{playlist}");
            ids.insert("playlist_id", playlist["id"].as_str().unwrap().to_owned());
        }
        Owned::Playlist | Owned::PublicPlaylist => {
            let (status, playlist) = call(
                app,
                owner,
                "POST",
                "/api/v3/playlists",
                Some(json!({"name": format!("Mine {n}")})),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "{playlist}");
            let playlist_id = playlist["id"].as_str().expect("playlist id").to_owned();
            let (status, added) = call(
                app,
                owner,
                "POST",
                &format!("/api/v3/playlists/{playlist_id}/tracks"),
                Some(json!({"tracks": [track(), track()]})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{added}");
            let track_id = added["tracks"][0]["id"]
                .as_str()
                .expect("track id")
                .to_owned();
            let (status, cover) = call(
                app,
                owner,
                "POST",
                &format!("/api/v3/playlists/{playlist_id}/cover"),
                Some(json!({"content_type": "image/png", "image_base64": PNG})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{cover}");
            if kind == Owned::PublicPlaylist {
                let (status, shown) = call(
                    app,
                    owner,
                    "PATCH",
                    &format!("/api/v3/playlists/{playlist_id}/visibility"),
                    Some(json!({"is_public": true})),
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{shown}");
                ids.insert("visibility", "public".to_owned());
            }
            ids.insert("playlist_id", playlist_id);
            ids.insert("track_id", track_id);
        }
        Owned::Batch => {
            let (status, batch) = call(
                app,
                owner,
                "POST",
                "/api/v3/discover/batches",
                Some(json!({
                    "name": format!("Batch {n}"),
                    "items": [{
                        "musicbrainz_id": format!("00000000-0000-0000-0001-{n:012}"),
                        "title": "Something",
                        "artist_name": "Someone",
                    }],
                })),
            )
            .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{batch}");
            ids.insert(
                "batch_id",
                batch["id"].as_str().expect("batch id").to_owned(),
            );
        }
        Owned::Jam => {
            app.seed(format!(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
                 updated_at) VALUES ('jam-artist-{n}', 'Someone', 'someone', 'person', 0, 0); \
                 INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                 album_artist_id, grouping_source, created_at, updated_at) VALUES \
                 ('jam-album-{n}', 'root-1', 'g-jam-{n}', 'Something', 'something', \
                 'jam-artist-{n}', 'manual', 0, 0); \
                 INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
                 path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
                 album_title, album_title_folded, file_format, ingest_source, imported_at, \
                 membership_source, availability) VALUES ('jam-track-{n}', 'jam-album-{n}', \
                 'root-1', '/music/J/{n}.flac', 'J/{n}.flac', 'h-jam-{n}', 4096, 0, 's', 'One', \
                 'one', 'Something', 'something', 'flac', 'scan', 0, 'automatic', 'indexed');"
            ))
            .await;
            let track = format!("jam-track-{n}");
            let guest = user(app, &format!("jamguest{n}")).await;
            app.seed_with(
                "UPDATE auth_users SET display_name_chosen = 1 WHERE id = ?1",
                [guest.id.as_str()],
            )
            .await;
            // A host has one Jam, so one seeded before goes.
            call(app, owner, "DELETE", "/api/v3/jam", None).await;
            let start = json!({
                "track_ids": [track, track], "player": "desk", "position_ms": 0,
                "is_playing": true, "user_ids": [guest.id],
            });
            let (status, jam) = call(app, owner, "POST", "/api/v3/jam", Some(start)).await;
            assert_eq!(status, StatusCode::CREATED, "{jam}");
            let invite = format!("/api/v3/jam/invites/{}", jam["id"].as_str().expect("id"));
            let (status, body) = call(app, &guest, "POST", &invite, None).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let ask = Some(json!({"track_ids": [track]}));
            let (status, asked) = call(app, &guest, "POST", "/api/v3/jam/songs", ask).await;
            assert_eq!(status, StatusCode::OK, "{asked}");
            ids.insert("person_id", jam["people"][1]["id"].to_string());
            ids.insert("playing", jam["queue"][0].to_string());
            ids.insert("next", jam["queue"][1].to_string());
            ids.insert("waiting", asked["waiting"][0].to_string());
        }
        Owned::SonosSession => {
            app.state()
                .settings
                .service()
                .store
                .save_secret_blocking(
                    droppedneedle_kernel::runtime_config::secret_sections::SonosSettings {
                        local_enabled: true,
                        ..Default::default()
                    },
                )
                .expect("sonos settings save");
            let session_id = format!("sonos-sess-{n}");
            droppedneedle_compat::test_support::seed_sonos_session(
                &app.state().compat.speakers(),
                &owner.id,
                &session_id,
            )
            .await;
            ids.insert("session_id", session_id);
        }
        Owned::PlaylistFolder => {
            let name = format!("Folder {n}");
            let (status, made) = call(
                app,
                owner,
                "POST",
                "/api/v3/playlist-folders",
                Some(json!({"name": name})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{made}");
            let folder_id = made["folders"]
                .as_array()
                .expect("folders")
                .iter()
                .find(|folder| folder["name"] == json!(name))
                .and_then(|folder| folder["id"].as_str())
                .expect("folder id")
                .to_owned();
            ids.insert("folder_id", folder_id);
        }
        Owned::CustomCard => {
            let (status, card) = call(
                app,
                owner,
                "POST",
                "/api/v3/custom-cards",
                Some(json!({
                    "kind": "visual",
                    "title": format!("Card {n}"),
                    "description": "Personal note",
                    "stock": "plain",
                    "default_width": "half",
                    "default_rows": 1,
                    "definition": {
                        "kind": "visual",
                        "version": 1,
                        "sources": [],
                        "bands": [{
                            "id": "b1",
                            "ratio": "1",
                            "columns": [{"blocks": [{"id": "k1", "kind": "headline", "text": "Hello"}]}]
                        }]
                    }
                })),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "{card}");
            let card_id = card["id"].as_str().expect("card id").to_owned();
            let (status, saved_state) = call(
                app,
                owner,
                "PUT",
                &format!("/api/v3/custom-cards/{card_id}/state/pref"),
                Some(json!({"value": {"count": 1}})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{saved_state}");
            ids.insert("card_id", card_id);
            ids.insert("key", "pref".to_owned());
        }
        Owned::CssTheme => {
            let (status, theme) = call(
                app,
                owner,
                "POST",
                "/api/v3/me/appearance/css-themes",
                Some(json!({"name": format!("Theme {n}"), "css": "a { color: red; }"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{theme}");
            ids.insert(
                "theme_id",
                theme["id"].as_str().expect("theme id").to_owned(),
            );
        }
        Owned::SharedCssTheme => {
            let (status, theme) = call(
                app,
                owner,
                "POST",
                "/api/v3/me/appearance/css-themes",
                Some(json!({"name": format!("Theme {n}"), "css": "a { color: red; }"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{theme}");
            let theme_id = theme["id"].as_str().expect("theme id").to_owned();
            let (status, shared) = call(
                app,
                owner,
                "PUT",
                &format!("/api/v3/me/appearance/css-themes/{theme_id}"),
                Some(json!({"visibility": "shared"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{shared}");
            ids.insert("theme_id", theme_id);
        }
        Owned::Share => {
            let id = 5000 + n;
            app.seed(format!(
                "INSERT INTO compat_shares (id, user_id, description, created_at, expires_at) \
                 VALUES ({id}, '{owner}', '', 0, 9999999999999)",
                owner = owner.id
            ))
            .await;
            ids.insert("share_id", id.to_string());
        }
        Owned::AppPassword => {
            let (status, made) = call(
                app,
                owner,
                "POST",
                "/api/v3/me/app-passwords",
                Some(json!({"name": format!("phone {n}")})),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "{made}");
            ids.insert("id", made["id"].as_str().expect("password id").to_owned());
        }
        Owned::Session => {
            let (status, signed_in) = app
                .call(
                    "POST",
                    "/api/v3/auth/login",
                    &[],
                    Some(json!({
                        "username": owner.username,
                        "password": format!("{}-password-1234", owner.username),
                        "transport": "bearer",
                    })),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{signed_in}");
            let fresh = Who {
                id: owner.id.clone(),
                username: owner.username.clone(),
                auth: format!("Bearer {}", signed_in["token"].as_str().expect("token")),
            };
            let (status, sessions) = call(app, &fresh, "GET", "/api/v3/auth/sessions", None).await;
            assert_eq!(status, StatusCode::OK, "{sessions}");
            let current = sessions["sessions"]
                .as_array()
                .expect("sessions")
                .iter()
                .find(|session| session["current"] == json!(true))
                .expect("the new session is listed");
            ids.insert("id", current["id"].as_str().expect("session id").to_owned());
        }
        Owned::Avatar => {
            let (status, me) = call(
                app,
                owner,
                "POST",
                "/api/v3/me/avatar",
                Some(json!({"content_type": "image/png", "image_base64": PNG})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{me}");
            ids.insert("id", owner.id.clone());
        }
        Owned::Request | Owned::LiveRequest => {
            let mbid = format!("00000000-0000-0000-0002-{n:012}");
            let (status, asked) = call(
                app,
                owner,
                "POST",
                "/api/v3/requests/albums",
                Some(json!({"musicbrainz_id": mbid, "artist": "Someone", "album": "Something"})),
            )
            .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{asked}");
            if kind == Owned::LiveRequest {
                ids.insert("musicbrainz_id", mbid);
                return ids;
            }
            // Failed, so a retry reaches the requester check.
            let failed = app
                .state()
                .acquire
                .flows
                .ledger
                .update_status(
                    RequestKind::Album,
                    &mbid,
                    RequestStatus::Failed,
                    Some(1_700_000_000),
                    None,
                )
                .await
                .expect("request fails");
            assert!(failed);
            ids.insert("musicbrainz_id", mbid);
        }
        Owned::TrackRequest => {
            let mbid = format!("00000000-0000-0000-0004-{n:012}");
            let (status, asked) = call(
                app,
                owner,
                "POST",
                "/api/v3/requests/tracks",
                Some(json!({
                    "recording_mbid": mbid,
                    "artist_name": "Someone",
                    "track_title": "Something",
                })),
            )
            .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{asked}");
            let failed = app
                .state()
                .acquire
                .flows
                .ledger
                .update_status(
                    RequestKind::Track,
                    &mbid,
                    RequestStatus::Failed,
                    Some(1_700_000_000),
                    None,
                )
                .await
                .expect("request fails");
            assert!(failed);
            ids.insert("musicbrainz_id", mbid);
        }
        Owned::Wanted => {
            let mbid = format!("00000000-0000-0000-0003-{n:012}");
            let enrolled = app
                .state()
                .acquire
                .flows
                .watches
                .enrol(WantedWatch {
                    key: mbid.clone(),
                    user_id: owner.id.clone(),
                    user_name: None,
                    artist_name: "Someone".to_owned(),
                    album_title: "Something".to_owned(),
                    artist_mbid: None,
                    year: None,
                    cover_url: None,
                    kind: WatchKind::Missing,
                    state: WatchState::Stopped,
                    created_at: 1_700_000_000,
                    first_release_date: None,
                    check_count: 0,
                    quiet_streak: 0,
                    next_check_at: u64::MAX / 2,
                    new_candidate_count: 1,
                    last_outcome: None,
                })
                .await
                .expect("watch enrols");
            assert!(enrolled);
            ids.insert("musicbrainz_id", mbid);
        }
        Owned::Task | Owned::Held | Owned::HeldMatch => {
            let task_id = format!("{:032x}", 0xa0000 + u64::from(n));
            let task = NewTask {
                id: task_id.clone(),
                user_id: owner.id.clone(),
                artist_name: "Someone".to_owned(),
                album_title: "Something".to_owned(),
                release_group_mbid: format!("00000000-0000-0000-0004-{n:012}"),
                origin: "user".to_owned(),
                retry_count: 9,
            };
            let user_id = owner.id.clone();
            let held = kind != Owned::Task;
            let held_dir = app.config.cache_dir.join("held");
            std::fs::create_dir_all(&held_dir).expect("held folder");
            let held_name = format!("{n} One.flac");
            std::fs::write(held_dir.join(&held_name), b"not really audio").expect("held file");
            app.state()
                .acquire
                .journal
                .run("test.seed_task", move |store| {
                    store.insert_task(&task, 1_700_000_000.0)?;
                    store.transition_task(
                        &task.id,
                        TaskStatus::Failed,
                        1_700_000_000.0,
                        Some(TaskOutcome::new(Reason::DownloadFailed, "seeded")),
                    )
                })
                .await
                .expect("task seeds");
            if held {
                let (group, task) = (format!("00000000-0000-0000-0004-{n:012}"), task_id.clone());
                let (entry_id, files) = app
                    .state()
                    .acquire
                    .db
                    .write("test.seed_held", move |tx| {
                        Ok(HeldRows::new(tx).hold(
                            &NewEntry {
                                user_id: Some(user_id),
                                origin: EntryOrigin::Download,
                                key: GroupKey::Album(group.clone()),
                                release_group_mbid: Some(group),
                                recording_mbid: None,
                                drop_item_id: None,
                                artist_name: Some("Someone".to_owned()),
                                album_title: Some("Something".to_owned()),
                            },
                            &[NewFile {
                                source_task_id: Some(task),
                                ..NewFile::new(
                                    HeldRoot::Held,
                                    &held_name,
                                    Reason::FingerprintMismatch,
                                    "soulseek",
                                )
                            }],
                            1_700_000_000_000,
                        )?)
                    })
                    .await
                    .expect("held seeds");
                ids.insert("entry_id", entry_id.to_string());
                ids.insert("file_id", files[0].expect("a new held file").to_string());
                ids.insert("source_task_id", task_id);
            } else {
                ids.insert("task_id", task_id);
            }
        }
        Owned::HeldBulkJob => {
            let payload = HeldBulkJobPayload {
                owner_user_id: owner.id.clone(),
                owner_is_admin: false,
                action: StoredBulkAction::Import,
                entry_ids: vec![1, 2, 3, 4, 5, 6],
            };
            let key = format!("held_bulk_ownership:{}:{n}", owner.id);
            let queue = app.state().jobs.queue().clone();
            let job_id = app
                .state()
                .acquire
                .db
                .write("test.seed_held_bulk_job", move |tx| {
                    let enqueued = queue
                        .enqueue_at(tx, HELD_BULK_KIND, &key, &payload, i64::MAX / 2)
                        .expect("held bulk job enqueues");
                    Ok(enqueued.id)
                })
                .await
                .expect("held bulk job seeds");
            ids.insert("job_id", job_id.to_string());
        }
        Owned::MissingTracksJob => {
            let payload = MissingTracksPayload {
                user_id: owner.id.clone(),
                albums: Vec::new(),
            };
            let key = format!("missing_tracks_ownership:{}:{n}", owner.id);
            let queue = app.state().jobs.queue().clone();
            let job_id = app
                .state()
                .acquire
                .db
                .write("test.seed_missing_tracks_job", move |tx| {
                    let enqueued = queue
                        .enqueue_at(tx, MISSING_TRACKS_KIND, &key, &payload, i64::MAX / 2)
                        .expect("missing tracks job enqueues");
                    Ok(enqueued.id)
                })
                .await
                .expect("missing tracks job seeds");
            ids.insert("job_id", job_id.to_string());
        }
        Owned::SearchJob => {
            let job_id = format!("search-job-{n}");
            let jobs = JobStore::new(app.state().acquire.db.clone());
            jobs.insert(NewJob {
                id: job_id.clone(),
                user_id: owner.id.clone(),
                artist_name: "Someone".to_owned(),
                album_title: "Something".to_owned(),
                year: None,
                release_group_mbid: None,
                release_mbid: None,
            })
            .await
            .expect("job seeds");
            assert!(
                jobs.finish(&job_id, JobStatus::Completed, JobPayload::default(), None)
                    .await
                    .expect("job finishes")
            );
            ids.insert("job_id", job_id);
        }
        Owned::TagWrite => {
            let album = format!("tag-write-album-{n}");
            let job = format!("tag-write-job-{n}");
            seed_tag_write(app, owner, &album, &job).await;
            ids.insert("album_id", album);
            ids.insert("job_id", job);
        }
    }
    ids
}

/// A planned tag write of `album`'s edition that `owner` asked for, waiting
/// to be applied, so the management worker leaves it as it is.
async fn seed_tag_write(app: &TestApp, owner: &Who, album: &str, job: &str) {
    use droppedneedle_library::management::models::{
        EditionPin, JobIntent, Origin, Revisions, Summary,
    };
    use droppedneedle_library::management::store::{NewJob, insert_job};
    let (owner, album, job) = (owner.id.clone(), album.to_owned(), job.to_owned());
    app.seed_tx(move |tx| {
        insert_job(
            tx,
            &NewJob {
                id: &job,
                requested_by: Some(&owner),
                idempotency_key: None,
                mode: "preview",
                selection_json: r#"{"kind":"tracks","ids":[]}"#,
                profile_snapshot_json: "{}",
                revisions: &Revisions {
                    profile: String::new(),
                    settings: String::new(),
                    naming: String::new(),
                    policy: String::new(),
                    overrides: String::new(),
                },
                catalog_revision: 0,
                now: 1.0,
                expires_at: 1e12,
                target_root_id: None,
                linked_job_id: None,
                summary: &Summary::default(),
                origin: Origin::Manual,
                intent: &JobIntent {
                    edition: Some(EditionPin {
                        local_album_id: album.clone(),
                        release_mbid: "00000000-0000-0000-0000-0000000000bb".to_owned(),
                        identity_revision: 1,
                    }),
                    ..JobIntent::default()
                },
                proposed_settings_revision: None,
            },
        )
        .expect("tag write seeds");
        tx.execute_batch(&format!(
            "UPDATE library_operation_jobs SET state = 'ready' WHERE id = '{job}'; \
         UPDATE library_management_job_snapshots SET phase = 'ready' WHERE job_id = '{job}';"
        ))
        .expect("tag write is planned");
    })
    .await;
}

/// What `owner` sees of the resource: the fields another user's call
/// could change.
async fn look(app: &TestApp, kind: Owned, owner: &Who, ids: &Ids) -> Value {
    let read = |uri: String| async move {
        let (status, body) = call(app, owner, "GET", &uri, None).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
        body
    };
    match kind {
        Owned::SmartPlaylist => read(fill("/api/v3/smart-playlists/{playlist_id}", ids)).await,
        Owned::Playlist | Owned::PublicPlaylist => {
            let playlist = read(fill("/api/v3/playlists/{playlist_id}", ids)).await;
            let (status, _, cover) = app
                .raw_bytes(
                    "GET",
                    &fill("/api/v3/playlists/{playlist_id}/cover", ids),
                    &[("authorization", owner.auth.as_str())],
                    Vec::new(),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "the owner reads the cover");
            json!([
                playlist["name"],
                playlist["is_public"],
                cover,
                playlist["tracks"]
            ])
        }
        Owned::Batch => read(fill("/api/v3/discover/batches/{batch_id}", ids)).await,
        Owned::AppPassword => read("/api/v3/me/app-passwords".to_owned()).await,
        Owned::Share => read("/api/v3/me/shares".to_owned()).await["shares"].clone(),
        Owned::PlaylistFolder => read("/api/v3/playlist-folders".to_owned()).await,
        Owned::Jam => {
            let mut mine = read("/api/v3/jam".to_owned()).await;
            mine["jam"]["now_ms"].take();
            mine
        }
        Owned::CustomCard => json!([
            read(fill("/api/v3/custom-cards/{card_id}", ids)).await,
            read(fill("/api/v3/custom-cards/{card_id}/state", ids)).await,
        ]),
        Owned::CssTheme | Owned::SharedCssTheme => {
            read(fill("/api/v3/me/appearance/css-themes/{theme_id}", ids)).await
        }
        Owned::Session => {
            let sessions = read("/api/v3/auth/sessions".to_owned()).await;
            json!(
                sessions["sessions"]
                    .as_array()
                    .expect("sessions")
                    .iter()
                    .map(|session| session["id"].clone())
                    .collect::<Vec<_>>()
            )
        }
        Owned::Avatar => read("/api/v3/me".to_owned()).await["avatar_url"].clone(),
        Owned::Request | Owned::LiveRequest | Owned::TrackRequest => json!([
            read("/api/v3/requests/active".to_owned()).await,
            read("/api/v3/requests/history".to_owned()).await,
        ]),
        Owned::Wanted => read("/api/v3/requests/wanted".to_owned()).await,
        Owned::Task => task_row(
            ids["task_id"].as_str(),
            read("/api/v3/downloads/tasks?page_size=100".to_owned()).await,
        ),
        Owned::Held | Owned::HeldMatch => json!([
            read("/api/v3/held".to_owned()).await,
            task_row(
                ids["source_task_id"].as_str(),
                read("/api/v3/downloads/tasks?page_size=100".to_owned()).await
            ),
        ]),
        Owned::HeldBulkJob => read(fill("/api/v3/held/bulk/{job_id}", ids)).await,
        Owned::MissingTracksJob => {
            read(fill("/api/v3/requests/missing-tracks/{job_id}", ids)).await
        }
        Owned::SearchJob => read(fill("/api/v3/downloads/search/{job_id}", ids)).await,
        Owned::TagWrite => {
            read(fill(
                "/api/v3/library/albums/{album_id}/edition/tags/{job_id}",
                ids,
            ))
            .await
        }
        Owned::SonosSession => read("/api/v3/sonos/status".to_owned()).await,
    }
}

/// Upload one file as `owner` and wait for its job to settle.
async fn drop_upload(app: &TestApp, owner: &Who) -> String {
    let audio = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/library/flac_full_01.flac"
    ))
    .expect("fixture reads");
    let boundary = "ownership-boundary";
    let mut form = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"files\"; filename=\"01.flac\"\r\n\
         Content-Type: audio/flac\r\n\r\n"
    )
    .into_bytes();
    form.extend_from_slice(&audio);
    form.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    app.state().auth.limits.reset();
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let (status, _, bytes) = app
        .raw_bytes(
            "POST",
            "/api/v3/import/uploads",
            &[
                ("authorization", owner.auth.as_str()),
                ("content-type", content_type.as_str()),
            ],
            form,
        )
        .await;
    let job: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert!(status.is_success(), "upload: {status} {job}");
    job["id"].as_str().expect("job id").to_owned()
}

/// A person's uploads stay theirs: another trusted user does not see them,
/// asking for everyone's does not help, and an admin who asks does see them.
#[tokio::test]
async fn drop_import_jobs_stay_with_their_owner() {
    let app = TestApp::start("auth-drop-jobs").await;
    let admin = Who {
        id: String::new(),
        username: "admin".to_owned(),
        auth: app.login_admin().await,
    };
    let tia = trusted(&app, &admin, "tia").await;
    let tom = trusted(&app, &admin, "tom").await;
    // An upload needs a library folder to import into.
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music folder");
    app.add_library_folder("music", &music).await;
    let job = drop_upload(&app, &tia).await;
    let lists = async |who: &Who, uri: &str| {
        let (status, body) = call(&app, who, "GET", uri, None).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
        body["jobs"]
            .as_array()
            .expect("jobs")
            .iter()
            .any(|row| row["id"] == json!(job))
    };
    assert!(lists(&tia, "/api/v3/import/jobs").await, "the owner's list");
    assert!(
        !lists(&tom, "/api/v3/import/jobs").await,
        "another trusted user's list"
    );
    assert!(
        !lists(&tom, "/api/v3/import/jobs?all=true").await,
        "all=true is for admins"
    );
    assert!(
        lists(&admin, "/api/v3/import/jobs?all=true").await,
        "an admin's full list"
    );
}

/// One task out of the owner's download list.
fn task_row(task_id: &str, list: Value) -> Value {
    list["items"]
        .as_array()
        .and_then(|items| items.iter().find(|task| task["id"] == json!(task_id)))
        .cloned()
        .unwrap_or(Value::Null)
}

fn answered(status: StatusCode, expected: u16) -> bool {
    if expected == ADMITTED {
        !matches!(status.as_u16(), 401 | 403 | 404) && !status.is_server_error()
    } else {
        status.as_u16() == expected
    }
}

/// Every path-id row, for the other user, the admin and the owner.
#[tokio::test]
async fn another_users_resources_stay_out_of_reach() {
    let app = TestApp::start("auth-ownership").await;
    let admin = Who {
        id: String::new(),
        username: "admin".to_owned(),
        auth: app.login_admin().await,
    };
    let ada = user(&app, "ada").await;
    let bob = user(&app, "bob").await;
    let tia = trusted(&app, &admin, "tia").await;
    let tom = trusted(&app, &admin, "tom").await;
    // The drop import needs a library folder to import into.
    let music = app.config.root_app_dir.join("music");
    std::fs::create_dir_all(&music).expect("music folder");
    app.add_library_folder("music", &music).await;
    let families = [
        Owned::SmartPlaylist,
        Owned::Playlist,
        Owned::PublicPlaylist,
        Owned::Batch,
        Owned::AppPassword,
        Owned::Session,
        Owned::Avatar,
        Owned::Request,
        Owned::LiveRequest,
        Owned::TrackRequest,
        Owned::Wanted,
        Owned::Task,
        Owned::Held,
        Owned::HeldMatch,
        Owned::HeldBulkJob,
        Owned::MissingTracksJob,
        Owned::SearchJob,
        Owned::TagWrite,
        Owned::Share,
        Owned::PlaylistFolder,
        Owned::CustomCard,
        Owned::Jam,
        Owned::CssTheme,
        Owned::SharedCssTheme,
        Owned::SonosSession,
    ];
    let mut wrong = Vec::new();
    for (n, kind) in (0u32..).step_by(2).zip(families) {
        let (owner, other) = if matches!(
            kind,
            Owned::TagWrite | Owned::HeldMatch | Owned::MissingTracksJob
        ) {
            (&tia, &tom)
        } else {
            (&ada, &bob)
        };
        let rows: Vec<_> = PATH_ID_ROWS.iter().filter(|row| row.0 == kind).collect();

        // The other user: refused, and the owner's resource unchanged.
        let ids = seed(&app, kind, owner, n).await;
        let before = look(&app, kind, owner, &ids).await;
        for (_, method, template, refused, _) in &rows {
            let uri = fill(template, &ids);
            let (status, body) =
                call(&app, other, method, &uri, body(method, template, &ids)).await;
            if !answered(status, *refused) {
                wrong.push(format!(
                    "other user {method} {template}: {status}, pinned {refused}: {body}"
                ));
            }
        }
        let after = look(&app, kind, owner, &ids).await;
        if before != after {
            wrong.push(format!(
                "{kind:?}: the other user's calls changed it: {before} -> {after}"
            ));
        }

        // The owner, in row order, destructive rows last.
        for (_, method, template, _, _) in &rows {
            let uri = fill(template, &ids);
            let (status, body) =
                call(&app, owner, method, &uri, body(method, template, &ids)).await;
            if !answered(status, ADMITTED) {
                wrong.push(format!("owner {method} {template}: {status}: {body}"));
            }
        }

        // The admin, on a resource of its own seeding.
        let ids = seed(&app, kind, owner, n + 1).await;
        for (_, method, template, _, pinned) in &rows {
            let uri = fill(template, &ids);
            let (status, body) =
                call(&app, &admin, method, &uri, body(method, template, &ids)).await;
            if !answered(status, *pinned) {
                wrong.push(format!(
                    "admin {method} {template}: {status}, pinned {pinned}: {body}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    app.stop().await;
}

/// Connect Apps holds no secret: any signed-in user reads it, only an admin
/// saves it.
#[tokio::test]
async fn a_plain_user_reads_connect_apps_and_cannot_save_it() {
    let app = TestApp::start("auth-connect-apps").await;
    let ada = user(&app, "ada").await;
    let (status, section) = call(&app, &ada, "GET", "/api/v3/settings/connect-apps", None).await;
    assert_eq!(status, StatusCode::OK, "{section}");
    let (status, body) = call(
        &app,
        &ada,
        "PUT",
        "/api/v3/settings/connect-apps",
        Some(section),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    app.stop().await;
}

/// Favourites, ratings, follows, play marks, remote-server links and
/// Navidrome folder choices, and theme and custom CSS belong to their
/// caller: A's never show in B's reads, and B's writes never touch A's.
#[tokio::test]
async fn caller_keyed_state_stays_with_its_caller() {
    let app = TestApp::start("auth-caller-keyed").await;
    let admin = Who {
        id: String::new(),
        username: "admin".to_owned(),
        auth: app.login_admin().await,
    };
    let ada = user(&app, "ada").await;
    let bob = user(&app, "bob").await;
    let ok = |status: StatusCode, body: &Value, what: &str| {
        assert!(status.is_success(), "{what}: {status} {body}");
    };

    // Favourites, on a library artist, album and track, and ratings.
    app.seed(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
             VALUES ('own-artist', 'Someone', 'someone', 'person', 0, 0); \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) VALUES \
             ('own-album', 'root-1', 'g-own', 'Something', 'something', 'own-artist', 'manual', 0, 0); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, ingest_source, imported_at, \
             membership_source, availability) VALUES ('own-track', 'own-album', 'root-1', \
             '/music/S/one.flac', 'S/one.flac', 'h-own', 4096, 0, 's', 'One', 'one', \
             'Something', 'something', 'flac', 'scan', 0, 'automatic', 'indexed');",
        ).await;
    // A adds the album from the server to her library: it is hers now,
    // and stays hers through a later switch to an own library.
    let (status, body) = call(
        &app,
        &ada,
        "POST",
        "/api/v3/me/library/albums",
        Some(json!({"album_ids": ["own-album"]})),
    )
    .await;
    ok(status, &body, "A adds the album to her library");
    assert_eq!(
        body["albums"],
        json!([{"id": "own-album", "place": "yours", "local_album_id": "own-album"}])
    );
    // B adds it too. A's Remove and her Add again touch only her own row.
    let albums = json!({"album_ids": ["own-album"]});
    let path = "/api/v3/me/library/albums";
    let (status, body) = call(&app, &bob, "POST", path, Some(albums.clone())).await;
    ok(status, &body, "B adds the album to his library");
    let (status, body) = call(&app, &ada, "DELETE", path, Some(albums.clone())).await;
    ok(status, &body, "A takes the album out");
    let holders = app
        .seed_tx({
            let (ada, bob) = (ada.id.clone(), bob.id.clone());
            move |tx| {
                tx.prepare(
                    "SELECT user_id, state FROM library_user_albums \
                     WHERE local_album_id = 'own-album' AND user_id IN (?1, ?2) ORDER BY 1",
                )
                .and_then(|mut read| {
                    read.query_map([&ada, &bob], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()
                })
                .expect("rows")
            }
        })
        .await;
    let mut expected = vec![
        (ada.id.clone(), "removed".to_owned()),
        (bob.id.clone(), "added".to_owned()),
    ];
    expected.sort();
    assert_eq!(holders, expected, "A's Remove leaves B's row alone");
    let (status, body) = call(&app, &ada, "POST", path, Some(albums)).await;
    ok(status, &body, "A adds the album again");
    for (kind, id, list) in [
        ("artist", "own-artist", "artists"),
        ("album", "own-album", "albums"),
        ("track", "own-track", "tracks"),
    ] {
        let favorite = format!("/api/v3/favorites/{kind}/{id}");
        let hearted = format!("/api/v3/library/{list}?favorites=true");
        let (status, body) = call(
            &app,
            &ada,
            "PUT",
            &favorite,
            Some(json!({"favorited": true})),
        )
        .await;
        ok(status, &body, &format!("A favourites the {kind}"));
        let (status, body) = call(&app, &bob, "GET", &hearted, None).await;
        ok(status, &body, &format!("B lists favourite {list}"));
        assert_eq!(body["items"], json!([]), "B sees A's favourite {kind}");
        let (status, body) = call(
            &app,
            &bob,
            "PUT",
            &favorite,
            Some(json!({"favorited": false})),
        )
        .await;
        ok(status, &body, &format!("B unfavourites the {kind}"));
        let (status, body) = call(&app, &ada, "GET", &hearted, None).await;
        ok(status, &body, &format!("A lists favourite {list}"));
        assert_eq!(
            body["items"][0]["id"],
            json!(id),
            "B's write took A's favourite {kind}: {body}"
        );
    }

    let rating = "/api/v3/ratings/album/own-album";
    let lookup = Some(json!({"album_ids": ["own-album"]}));
    let (status, body) = call(&app, &ada, "PUT", rating, Some(json!({"rating": 4}))).await;
    ok(status, &body, "A rates");
    let (status, body) = call(&app, &bob, "POST", "/api/v3/ratings/lookup", lookup.clone()).await;
    ok(status, &body, "B looks up ratings");
    assert_eq!(body["albums"], json!({}), "B sees A's rating");
    let (status, body) = call(&app, &bob, "PUT", rating, Some(json!({"rating": 0}))).await;
    ok(status, &body, "B clears a rating");
    let (status, body) = call(&app, &ada, "POST", "/api/v3/ratings/lookup", lookup).await;
    ok(status, &body, "A looks up ratings");
    assert_eq!(
        body["albums"]["own-album"],
        json!(4),
        "B's write took A's rating: {body}"
    );

    // "Looks wrong" marks: each is its own person's, and the count is
    // everyone's.
    let mark = "/api/v3/library/albums/own-album/looks-wrong";
    let edition = "/api/v3/library/albums/own-album/edition";
    let (status, body) = call(&app, &ada, "PUT", mark, Some(json!({"looks_wrong": true}))).await;
    ok(status, &body, "A marks the album");
    let (status, body) = call(&app, &bob, "GET", edition, None).await;
    ok(status, &body, "B reads the edition");
    assert_eq!(
        (
            body["looks_wrong"].clone(),
            body["looks_wrong_count"].clone()
        ),
        (json!(false), json!(1)),
        "B sees A's mark as B's own: {body}"
    );
    let (status, body) = call(&app, &bob, "PUT", mark, Some(json!({"looks_wrong": false}))).await;
    ok(status, &body, "B takes back a mark B never made");
    let (status, body) = call(&app, &ada, "GET", edition, None).await;
    ok(status, &body, "A reads the edition");
    assert_eq!(
        (
            body["looks_wrong"].clone(),
            body["looks_wrong_count"].clone()
        ),
        (json!(true), json!(1)),
        "B's write took A's mark: {body}"
    );

    // Follows and auto-download.
    let artist = "00000000-0000-0000-0006-000000000001";
    let follow = format!("/api/v3/artists/{artist}/follow");
    let auto = format!("/api/v3/artists/{artist}/auto-download");
    let status_uri = format!("/api/v3/artists/{artist}/follow-status");
    let (status, body) = call(
        &app,
        &ada,
        "PUT",
        &follow,
        Some(json!({"followed": true, "artist_name": "Someone"})),
    )
    .await;
    ok(status, &body, "A follows");
    let (status, body) = call(&app, &ada, "PUT", &auto, Some(json!({"enabled": true}))).await;
    ok(status, &body, "A asks for auto-download");
    let (status, adas) = call(&app, &ada, "GET", &status_uri, None).await;
    ok(status, &adas, "A reads follow status");
    let (status, body) = call(&app, &bob, "GET", &status_uri, None).await;
    ok(status, &body, "B reads follow status");
    assert_eq!(
        (
            body["followed"].clone(),
            body["auto_download_state"].clone()
        ),
        (json!(false), json!("none")),
        "B sees A's follow"
    );
    let (status, body) = call(&app, &bob, "GET", "/api/v3/following/artists", None).await;
    ok(status, &body, "B lists followed artists");
    assert!(
        !body.to_string().contains(artist),
        "B lists A's follow: {body}"
    );
    let (status, body) = call(&app, &bob, "PUT", &auto, Some(json!({"enabled": false}))).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "B follows nothing: {body}");
    let (status, body) = call(&app, &bob, "PUT", &follow, Some(json!({"followed": false}))).await;
    ok(status, &body, "B unfollows");
    let (status, body) = call(&app, &ada, "GET", &status_uri, None).await;
    ok(status, &body, "A reads follow status");
    assert_eq!(body, adas, "B's writes changed A's follow");

    // Play marks: the snapshot shows everyone by design, unchosen display
    // names stay empty, and B's stop clears only B's play while A's stays.
    let (status, body) = call(
        &app,
        &ada,
        "POST",
        "/api/v3/now-playing",
        Some(json!({"track_name": "One", "artist_name": "Someone", "device": "web"})),
    )
    .await;
    ok(status, &body, "A plays");
    let (status, body) = call(
        &app,
        &bob,
        "POST",
        "/api/v3/now-playing",
        Some(json!({"track_name": "Two", "artist_name": "Other", "device": "web"})),
    )
    .await;
    ok(status, &body, "B plays");
    let (status, body) = call(&app, &bob, "DELETE", "/api/v3/now-playing?device=web", None).await;
    ok(status, &body, "B stops");
    let (status, body) = call(&app, &ada, "GET", "/api/v3/now-playing", None).await;
    ok(status, &body, "A reads now playing");
    let playing = body["sessions"].as_array().expect("sessions");
    let ada_session_id = format!("{}:web", ada.id);
    let bob_session_id = format!("{}:web", bob.id);
    assert!(
        playing.iter().any(|row| {
            row["id"] == json!(ada_session_id)
                && row["track_name"] == json!("One")
                && row["artist_name"] == json!("Someone")
                && row["user_name"] == json!("")
        }),
        "B's stop ended A's play: {body}"
    );
    assert!(
        !playing
            .iter()
            .any(|row| row["id"] == json!(bob_session_id) || row["track_name"] == json!("Two")),
        "B's stop left B's play behind: {body}"
    );

    // What each told Discover: both passed on the same album and hid the
    // same artist, and B's undo takes only B's.
    let hidden_album = "6c5a1c8e-2f0b-4d8a-9b7e-3f1d2c4a5b60";
    let hidden_artist = "7d6b2d9f-3a1c-4e9b-8c8f-4a2e3d5b6c71";
    for who in [&ada, &bob] {
        app.seed(&format!(
            "INSERT INTO catalog_discover_feedback (user_id, target, target_mbid_lower, kind, \
             release_group_mbid, release_name, artist_name, created_at) \
             VALUES ('{id}', 'album', '{hidden_album}', 'no', '{hidden_album}', 'Album', \
             'Artist', 1000), ('{id}', 'artist', '{hidden_artist}', 'not_artist', '', '', \
             'Artist', 2000)",
            id = who.id
        ))
        .await;
    }
    let told = "/api/v3/discover/feedback";
    let undo_album = format!("{told}/album/{hidden_album}");
    let undo_artist = format!("{told}/artist/{hidden_artist}");
    for undo in [&undo_album, &undo_artist] {
        let (status, body) = call(&app, &bob, "DELETE", undo, None).await;
        ok(status, &body, "B undoes");
    }
    let (status, body) = call(&app, &bob, "GET", told, None).await;
    ok(status, &body, "B reads what B told Discover");
    assert_eq!(body["items"], json!([]), "B's answers stay: {body}");
    let (status, body) = call(&app, &ada, "GET", told, None).await;
    ok(status, &body, "A reads what A told Discover");
    assert_eq!(
        body["items"].as_array().map(|items| items
            .iter()
            .map(|item| item["target_mbid"].clone())
            .collect()),
        Some(vec![json!(hidden_artist), json!(hidden_album)]),
        "B's undo took A's: {body}"
    );
    let (status, body) = call(&app, &admin, "DELETE", &undo_album, None).await;
    ok(
        status,
        &body,
        "an admin undoes their own, of which there is none",
    );
    let (status, body) = call(&app, &admin, "GET", told, None).await;
    ok(status, &body, "an admin reads what they told Discover");
    assert_eq!(
        body["items"],
        json!([]),
        "an admin sees only their own: {body}"
    );
    let (status, body) = call(&app, &bob, "DELETE", &undo_album, None).await;
    ok(status, &body, "B undoes again, with nothing left to take");
    let (status, body) = call(&app, &ada, "GET", told, None).await;
    ok(status, &body, "A reads what A told Discover");
    assert_eq!(body["items"].as_array().map(Vec::len), Some(2), "{body}");

    // A pick Discover offered A: B's events about the same album stamp
    // nothing of A's, and A's own do.
    app.seed(&format!(
        "INSERT INTO catalog_discover_picks (user_id, release_group_mbid_lower, \
         release_group_mbid, first_surface, first_offered_at, last_offered_at, evidence) \
         VALUES ('{id}', '{hidden_album}', '{hidden_album}', 'deck', 1000, 1000, '{{}}')",
        id = ada.id
    ))
    .await;
    let seen = || {
        app.db()
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(shown_days), 0), \
                 COUNT(sampled_at) + COUNT(opened_at) FROM catalog_discover_picks",
                [],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .unwrap()
    };
    let picks = "/api/v3/discover/picks/events";
    for event in ["shown", "sampled", "opened"] {
        let body = json!({"release_group_mbid": hidden_album, "event": event});
        let (status, answer) = call(&app, &bob, "POST", picks, Some(body)).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "B's {event}: {answer}");
    }
    assert_eq!(seen(), (1, 0, 0), "B's events stamped A's pick");
    let body = json!({"release_group_mbid": hidden_album, "event": "shown"});
    let (status, answer) = call(&app, &ada, "POST", picks, Some(body)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "A's shown: {answer}");
    assert_eq!(seen(), (1, 1, 0), "A's own event stamps A's pick");

    // A pick in A's pool and A's "Less from this": B and an admin read no
    // evidence of it, see none of A's tunings and undo nothing of A's.
    let seed_artist = "8e7c3eaf-4b2d-4f9c-9d9a-5b3f4e6c7d82";
    app.seed(&format!(
        "INSERT INTO catalog_taste_builds (user_id, built_at, plays_counted, \
         imported_listens_counted, artists_played, seeds, incomplete) \
         VALUES ('{id}', 1000, 3, 0, 1, 1, 0); \
         INSERT INTO catalog_taste_artists (user_id, artist_mbid_lower, artist_mbid, name, \
         plays, imported_listens, months_active, weight, is_seed) \
         VALUES ('{id}', '{seed_artist}', '{seed_artist}', 'Seed', 3, 0, 1, 1.0, 1); \
         INSERT INTO catalog_discover_candidates (user_id, release_group_mbid_lower, rank, \
         kind, title, artist_mbid, artist_name, credited_artist_mbids, support, \
         group_support) VALUES ('{id}', '{hidden_album}', 0, 'new_artist', 'Album', \
         '{hidden_artist}', 'Artist', '[]', 1.0, 1.0); \
         INSERT INTO catalog_discover_candidate_paths (user_id, release_group_mbid_lower, \
         path_no, kind, source, artist_mbid, artist_name, artist_plays, artist_weight, \
         artist_albums_owned, link_strength, link_rank, link_of, named_by_labs) \
         VALUES ('{id}', '{hidden_album}', 0, 'seed', 'listenbrainz_labs', \
         '{seed_artist}', 'Seed', 3, 1.0, 0, 1.0, 1, 10, 1); \
         INSERT INTO catalog_discover_tunings (user_id, kind, target, target_name, \
         created_at) VALUES ('{id}', 'less_from_seed', '{seed_artist}', 'Seed', 1000)",
        id = ada.id
    ))
    .await;
    let why = format!("/api/v3/discover/picks/{hidden_album}/why");
    for (who, what) in [(&bob, "B"), (&admin, "an admin")] {
        let (status, body) = call(&app, who, "GET", &why, None).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "{what} read A's pick: {body}"
        );
    }
    let (status, body) = call(&app, &ada, "GET", &why, None).await;
    ok(status, &body, "A reads A's pick");
    assert_eq!(body["reason"]["line"], "Close to Seed.", "{body}");
    let tunings = "/api/v3/discover/tunings";
    let undo_tuning = format!("{tunings}/less_from_seed/{seed_artist}");
    for (who, what) in [(&bob, "B"), (&admin, "an admin")] {
        let (status, body) = call(&app, who, "DELETE", &undo_tuning, None).await;
        ok(
            status,
            &body,
            &format!("{what} undoes their own, of which there is none"),
        );
        let (status, body) = call(&app, who, "GET", tunings, None).await;
        ok(status, &body, &format!("{what} reads their tunings"));
        assert_eq!(
            body["items"],
            json!([]),
            "{what} sees only their own: {body}"
        );
    }
    let (status, body) = call(&app, &ada, "GET", tunings, None).await;
    ok(status, &body, "A reads A's tunings");
    assert_eq!(body["items"].as_array().map(Vec::len), Some(1), "{body}");

    // A's taste: B and an admin read only their own, which is empty, say
    // nothing about A's group and undo nothing of A's statement on it.
    app.seed(&format!(
        "INSERT INTO catalog_taste_groups (user_id, group_no, anchor_artist_mbid, \
         anchor_name, share, recent_share, trend) VALUES ('{id}', 0, '{seed_artist}', \
         'Seed', 1.0, 1.0, 'steady'); \
         UPDATE catalog_taste_artists SET group_no = 0 WHERE user_id = '{id}'; \
         UPDATE catalog_discover_tunings SET group_anchor_mbid = '{seed_artist}', \
         group_label = 'Seed' WHERE user_id = '{id}'",
        id = ada.id
    ))
    .await;
    let taste = "/api/v3/discover/taste";
    let by_group = json!({"kind": "phase", "group_no": 0});
    for (who, what) in [(&bob, "B"), (&admin, "an admin")] {
        let (status, body) = call(&app, who, "GET", taste, None).await;
        ok(status, &body, &format!("{what} reads their taste"));
        assert_eq!(
            (&body["made_from"], &body["groups"]),
            (&json!(null), &json!([])),
            "{what} sees only their own: {body}"
        );
        let (status, body) = call(&app, who, "POST", tunings, Some(by_group.clone())).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{what} has no group 0: {body}"
        );
        let (status, body) = call(
            &app,
            who,
            "DELETE",
            &format!("{undo_tuning}?group=true"),
            None,
        )
        .await;
        ok(status, &body, &format!("{what} undoes no group of A's"));
    }
    let (status, body) = call(&app, &ada, "GET", taste, None).await;
    ok(status, &body, "A reads A's taste");
    assert_eq!(body["groups"][0]["anchor_name"], "Seed", "{body}");
    assert_eq!(
        body["groups"][0]["artists"][0]["tuning"],
        json!({"kind": "less_from_seed", "group_anchor_mbid": seed_artist,
            "group_label": "Seed"}),
        "{body}"
    );

    // A's Later pile: B and an admin see none of it, and marking or
    // removing the same album touches only their own.
    let pile = "/api/v3/discover/later";
    let later_album = format!("{pile}/{hidden_album}");
    let named = json!({"title": "Album", "artist_name": "Artist"});
    let (status, body) = call(&app, &ada, "PUT", &later_album, Some(named.clone())).await;
    ok(status, &body, "A marks an album Later");
    for (who, what) in [(&bob, "B"), (&admin, "an admin")] {
        let (status, body) = call(&app, who, "GET", pile, None).await;
        ok(status, &body, &format!("{what} reads their pile"));
        assert_eq!(
            body["items"],
            json!([]),
            "{what} sees only their own: {body}"
        );
        let (status, body) = call(&app, who, "DELETE", &later_album, None).await;
        ok(
            status,
            &body,
            &format!("{what} removes their own, of which there is none"),
        );
    }
    let (status, body) = call(&app, &bob, "PUT", &later_album, Some(named)).await;
    ok(status, &body, "B marks the same album");
    let (status, body) = call(&app, &bob, "DELETE", &later_album, None).await;
    ok(status, &body, "B removes it again");
    let (status, body) = call(&app, &ada, "GET", pile, None).await;
    ok(status, &body, "A reads A's pile");
    assert_eq!(
        body["items"][0]["album"]["musicbrainz_id"],
        json!(hidden_album),
        "B's and the admin's changes took A's: {body}"
    );
    assert_eq!(body["total"], json!(1), "{body}");

    // The artists A named as ones A loves: B and an admin see none of
    // them, and naming or removing the same artist touches only their own.
    let stated = "/api/v3/discover/stated-artists";
    let stated_artist = format!("{stated}/{seed_artist}");
    let artist_named = json!({"artist_name": "Seed"});
    let (status, body) = call(
        &app,
        &ada,
        "PUT",
        &stated_artist,
        Some(artist_named.clone()),
    )
    .await;
    ok(status, &body, "A names an artist");
    for (who, what) in [(&bob, "B"), (&admin, "an admin")] {
        let (status, body) = call(&app, who, "GET", stated, None).await;
        ok(status, &body, &format!("{what} reads their named artists"));
        assert_eq!(
            body["items"],
            json!([]),
            "{what} sees only their own: {body}"
        );
        let (status, body) = call(&app, who, "DELETE", &stated_artist, None).await;
        ok(
            status,
            &body,
            &format!("{what} removes their own, of which there is none"),
        );
    }
    let (status, body) = call(&app, &bob, "PUT", &stated_artist, Some(artist_named)).await;
    ok(status, &body, "B names the same artist");
    let (status, body) = call(&app, &bob, "DELETE", &stated_artist, None).await;
    ok(status, &body, "B removes it again");
    let (status, body) = call(&app, &ada, "GET", stated, None).await;
    ok(status, &body, "A reads A's named artists");
    assert_eq!(
        body["items"][0]["artist_mbid"],
        json!(seed_artist),
        "B's and the admin's changes took A's: {body}"
    );

    // A's weekly set and set day: B and an admin read no set, no "dig
    // further" and no evidence of A's pick, and choosing their own day
    // leaves A's.
    let set_album = "8f7c3e0a-4b2d-4f9c-9d9a-5b3f4e6c7d93";
    let evidence = json!({
        "release_group_mbid": set_album, "title": "Set album", "artist_name": "Artist",
        "reason": {"kind": "your_artists", "line": "Close to Seed.", "artists": []},
        "seeds": [], "new_to_you": {"no_plays": true, "not_in_library": true},
        "found_by": "co_listening", "source": "listenbrainz"
    });
    app.seed(&format!(
        "INSERT INTO catalog_weekly_sets (user_id, week_start_at, built_at, plays_counted, \
         seeds, shelf_artists, shelf_albums, linked, tastes) VALUES ('{id}', 1000, 1000, 3, \
         1, 0, 0, 0, '{{\"version\":1,\"tastes\":[]}}'); \
         INSERT INTO catalog_weekly_set_picks (user_id, week_start_at, pick_no, \
         release_group_mbid_lower, release_group_mbid, title, artist_mbid, artist_name, \
         reason_line, evidence) VALUES ('{id}', 1000, 1, '{set_album}', \
         '{set_album}', 'Set album', '{hidden_artist}', 'Artist', \
         'Close to Seed.', '{evidence}'); \
         INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, artist_name, \
         album_title, requested_at, status, user_id) VALUES ('{set_album}', '{set_album}', \
         'Artist', 'Set album', 1000, 'pending', '{id}'); \
         INSERT INTO request_history_requesters (user_id, musicbrainz_id_lower, requested_at) \
         VALUES ('{id}', '{set_album}', 1000)",
        id = ada.id
    ))
    .await;
    let week = "/api/v3/discover/week";
    let more = "/api/v3/discover/week/more";
    let prefs = "/api/v3/discover/prefs";
    let set_why = format!("/api/v3/discover/picks/{set_album}/why");
    // A's past weeks and the album A kept from them: B and an admin read
    // none of either.
    let past_weeks = "/api/v3/discover/weeks";
    let found = "/api/v3/discover/found";
    for (who, what) in [(&bob, "B"), (&admin, "an admin")] {
        let (status, body) = call(&app, who, "GET", past_weeks, None).await;
        ok(status, &body, &format!("{what} reads their past weeks"));
        assert_eq!(body["items"], json!([]), "{what} sees A's weeks: {body}");
        assert_eq!(body["record"]["picked"], 0, "{what} counts A's: {body}");
        let (status, body) = call(&app, who, "GET", found, None).await;
        ok(status, &body, &format!("{what} reads what they kept"));
        assert_eq!(body["items"], json!([]), "{what} sees A's kept: {body}");
    }
    let (status, body) = call(&app, &ada, "GET", past_weeks, None).await;
    ok(status, &body, "A reads A's past weeks");
    assert_eq!(
        body["items"][0]["picks"][0]["album"]["musicbrainz_id"],
        json!(set_album),
        "{body}"
    );
    let (status, body) = call(&app, &ada, "GET", found, None).await;
    ok(status, &body, "A reads what A kept");
    assert_eq!(
        body["items"][0]["release_group_mbid"],
        json!(set_album),
        "{body}"
    );
    for (who, what) in [(&bob, "B"), (&admin, "an admin")] {
        let (status, body) = call(&app, who, "GET", week, None).await;
        ok(status, &body, &format!("{what} reads their week"));
        assert_eq!(
            body["set"],
            Value::Null,
            "{what} sees no set of A's: {body}"
        );
        let (status, body) = call(&app, who, "GET", more, None).await;
        ok(status, &body, &format!("{what} digs further"));
        assert_eq!(
            body["items"],
            json!([]),
            "{what} sees none of A's pool: {body}"
        );
        let (status, body) = call(&app, who, "GET", &set_why, None).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "{what} read A's set pick: {body}"
        );
        let chosen = json!({"set_day": "monday", "depth": "far_out", "app_playlists": true});
        let (status, body) = call(&app, who, "PUT", prefs, Some(chosen)).await;
        ok(
            status,
            &body,
            &format!("{what} chooses their own day and depth"),
        );
    }
    let (status, body) = call(&app, &bob, "PUT", prefs, Some(json!({"set_day": "monday"}))).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a day without a depth is refused: {body}"
    );
    let (status, body) = call(&app, &ada, "GET", week, None).await;
    ok(status, &body, "A reads A's week");
    assert_eq!(
        body["set"]["picks"][0]["album"]["musicbrainz_id"],
        json!(set_album),
        "{body}"
    );
    let (status, body) = call(&app, &ada, "GET", &set_why, None).await;
    ok(status, &body, "A reads A's set pick");
    assert_eq!(body["reason"]["line"], "Close to Seed.", "{body}");
    let (status, body) = call(&app, &ada, "GET", prefs, None).await;
    ok(status, &body, "A reads A's set day");
    assert_eq!(
        (&body["set_day"], &body["depth"]),
        (&json!("friday"), &json!("next_door")),
        "B's and the admin's choices left A's: {body}"
    );

    // A's new releases, from an artist A follows: B's and an admin's lists
    // hold none of them.
    let followed = "9a8d4f1b-5c3e-4a0d-8e0b-6c4f5e7d8ea4";
    let released = "0b9e5a2c-6d4f-4b1e-9f1c-7d5a6f8e9fb5";
    app.seed(format!(
        "INSERT INTO acquire_followed_artists (user_id, artist_mbid, artist_mbid_lower, \
         artist_name, followed_at, updated_at) \
         VALUES ('{id}', '{followed}', '{followed}', 'Followed', 1, 1); \
         INSERT INTO acquire_new_release_feed (release_group_mbid_lower, release_group_mbid, \
         artist_mbid_lower, artist_name, title, primary_type, first_release_date, \
         discovered_at) VALUES ('{released}', '{released}', '{followed}', 'Followed', \
         'New album', 'Album', date('now'), 1)",
        id = ada.id
    ))
    .await;
    let new_releases = "/api/v3/discover/new-releases";
    for (who, what) in [(&bob, "B"), (&admin, "an admin")] {
        let (status, body) = call(&app, who, "GET", new_releases, None).await;
        ok(status, &body, &format!("{what} reads their new releases"));
        assert_eq!(body["items"], json!([]), "{what} sees none of A's: {body}");
    }
    let (status, body) = call(&app, &ada, "GET", new_releases, None).await;
    ok(status, &body, "A reads A's new releases");
    assert_eq!(
        body["items"][0]["album"]["musicbrainz_id"],
        json!(released),
        "{body}"
    );

    // A's listening history from ListenBrainz: B's and an admin's reads
    // show none of it.
    app.seed(format!(
        "INSERT INTO media_imported_listens (user_id, listened_at, artist_name, track_name, \
         imported_at) VALUES ('{id}', 1000, 'Someone', 'Song', 1000); \
         INSERT INTO media_history_imports (user_id, state, source, updated_at) \
         VALUES ('{id}', 'current', 'upload', 1000)",
        id = ada.id
    ))
    .await;
    let listening = "/api/v3/me/listening-history";
    for (who, what, listens, state) in [
        (&ada, "A", 1, json!("current")),
        (&bob, "B", 0, Value::Null),
        (&admin, "an admin", 0, Value::Null),
    ] {
        let (status, body) = call(&app, who, "GET", listening, None).await;
        ok(status, &body, "reads their listening history");
        assert_eq!(body["imported_listens"], listens, "{what}: {body}");
        assert_eq!(body["state"], state, "{what}: {body}");
    }
    // Asking to import again acts on the caller's own history only.
    let import = "/api/v3/me/listening-history/import";
    for (who, what) in [(&bob, "B"), (&admin, "an admin")] {
        let (status, body) = call(&app, who, "POST", import, None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{what} has no link: {body}");
    }
    let (status, body) = call(&app, &ada, "GET", listening, None).await;
    ok(status, &body, "reads their listening history");
    assert_eq!(body["state"], "current", "A's import as it was: {body}");

    // A's scrobble delivery health: B's and an admin's reads show none of it.
    app.seed(format!(
        "INSERT INTO user_connections (user_id, service, connection_data, enabled, created_at, \
         updated_at) VALUES ('{id}', 'lastfm', '{{\"username\":\"ada\",\"session_key\":\"v3:tok\"}}', \
         1, 1000, 1000); \
         INSERT INTO media_scrobble_status (user_id, service, last_scrobbled_at, last_error_code, \
         last_error_at, updated_at) VALUES ('{id}', 'lastfm', 2000, NULL, NULL, 2000)",
        id = ada.id
    ))
    .await;
    let scrobble_status = "/api/v3/me/scrobble-status";
    for (who, what, last_at) in [
        (&ada, "A", json!(2)),
        (&bob, "B", Value::Null),
        (&admin, "an admin", Value::Null),
    ] {
        let (status, body) = call(&app, who, "GET", scrobble_status, None).await;
        ok(status, &body, "reads their scrobble status");
        assert_eq!(
            body["lastfm"]["last_scrobbled_at"], last_at,
            "{what}: {body}"
        );
    }

    // A's link to an admin-listed scrobble server stays A's: B's roster
    // sees it unlinked, and B's switch or unlink answers 404 and leaves it.
    app.seed(format!(
        "INSERT INTO media_scrobblers (id, name, base_url, enabled, created_at, updated_at) \
         VALUES ('s-own', 'Koito', 'https://koito.example', 1, 0, 0); \
         INSERT INTO media_scrobbler_links \
         (user_id, scrobbler_id, token_sealed, enabled, confirmed, created_at, updated_at) \
         VALUES ('{id}', 's-own', 'v3:token', 1, 0, 0, 0)",
        id = ada.id
    ))
    .await;
    let roster = "/api/v3/me/connections/scrobble-servers";
    let (status, body) = call(&app, &ada, "GET", roster, None).await;
    ok(status, &body, "A reads their scrobble server roster");
    assert_eq!(body[0]["linked"], json!(true), "{body}");
    let (status, body) = call(&app, &bob, "GET", roster, None).await;
    ok(status, &body, "B reads their scrobble server roster");
    assert_eq!(body[0]["linked"], json!(false), "{body}");
    let server = "/api/v3/me/connections/scrobble-servers/s-own";
    let (status, body) = call(
        &app,
        &bob,
        "PATCH",
        server,
        Some(json!({ "scrobbling": false })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = call(&app, &bob, "DELETE", server, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = call(&app, &ada, "GET", roster, None).await;
    ok(status, &body, "A reads their scrobble server roster again");
    assert_eq!(body[0]["linked"], json!(true), "B changed A's link: {body}");
    assert_eq!(
        body[0]["scrobbling"],
        json!(true),
        "B changed A's link: {body}"
    );

    // A's personal notification targets stay A's: B cannot see, change, or
    // re-enable A's destinations or event switches.
    app.seed(format!(
        "INSERT INTO app_notification_targets \
         (id, scope, user_id, name, kind, ntfy_topic, events_mask, enabled, created_at, updated_at) \
         VALUES ('t-own', 'user', '{id}', '', 'ntfy', 'ada-private-topic', 15, 0, 0, 0)",
        id = ada.id
    ))
    .await;
    let me_notif = "/api/v3/me/notifications";
    let (status, body) = call(&app, &ada, "GET", me_notif, None).await;
    ok(status, &body, "A reads their notifications");
    assert_eq!(
        body["ntfy"]["ntfy_topic"],
        json!("ada-private-topic"),
        "{body}"
    );
    let (status, body) = call(&app, &bob, "GET", me_notif, None).await;
    ok(status, &body, "B reads their notifications");
    assert_eq!(body["ntfy"]["configured"], json!(false), "{body}");
    let (status, _) = call(
        &app,
        &bob,
        "PUT",
        "/api/v3/me/notifications/targets/ntfy",
        Some(json!({ "ntfy_topic": "" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(&app, &ada, "GET", me_notif, None).await;
    ok(status, &body, "A still sees their ntfy target");
    assert_eq!(
        body["ntfy"]["ntfy_topic"],
        json!("ada-private-topic"),
        "B cleared A's topic: {body}"
    );

    // Forgetting takes the caller's history only: B's forget and an
    // admin's leave A's pick and listens, and A's takes them.
    let forget = "/api/v3/discover/history";
    let a_pick = || -> i64 {
        app.db()
            .query_row(
                "SELECT COUNT(*) FROM catalog_discover_picks \
                 WHERE user_id = ?1 AND release_group_mbid_lower = ?2",
                [ada.id.as_str(), hidden_album],
                |row| row.get(0),
            )
            .unwrap()
    };
    let a_listens = || -> i64 {
        app.db()
            .query_row(
                "SELECT COUNT(*) FROM media_imported_listens WHERE user_id = ?1",
                [ada.id.as_str()],
                |row| row.get(0),
            )
            .unwrap()
    };
    for (who, what) in [(&bob, "B"), (&admin, "an admin")] {
        let (status, answer) = call(&app, who, "DELETE", forget, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{what} forgets: {answer}");
        assert_eq!(a_pick(), 1, "{what}'s forget took A's pick");
        assert_eq!(a_listens(), 1, "{what}'s forget took A's listens");
    }
    let (status, answer) = call(&app, &ada, "DELETE", forget, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "A forgets: {answer}");
    assert_eq!(a_pick(), 0, "A's forget takes A's pick");
    assert_eq!(a_listens(), 0, "A's forget takes A's listens");

    // A's year in review: B and an admin read only their own year, which
    // has none of A's plays.
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after 1970")
        .as_millis();
    app.seed(format!(
        "INSERT INTO library_play_history (id, user_id, track_name, artist_name, played_at) \
         VALUES ('ada-year-1', '{id}', 'One', 'Someone', {at}), \
         ('ada-year-2', '{id}', 'Two', 'Someone', {at})",
        id = ada.id,
        at = now_ms - 1000
    ))
    .await;
    let years = "/api/v3/me/year-in-review?zone=UTC";
    let (status, body) = call(&app, &ada, "GET", years, None).await;
    ok(status, &body, "A lists their years");
    assert_eq!(body["years"][0]["plays"], 2, "{body}");
    let year = body["years"][0]["year"].clone();
    let review = format!("/api/v3/me/year-in-review/{year}?zone=UTC");
    let (status, body) = call(&app, &ada, "GET", &review, None).await;
    ok(status, &body, "A reads their year");
    assert_eq!(body["plays"], 2, "{body}");
    for (who, what) in [(&bob, "B"), (&admin, "an admin")] {
        let (status, body) = call(&app, who, "GET", years, None).await;
        ok(status, &body, &format!("{what} lists their years"));
        assert_eq!(
            body["years"],
            json!([{
                "year": year,
                "plays": 0,
                "state": "too_few_plays",
                "listened_ms": 0,
                "includes_listens": false,
            }]),
            "{what} sees A's plays: {body}"
        );
        let (status, body) = call(&app, who, "GET", &review, None).await;
        ok(status, &body, &format!("{what} reads their year"));
        assert_eq!(body["plays"], 0, "{what} sees A's plays: {body}");
    }

    // Remote-server links and folder choices, against the mock Navidrome.
    let navidrome = droppedneedle_testkit::remotes::serve_navidrome()
        .await
        .expect("mock Navidrome serves");
    let (status, mut settings) =
        call(&app, &admin, "GET", "/api/v3/settings/navidrome", None).await;
    ok(status, &settings, "admin reads Navidrome settings");
    settings["navidrome_url"] = json!(navidrome.base_url);
    settings["enabled"] = json!(true);
    let (status, body) = call(
        &app,
        &admin,
        "PUT",
        "/api/v3/settings/navidrome",
        Some(settings),
    )
    .await;
    ok(status, &body, "admin saves Navidrome settings");
    let link = Some(json!({
        "username": droppedneedle_testkit::remotes::NAVIDROME_USER,
        "password": "pw",
    }));
    let connection = "/api/v3/remotes/navidrome/connection";
    let (status, body) = call(&app, &ada, "PUT", connection, link.clone()).await;
    ok(status, &body, "A links Navidrome");
    let (status, body) = call(&app, &bob, "GET", connection, None).await;
    ok(status, &body, "B reads the link");
    assert_eq!(body["connected"], json!(false), "B sees A's link: {body}");
    assert!(
        body["server_url"].is_null(),
        "B sees the server address: {body}"
    );
    let (status, body) = call(&app, &bob, "DELETE", connection, None).await;
    ok(status, &body, "B unlinks");
    let (status, body) = call(&app, &ada, "GET", connection, None).await;
    ok(status, &body, "A reads the link");
    assert_eq!(
        body["connected"],
        json!(true),
        "B's unlink ended A's: {body}"
    );
    assert_eq!(
        body["server_url"],
        json!(navidrome.base_url),
        "A's linked tile lost the server address: {body}"
    );

    let folders = "/api/v3/remotes/navidrome/folders";
    let (status, body) = call(
        &app,
        &ada,
        "PUT",
        folders,
        Some(json!({"mode": "selected", "selected_folder_ids": ["folder-1"]})),
    )
    .await;
    ok(status, &body, "A picks folders");
    let (status, body) = call(&app, &bob, "PUT", connection, link).await;
    ok(status, &body, "B links Navidrome");
    let (status, body) = call(&app, &bob, "GET", folders, None).await;
    ok(status, &body, "B reads folders");
    assert_eq!(
        body["mode"],
        json!("all"),
        "B sees A's folder choice: {body}"
    );
    let (status, body) = call(
        &app,
        &bob,
        "PUT",
        folders,
        Some(json!({"mode": "all", "selected_folder_ids": []})),
    )
    .await;
    ok(status, &body, "B picks all folders");
    let (status, body) = call(&app, &ada, "GET", folders, None).await;
    ok(status, &body, "A reads folders");
    assert_eq!(
        body["mode"],
        json!("selected"),
        "B's choice changed A's: {body}"
    );

    // With a shared Navidrome account, B is still not linked: no address.
    let (status, mut settings) =
        call(&app, &admin, "GET", "/api/v3/settings/navidrome", None).await;
    ok(status, &settings, "admin reads Navidrome settings");
    settings["username"] = json!(droppedneedle_testkit::remotes::NAVIDROME_USER);
    settings["password"] = json!("pw");
    let (status, body) = call(
        &app,
        &admin,
        "PUT",
        "/api/v3/settings/navidrome",
        Some(settings),
    )
    .await;
    ok(status, &body, "admin shares the Navidrome account");
    let (status, body) = call(&app, &bob, "DELETE", connection, None).await;
    ok(status, &body, "B drops its own link");
    let (status, body) = call(&app, &bob, "GET", connection, None).await;
    ok(status, &body, "B reads the shared account");
    assert_eq!(
        (body["link"].clone(), body["account_label"].clone()),
        (json!("none"), json!("Shared Navidrome account")),
        "B is not on the shared account: {body}"
    );
    assert!(
        body["server_url"].is_null(),
        "B sees the server address on the shared account: {body}"
    );

    // Theme and custom CSS, and the saves of that CSS.
    let appearance = "/api/v3/me/appearance";
    let saves = "/api/v3/me/appearance/css-saves";
    let mine = json!({"theme": "midnight", "custom_css": {"text": "a { color: red; }"}});
    let (status, body) = call(&app, &ada, "PUT", appearance, Some(mine)).await;
    ok(status, &body, "A saves an appearance");
    let (status, body) = call(&app, &bob, "GET", appearance, None).await;
    ok(status, &body, "B reads its appearance");
    assert_eq!(
        (body["stored"].clone(), body["custom_css"]["text"].clone()),
        (json!(false), json!("")),
        "B sees A's appearance: {body}"
    );
    let (status, body) = call(&app, &bob, "GET", saves, None).await;
    ok(status, &body, "B lists its CSS saves");
    assert_eq!(body, json!([]), "B sees A's CSS saves");
    let theirs = json!({"theme": "light", "custom_css": {"text": "", "enabled": false}});
    let (status, body) = call(&app, &bob, "PUT", appearance, Some(theirs)).await;
    ok(status, &body, "B saves an appearance");
    let (status, body) = call(&app, &ada, "GET", appearance, None).await;
    ok(status, &body, "A reads its appearance");
    assert_eq!(
        (
            body["theme"].clone(),
            body["custom_css"]["text"].clone(),
            body["custom_css"]["enabled"].clone()
        ),
        (json!("midnight"), json!("a { color: red; }"), json!(true)),
        "B's write took A's appearance: {body}"
    );
    let (status, body) = call(&app, &ada, "GET", saves, None).await;
    ok(status, &body, "A lists its CSS saves");
    assert_eq!(body.as_array().map(Vec::len), Some(1), "{body}");

    // Page layouts: A's personal layout stays isolated from B's reads, writes and resets.
    let layout_uri = "/api/v3/me/layouts/home";
    let adas_layout = json!({
        "expected_revision": 0,
        "document": {
            "version": 1,
            "show_year_in_review": false,
            "items": [
                {"kind": "builtin", "id": "bi_your_music_card", "widget": "your_music_card", "width": "full"}
            ],
            "hidden": [
                "import_card", "now_playing_card", "popular_albums", "trending_artists",
                "discover_preview_card", "weekly_exploration", "your_top_albums",
                "recently_played", "recently_added", "new_from_your_artists", "genre_list",
                "favorite_artists", "library_artists", "library_albums", "latest_releases",
                "anniversaries"
            ]
        }
    });
    let (status, body) = call(&app, &ada, "PUT", layout_uri, Some(adas_layout)).await;
    ok(status, &body, "A saves a home layout");
    let (status, body) = call(&app, &bob, "GET", layout_uri, None).await;
    ok(status, &body, "B reads its home layout");
    assert_eq!(
        body["has_personal_layout"],
        json!(false),
        "B sees A's layout: {body}"
    );
    assert_eq!(
        body["document"]["show_year_in_review"],
        json!(true),
        "{body}"
    );
    let inherited = "/api/v3/me/layouts/home/inherited";
    let (status, body) = call(&app, &ada, "GET", inherited, None).await;
    ok(status, &body, "A reads the layout it inherits");
    assert_eq!(
        body["document"]["show_year_in_review"],
        json!(true),
        "A's own layout came back as its inherited one: {body}"
    );
    let (status, body) = call(&app, &bob, "DELETE", layout_uri, None).await;
    ok(status, &body, "B resets its own home layout");
    let (status, body) = call(&app, &ada, "GET", layout_uri, None).await;
    ok(status, &body, "A reads its home layout after B's reset");
    assert_eq!(
        body["has_personal_layout"],
        json!(true),
        "B's reset cleared A's layout: {body}"
    );
    assert_eq!(
        body["document"]["show_year_in_review"],
        json!(false),
        "{body}"
    );

    // Clearing finished watches: B's reaches only B's, an admin's everyone's.
    let ids = seed(&app, Owned::Wanted, &ada, 900).await;
    let stop = fill("/api/v3/requests/wanted/{musicbrainz_id}/stop", &ids);
    let (status, body) = call(&app, &ada, "POST", &stop, None).await;
    ok(status, &body, "A stops its watch");
    let clear = "/api/v3/requests/wanted/clear-finished";
    let (status, body) = call(&app, &bob, "POST", clear, None).await;
    ok(status, &body, "B clears its finished watches");
    assert_eq!(body["removed"], json!(0), "B reached A's watch: {body}");
    let (status, body) = call(&app, &admin, "POST", clear, None).await;
    ok(status, &body, "admin clears every finished watch");
    assert_eq!(
        body["removed"],
        json!(1),
        "admin's clear missed A's: {body}"
    );

    // Similar Albums by Ear respects each caller's own library view (`?view=mine`).
    let (status, body) = call(
        &app,
        &admin,
        "PUT",
        "/api/v3/settings/library/sound-analysis",
        Some(json!({
            "sound_analysis_enabled": true,
            "sound_analysis_paused": false
        })),
    )
    .await;
    ok(status, &body, "admin enables sound analysis");
    let ada_id = ada.id.clone();
    let bob_id = bob.id.clone();
    app.seed_tx(move |tx| -> Result<(), rusqlite::Error> {
        let vec_bytes = |deg: f64| -> Vec<u8> {
            let rad = deg.to_radians();
            let mut v = vec![0.0f32; 200];
            v[0] = rad.cos() as f32;
            v[1] = rad.sin() as f32;
            v.iter().flat_map(|f| f.to_le_bytes()).collect()
        };
        let tags = vec![10u8; 50];
        tx.execute(
            "UPDATE auth_users SET library_mode = 'own', adds_need_approval = 0 WHERE id IN (?1, ?2)",
            rusqlite::params![&ada_id, &bob_id],
        )?;
        for (ar, alb, t1, t2, deg) in [
            ("ar_sbe_1", "al_sbe_1", "t_sbe_1a", "t_sbe_1b", 0.0f64),
            ("ar_sbe_2", "al_sbe_2", "t_sbe_2a", "t_sbe_2b", 4.0f64),
        ] {
            tx.execute(
                "INSERT OR IGNORE INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
                 VALUES (?1, ?1, ?1, 'group', 1, 1)",
                [ar],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO local_albums \
                 (id, root_id, grouping_key, title, title_folded, album_artist_name, album_artist_name_folded, \
                  album_artist_id, year, grouping_source, created_at, updated_at) \
                 VALUES (?1, 'r1', ?1, ?1, ?1, ?2, ?2, ?2, 2022, 'automatic', 1, 1)",
                rusqlite::params![alb, ar],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO local_album_artists (local_album_id, position, local_artist_id, role) \
                 VALUES (?1, 0, ?2, 'main')",
                rusqlite::params![alb, ar],
            )?;
            for (idx, tid) in [t1, t2].into_iter().enumerate() {
                tx.execute(
                    "INSERT INTO local_tracks \
                     (id, local_album_id, root_id, file_path, relative_path, path_hash, file_size_bytes, \
                      file_mtime_ns, stat_revision, title, title_folded, artist_name, artist_name_folded, \
                      album_title, album_title_folded, album_artist_name, album_artist_name_folded, \
                      disc_number, track_number, year, duration_seconds, file_format, availability, \
                      ingest_source, imported_at, membership_source) \
                     VALUES (?1, ?2, 'r1', ?3, ?4, ?5, 1000, 1, 'rev1', ?1, ?1, ?6, ?6, ?2, ?2, ?6, ?6, \
                      1, ?7, 2022, 200.0, 'flac', 'indexed', 'scan', 1, 'automatic')",
                    rusqlite::params![
                        tid,
                        alb,
                        format!("/music/{tid}.flac"),
                        format!("{tid}.flac"),
                        format!("hash-{tid}"),
                        ar,
                        (idx + 1) as i64,
                    ],
                )?;
                tx.execute(
                    "INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
                     VALUES (?1, 0, ?2, 'main')",
                    rusqlite::params![tid, ar],
                )?;
                tx.execute(
                    "INSERT INTO library_sound_analyses \
                     (local_track_id, analysis_version, stat_revision, model, outcome, vector, tags, \
                      analysed_seconds, analysed_at, tags_indexed_version) \
                     VALUES (?1, 1, 'rev1', 'MSD_musicnn', 'analysed', ?2, ?3, 180.0, 1000, 1)",
                    rusqlite::params![tid, vec_bytes(deg + idx as f64), &tags],
                )?;
            }
        }
        // A owns both albums; B owns only the seed album.
        for alb in ["al_sbe_1", "al_sbe_2"] {
            tx.execute(
                "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
                 VALUES (?1, ?2, 'added', 1000)",
                rusqlite::params![&ada_id, alb],
            )?;
        }
        tx.execute(
            "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
             VALUES (?1, 'al_sbe_1', 'added', 1000)",
            [&bob_id],
        )?;
        Ok(())
    })
    .await
    .expect("seed similar-by-ear fixtures");

    let sbe_uri = "/api/v3/library/albums/al_sbe_1/similar-by-ear?view=mine";
    let (status, body) = call(&app, &ada, "GET", sbe_uri, None).await;
    ok(status, &body, "A reads similar-by-ear under view=mine");
    assert_eq!(body["albums"].as_array().map(Vec::len), Some(1), "{body}");
    assert_eq!(body["albums"][0]["album_id"], json!("al_sbe_2"), "{body}");

    let (status, body) = call(&app, &bob, "GET", sbe_uri, None).await;
    ok(status, &body, "B reads similar-by-ear under view=mine");
    assert_eq!(
        body["albums"].as_array().map(Vec::len),
        Some(0),
        "B must not see A's album under view=mine: {body}"
    );
    // Asking similar-by-ear or sound map album tracks for A's album under view=mine refuses with 404.
    let (status, body) = call(
        &app,
        &bob,
        "GET",
        "/api/v3/library/albums/al_sbe_2/similar-by-ear?view=mine",
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "B must get 404 on similar-by-ear for A's album under view=mine: {body}"
    );
    let (status, body) = call(
        &app,
        &bob,
        "GET",
        "/api/v3/sound/map/album/al_sbe_1/tracks?view=mine",
        None,
    )
    .await;
    ok(status, &body, "B reads sound map tracks for own album");
    let (status, body) = call(
        &app,
        &bob,
        "GET",
        "/api/v3/sound/map/album/al_sbe_2/tracks?view=mine",
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "B must get 404 on sound map tracks for A's album under view=mine: {body}"
    );
    app.stop().await;
}

/// Operations that name a user-owned resource in the body reach only the
/// caller's own.
#[tokio::test]
async fn body_ids_never_reach_another_users_resources() {
    let app = TestApp::start("auth-body-ids").await;
    let admin = Who {
        id: String::new(),
        username: "admin".to_owned(),
        auth: app.login_admin().await,
    };
    let ada = user(&app, "ada").await;
    let bob = user(&app, "bob").await;

    // Cancelling requests in bulk.
    let ids = seed(&app, Owned::LiveRequest, &ada, 0).await;
    let before = look(&app, Owned::LiveRequest, &ada, &ids).await;
    let (status, body) = call(
        &app,
        &bob,
        "POST",
        "/api/v3/requests/batches/cancel",
        Some(json!({"musicbrainz_ids": [ids["musicbrainz_id"]]})),
    )
    .await;
    assert_eq!(
        (status, body["cancelled"].clone()),
        (StatusCode::OK, json!(0)),
        "{body}"
    );
    assert_eq!(
        look(&app, Owned::LiveRequest, &ada, &ids).await,
        before,
        "B cancelled A's request"
    );

    // Re-checking held files in bulk.
    let ids = seed(&app, Owned::Held, &ada, 1).await;
    let before = look(&app, Owned::Held, &ada, &ids).await;
    let entry_id: i64 = ids["entry_id"].parse().expect("numeric entry id");
    let (status, body) = call(
        &app,
        &bob,
        "POST",
        "/api/v3/held/recheck",
        Some(json!({"entry_ids": [entry_id]})),
    )
    .await;
    assert_eq!(
        (status, body["results"].clone()),
        (StatusCode::OK, json!([])),
        "B reached A's held file: {body}"
    );
    assert_eq!(
        look(&app, Owned::Held, &ada, &ids).await,
        before,
        "B re-checked A's held file"
    );

    // Discarding held entries in bulk: B's call names A's entry and leaves
    // it; A's own call discards it.
    let bulk = Some(json!({"entry_ids": [entry_id], "action": "discard"}));
    let (status, body) = call(&app, &bob, "POST", "/api/v3/held/bulk", bulk.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["results"][0]["done"].is_null(),
        "B reached A's held entry: {body}"
    );
    assert_eq!(
        look(&app, Owned::Held, &ada, &ids).await,
        before,
        "B discarded A's held entry"
    );
    let (status, body) = call(&app, &ada, "POST", "/api/v3/held/bulk", bulk).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["results"][0]["done"]["discarded"], json!(1), "{body}");
    let too_many: Vec<i64> = (1..=26).collect();
    let bulk = Some(json!({"entry_ids": too_many, "action": "import"}));
    let (status, body) = call(&app, &ada, "POST", "/api/v3/held/bulk", bulk).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "more than 25 entries: {body}"
    );

    // Suggestions for a private playlist: only its owner, never an admin,
    // since admins never see another user's private playlist.
    let ids = seed(&app, Owned::Playlist, &ada, 2).await;
    let suggest = Some(json!({"playlist_id": ids["playlist_id"]}));
    let uri = "/api/v3/discover/playlist-suggestions";
    let (status, body) = call(&app, &bob, "POST", uri, suggest.clone()).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "other user: {body}");
    let (status, body) = call(&app, &admin, "POST", uri, suggest.clone()).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "admin: {body}");
    let (status, body) = call(&app, &ada, "POST", uri, suggest).await;
    assert!(answered(status, ADMITTED), "owner: {status} {body}");

    // Pinning another user's private playlist or smart playlist in a personal layout.
    let smart_ids = seed(&app, Owned::SmartPlaylist, &ada, 3).await;
    let layout_uri = "/api/v3/me/layouts/home";
    let with_private_playlist = json!({
        "expected_revision": 0,
        "document": {
            "version": 1,
            "show_year_in_review": true,
            "items": [{
                "kind": "custom",
                "id": "cw_pl",
                "width": "full",
                "config": {"widget": "playlist_shelf", "playlist_ids": [ids["playlist_id"]]}
            }],
            "hidden": []
        }
    });
    for who in [&bob, &admin] {
        let (status, body) = call(
            &app,
            who,
            "PUT",
            layout_uri,
            Some(with_private_playlist.clone()),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "private playlist in layout for {}: {body}",
            who.username
        );
    }
    let with_smart_playlist = json!({
        "expected_revision": 0,
        "document": {
            "version": 1,
            "show_year_in_review": true,
            "items": [{
                "kind": "custom",
                "id": "cw_sp",
                "width": "full",
                "config": {"widget": "smart_playlist_shelf", "smart_playlist_ids": [smart_ids["playlist_id"]]}
            }],
            "hidden": []
        }
    });
    for who in [&bob, &admin] {
        let (status, body) = call(
            &app,
            who,
            "PUT",
            layout_uri,
            Some(with_smart_playlist.clone()),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "smart playlist in layout for {}: {body}",
            who.username
        );
    }
    let (status, body) = call(&app, &ada, "PUT", layout_uri, Some(with_private_playlist)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "owner pins own private playlist: {body}"
    );
    let mut with_smart_rev1 = with_smart_playlist;
    with_smart_rev1["expected_revision"] = json!(1);
    let (status, body) = call(&app, &ada, "PUT", layout_uri, Some(with_smart_rev1)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "owner pins own smart playlist: {body}"
    );

    // Pinning another user's personal custom card in a personal layout.
    let card_ids = seed(&app, Owned::CustomCard, &ada, 4).await;
    let with_personal_card = json!({
        "expected_revision": 0,
        "document": {
            "version": 1,
            "show_year_in_review": true,
            "items": [{
                "kind": "card",
                "id": "cc_other",
                "card_id": card_ids["card_id"],
                "width": "half",
                "rows": 1
            }],
            "hidden": []
        }
    });
    for who in [&bob, &admin] {
        let (status, body) = call(
            &app,
            who,
            "PUT",
            layout_uri,
            Some(with_personal_card.clone()),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "personal custom card in layout for {}: {body}",
            who.username
        );
    }
    let mut with_card_rev2 = with_personal_card;
    with_card_rev2["expected_revision"] = json!(2);
    let (status, body) = call(&app, &ada, "PUT", layout_uri, Some(with_card_rev2)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "owner pins own personal custom card: {body}"
    );

    // A Jam's songs are named by number. B hosts one too, so every call is
    // theirs to make, and naming A's songs still changes nothing of A's.
    let theirs = seed(&app, Owned::Jam, &ada, 5).await;
    seed(&app, Owned::Jam, &bob, 6).await;
    let before = look(&app, Owned::Jam, &ada, &theirs).await;
    let number = |id: &str| theirs[id].parse::<i64>().expect("a number");
    let all = [number("playing"), number("next"), number("waiting")];
    for (method, uri, body) in [
        ("DELETE", "/api/v3/jam/songs", json!({"song_ids": all})),
        (
            "POST",
            "/api/v3/jam/songs/place",
            json!({"song_ids": [all[2]]}),
        ),
        (
            "POST",
            "/api/v3/jam/songs/place",
            json!({"song_ids": [all[1]], "after": all[0]}),
        ),
        (
            "PUT",
            "/api/v3/jam/playing",
            json!({"player": "desk", "song_id": all[1], "position_ms": 0, "is_playing": true}),
        ),
    ] {
        let (status, answer) = call(&app, &bob, method, uri, Some(body)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{method} {uri}: {answer}");
    }
    let (status, answer) = call(
        &app,
        &bob,
        "POST",
        "/api/v3/jam/playing/ask",
        Some(json!({"does": "next", "song_id": all[0]})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "POST /api/v3/jam/playing/ask: {answer}"
    );
    assert_eq!(
        answer["playing"].get("asked"),
        None,
        "foreign song is a no-op"
    );
    assert_eq!(
        look(&app, Owned::Jam, &ada, &theirs).await,
        before,
        "B reached A's Jam"
    );

    // Sound Hub POST body-ID endpoints (`map/inspect`, `map/tracks`, `journey`, and `dj/picks`):
    // switching ada/bob to `library_mode = 'own'` at the end of this test verifies that naming
    // another user's private library albums or tracks in the request body under `view=mine`
    // (or omitted default `view`) never returns another user's items.
    let (status, body) = call(
        &app,
        &admin,
        "PUT",
        "/api/v3/settings/library/sound-analysis",
        Some(json!({
            "sound_analysis_enabled": true,
            "sound_analysis_paused": false
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "admin enables sound analysis: {body}"
    );
    let ada_id = ada.id.clone();
    let bob_id = bob.id.clone();
    app.seed_tx(move |tx| -> Result<(), rusqlite::Error> {
        let vec_bytes = |deg: f64| -> Vec<u8> {
            let rad = deg.to_radians();
            let mut v = vec![0.0f32; 200];
            v[0] = rad.cos() as f32;
            v[1] = rad.sin() as f32;
            v.iter().flat_map(|f| f.to_le_bytes()).collect()
        };
        let tags = vec![10u8; 50];
        tx.execute(
            "UPDATE auth_users SET library_mode = 'own', adds_need_approval = 0 WHERE id IN (?1, ?2)",
            rusqlite::params![&ada_id, &bob_id],
        )?;
        for (ar, alb, tid, deg) in [
            ("ar_body_a1", "al_body_a1", "t_body_a1", 0.0f64),
            ("ar_body_a2", "al_body_a2", "t_body_a2", 4.0f64),
            ("ar_body_b1", "al_body_b1", "t_body_b1", 2.0f64),
        ] {
            tx.execute(
                "INSERT OR IGNORE INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
                 VALUES (?1, ?1, ?1, 'group', 1, 1)",
                [ar],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO local_albums \
                 (id, root_id, grouping_key, title, title_folded, album_artist_name, album_artist_name_folded, \
                  album_artist_id, year, grouping_source, created_at, updated_at) \
                 VALUES (?1, 'r1', ?1, ?1, ?1, ?2, ?2, ?2, 2022, 'automatic', 1, 1)",
                rusqlite::params![alb, ar],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO local_album_artists (local_album_id, position, local_artist_id, role) \
                 VALUES (?1, 0, ?2, 'main')",
                rusqlite::params![alb, ar],
            )?;
            tx.execute(
                "INSERT INTO local_tracks \
                 (id, local_album_id, root_id, file_path, relative_path, path_hash, file_size_bytes, \
                  file_mtime_ns, stat_revision, title, title_folded, artist_name, artist_name_folded, \
                  album_title, album_title_folded, album_artist_name, album_artist_name_folded, \
                  disc_number, track_number, year, duration_seconds, file_format, availability, \
                  ingest_source, imported_at, membership_source) \
                 VALUES (?1, ?2, 'r1', ?3, ?4, ?5, 1000, 1, 'rev1', ?1, ?1, ?6, ?6, ?2, ?2, ?6, ?6, \
                  1, 1, 2022, 200.0, 'flac', 'indexed', 'scan', 1, 'automatic')",
                rusqlite::params![
                    tid,
                    alb,
                    format!("/music/{tid}.flac"),
                    format!("{tid}.flac"),
                    format!("hash-{tid}"),
                    ar,
                ],
            )?;
            tx.execute(
                "INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
                 VALUES (?1, 0, ?2, 'main')",
                rusqlite::params![tid, ar],
            )?;
            tx.execute(
                "INSERT INTO library_sound_analyses \
                 (local_track_id, analysis_version, stat_revision, model, outcome, vector, tags, \
                  analysed_seconds, analysed_at, tags_indexed_version) \
                 VALUES (?1, 1, 'rev1', 'MSD_musicnn', 'analysed', ?2, ?3, 180.0, 1000, 1)",
                rusqlite::params![tid, vec_bytes(deg), &tags],
            )?;
        }
        for alb in ["al_body_a1", "al_body_a2"] {
            tx.execute(
                "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
                 VALUES (?1, ?2, 'added', 1000)",
                rusqlite::params![&ada_id, alb],
            )?;
        }
        tx.execute(
            "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
             VALUES (?1, 'al_body_b1', 'added', 1000)",
            [&bob_id],
        )?;
        Ok(())
    })
    .await
    .expect("seed sound hub body-id fixtures");

    // 1. POST /api/v3/sound/map/inspect (default omitted view and explicit view=mine).
    for payload in [
        json!({"album_ids": ["al_body_a1", "al_body_a2"]}),
        json!({"album_ids": ["al_body_a1", "al_body_a2"], "view": "mine"}),
    ] {
        let (status, body) = call(
            &app,
            &bob,
            "POST",
            "/api/v3/sound/map/inspect",
            Some(payload.clone()),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "B inspects A's albums under mine/default view: {body}"
        );
        assert_eq!(
            body["albums"],
            json!([]),
            "B must not inspect A's albums: {body}"
        );

        let (status, body) = call(
            &app,
            &ada,
            "POST",
            "/api/v3/sound/map/inspect",
            Some(payload),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "A inspects own albums: {body}");
        assert_eq!(body["albums"].as_array().map(Vec::len), Some(2), "{body}");
    }

    // 2. POST /api/v3/sound/map/tracks (default omitted view and explicit view=mine).
    for payload in [
        json!({"album_ids": ["al_body_a1", "al_body_a2"]}),
        json!({"album_ids": ["al_body_a1", "al_body_a2"], "view": "mine"}),
    ] {
        let (status, body) = call(
            &app,
            &bob,
            "POST",
            "/api/v3/sound/map/tracks",
            Some(payload.clone()),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "B fetches tracks for A's albums under mine/default view: {body}"
        );
        assert_eq!(
            body["tracks"],
            json!([]),
            "B must not fetch A's tracks: {body}"
        );

        let (status, body) = call(
            &app,
            &ada,
            "POST",
            "/api/v3/sound/map/tracks",
            Some(payload),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "A fetches own map tracks: {body}");
        assert_eq!(body["tracks"].as_array().map(Vec::len), Some(2), "{body}");
    }

    // 3. POST /api/v3/sound/journey (foreign and mixed endpoints -> 404; own journey excludes B's track).
    for payload in [
        json!({"from_track_id": "t_body_a1", "to_track_id": "t_body_a2", "steps": 3}),
        json!({"from_track_id": "t_body_a1", "to_track_id": "t_body_a2", "steps": 3, "view": "mine"}),
        json!({"from_track_id": "t_body_b1", "to_track_id": "t_body_a2", "steps": 3}),
        json!({"from_track_id": "t_body_b1", "to_track_id": "t_body_a2", "steps": 3, "view": "mine"}),
    ] {
        let (status, body) = call(&app, &bob, "POST", "/api/v3/sound/journey", Some(payload)).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "B journey with A's track must 404: {body}"
        );
    }
    let (status, body) = call(
        &app,
        &ada,
        "POST",
        "/api/v3/sound/journey",
        Some(json!({"from_track_id": "t_body_a1", "to_track_id": "t_body_a2", "steps": 3, "view": "mine"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "A runs own journey: {body}");
    let ada_steps = body["steps"].as_array().expect("steps");
    assert!(
        !ada_steps.iter().any(|s| s["track_id"] == "t_body_b1"),
        "A's journey must not include B's private track as interior step: {body}"
    );

    // 4. POST /api/v3/sound/dj/picks (non-vacuous caller isolation: foreign seeds or anchors
    //    under mine/default view refuse with 404; own seeds return only caller's tracks).
    for payload in [
        json!({"mode": "freeze", "current_track_id": "t_body_a1"}),
        json!({"mode": "freeze", "current_track_id": "t_body_a1", "view": "mine"}),
    ] {
        let (status, body) = call(
            &app,
            &bob,
            "POST",
            "/api/v3/sound/dj/picks",
            Some(payload.clone()),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "B calling dj/picks with A's track under mine/default view must 404: {body}"
        );

        let (status, body) =
            call(&app, &ada, "POST", "/api/v3/sound/dj/picks", Some(payload)).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "A calls dj/picks freeze under mine/default view: {body}"
        );
        let ada_picked: Vec<&str> = body["picks"]
            .as_array()
            .expect("picks")
            .iter()
            .filter_map(|p| p["track"]["track_id"].as_str())
            .collect();
        assert_eq!(
            ada_picked,
            vec!["t_body_a2"],
            "A must receive own track and never B's t_body_b1: {body}"
        );
    }

    for payload in [
        json!({"mode": "freeze", "current_track_id": "t_body_b1", "anchor_track_id": "t_body_a2"}),
        json!({"mode": "freeze", "current_track_id": "t_body_b1", "anchor_track_id": "t_body_a2", "view": "mine"}),
    ] {
        let (status, body) =
            call(&app, &bob, "POST", "/api/v3/sound/dj/picks", Some(payload)).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "B calling dj/picks with A's anchor under mine/default view must 404: {body}"
        );
    }
    app.stop().await;
}

/// House cards are readable by every signed-in user, while their KV state stays
/// strictly keyed by `(user_id, card_id, key)`: A's writes never show in B's
/// reads and B's writes/clears never touch A's.
#[tokio::test]
async fn house_card_state_stays_isolated_per_user() {
    let app = TestApp::start("auth-house-card-state").await;
    let admin = Who {
        id: String::new(),
        username: "admin".to_owned(),
        auth: app.login_admin().await,
    };
    let ada = user(&app, "ada").await;
    let bob = user(&app, "bob").await;

    let (status, created) = call(
        &app,
        &admin,
        "POST",
        "/api/v3/admin/custom-cards",
        Some(json!({
            "kind": "visual",
            "title": "House board note",
            "stock": "plain",
            "default_width": "half",
            "default_rows": 1,
            "definition": {
                "kind": "visual",
                "version": 1,
                "sources": [],
                "bands": [{
                    "id": "b1",
                    "ratio": "1",
                    "columns": [{"blocks": [{"id": "k1", "kind": "note", "text": "Shared"}]}]
                }]
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let card_id = created["id"].as_str().expect("house card id");
    let state_uri = format!("/api/v3/custom-cards/{card_id}/state");
    let key_uri = format!("{state_uri}/view");

    // Ada writes her own value for "view".
    let (status, body) = call(
        &app,
        &ada,
        "PUT",
        &key_uri,
        Some(json!({"value": "ada-compact"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Bob sees empty state on the same house card.
    let (status, bob_state) = call(&app, &bob, "GET", &state_uri, None).await;
    assert_eq!(status, StatusCode::OK, "{bob_state}");
    assert_eq!(bob_state["entries"], json!({}), "B sees A's house state");

    // Bob writes and then clears his own state for "view".
    let (status, body) = call(
        &app,
        &bob,
        "PUT",
        &key_uri,
        Some(json!({"value": "bob-expanded"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, bob_state) = call(&app, &bob, "GET", &state_uri, None).await;
    assert_eq!(status, StatusCode::OK, "{bob_state}");
    assert_eq!(bob_state["entries"]["view"], json!("bob-expanded"));

    let (status, body) = call(&app, &bob, "DELETE", &state_uri, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    // Ada's state is completely untouched.
    let (status, ada_state) = call(&app, &ada, "GET", &state_uri, None).await;
    assert_eq!(status, StatusCode::OK, "{ada_state}");
    assert_eq!(
        ada_state["entries"]["view"],
        json!("ada-compact"),
        "B's write/clear altered A's house card state: {ada_state}"
    );
    app.stop().await;
}

/// Opening another user's private playlist answers exactly the stub the
/// caller's list shows, admins included, and an unknown id stays 404.
#[tokio::test]
async fn a_private_playlist_opens_to_its_stub_and_nothing_more() {
    let app = TestApp::start("auth-playlist-locked").await;
    let admin = Who {
        id: String::new(),
        username: "admin".to_owned(),
        auth: app.login_admin().await,
    };
    let ada = user(&app, "ada").await;
    let bob = user(&app, "bob").await;
    let ids = seed(&app, Owned::Playlist, &ada, 0).await;
    let uri = fill("/api/v3/playlists/{playlist_id}", &ids);

    for who in [&bob, &admin] {
        let (status, body) = call(&app, who, "GET", &uri, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["error"]["code"], "PLAYLIST_PRIVATE");
        let (_, list) = call(&app, who, "GET", "/api/v3/playlists", None).await;
        let listed = list["playlists"]
            .as_array()
            .expect("playlists")
            .iter()
            .find(|row| row["id"] == ids["playlist_id"].as_str())
            .expect("the list shows the stub");
        assert_eq!(&body["error"]["details"], listed);
        assert_eq!(body["error"]["details"]["track_count"], 2);
        let text = body.to_string();
        assert!(
            !text.contains("Mine") && !text.contains("Someone"),
            "{text}"
        );

        let (status, _) = call(&app, who, "GET", "/api/v3/playlists/no-such-id", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    app.stop().await;
}

/// An ownerless playlist from v2, with one entry and a cover.
async fn seed_stray(app: &TestApp, id: &str, public: bool) {
    app.seed(format!(
        "INSERT INTO catalog_playlists (id, name, created_at, updated_at, is_public) \
             VALUES ('{id}', 'Stray {id}', 0, 0, {public}); \
             INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, \
             artist_name, album_name, source_type, created_at) \
             VALUES ('{id}-entry', '{id}', 0, 'T', 'A', 'B', 'local', 0); \
             INSERT INTO catalog_playlist_covers (playlist_id, content_type, image, updated_at) \
             VALUES ('{id}', 'image/png', x'00', 0);",
        public = i64::from(public),
    ))
    .await;
}

/// Rows left of a playlist: itself, its entries, its cover.
fn rows_of(app: &TestApp, id: &str) -> [i64; 3] {
    let db = app.db();
    let count = |sql: &str| -> i64 {
        db.query_row(sql, [id], |row| row.get(0))
            .expect("rows count")
    };
    [
        count("SELECT COUNT(*) FROM catalog_playlists WHERE id = ?1"),
        count("SELECT COUNT(*) FROM catalog_playlist_tracks WHERE playlist_id = ?1"),
        count("SELECT COUNT(*) FROM catalog_playlist_covers WHERE playlist_id = ?1"),
    ]
}

/// Who may delete an ownerless playlist: only an admin. Everyone else gets
/// what `require_owner` answers: 403 for a public one, 404 for a private one.
/// An admin may read a private one no better than before, or change either.
#[tokio::test]
async fn only_an_admin_deletes_an_ownerless_playlist() {
    let app = TestApp::start("auth-playlist-strays").await;
    let admin = Who {
        id: String::new(),
        username: "admin".to_owned(),
        auth: app.login_admin().await,
    };
    let ada = user(&app, "ada").await;
    let tia = trusted(&app, &admin, "tia").await;
    seed_stray(&app, "public", true).await;
    seed_stray(&app, "private", false).await;

    for who in [&ada, &tia] {
        for (id, want) in [("public", 403), ("private", 404)] {
            let uri = format!("/api/v3/playlists/{id}");
            let (status, body) = call(&app, who, "DELETE", &uri, None).await;
            assert_eq!(
                status.as_u16(),
                want,
                "{} deleting {id}: {body}",
                who.username
            );
            assert_eq!(rows_of(&app, id), [1, 1, 1], "{id} stays");
        }
        let (status, body) = call(&app, who, "GET", "/api/v3/playlists/private", None).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "not listed, not opened: {body}"
        );
        let (status, list) = call(&app, who, "GET", "/api/v3/playlists", None).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        let rows = list["playlists"].as_array().expect("playlists");
        assert_eq!(rows.len(), 1, "a private stray is not listed: {list}");
        assert_eq!(rows[0]["id"], "public");
        assert_eq!(rows[0]["can_delete"], false);
    }

    let (_, list) = call(&app, &admin, "GET", "/api/v3/playlists", None).await;
    let rows = list["playlists"].as_array().expect("playlists");
    let row = |id: &str| {
        rows.iter()
            .find(|row| row["id"] == id)
            .unwrap_or_else(|| panic!("{id} listed: {list}"))
    };
    assert_eq!(row("public")["can_delete"], true);
    assert_eq!(row("public")["name"], "Stray public");
    assert_eq!(row("private")["can_delete"], true);
    assert_eq!(row("private")["is_redacted"], true);
    assert!(row("private").get("name").is_none(), "{list}");

    let (status, detail) = call(&app, &admin, "GET", "/api/v3/playlists/public", None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["can_delete"], true);
    let (status, locked) = call(&app, &admin, "GET", "/api/v3/playlists/private", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{locked}");
    assert_eq!(&locked["error"]["details"], row("private"));
    let rename = || Some(json!({"name": "Mine now"}));
    let (status, _) = call(&app, &admin, "PUT", "/api/v3/playlists/public", rename()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(&app, &admin, "PUT", "/api/v3/playlists/private", rename()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    for id in ["public", "private"] {
        let uri = format!("/api/v3/playlists/{id}");
        let (status, body) = call(&app, &admin, "DELETE", &uri, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(rows_of(&app, id), [0, 0, 0], "{id} went with its rows");
    }
}

/// Deleting a user through the real admin route takes their playlists,
/// entries and covers, and leaves another user's alone.
#[tokio::test]
async fn deleting_a_user_deletes_their_playlists() {
    let app = TestApp::start("auth-playlist-cascade").await;
    let admin = Who {
        id: String::new(),
        username: "admin".to_owned(),
        auth: app.login_admin().await,
    };
    let ada = user(&app, "ada").await;
    let bob = user(&app, "bob").await;
    let adas = seed(&app, Owned::Playlist, &ada, 0).await["playlist_id"].clone();
    let bobs = seed(&app, Owned::Playlist, &bob, 1).await["playlist_id"].clone();
    assert_eq!(rows_of(&app, &adas), [1, 2, 1]);

    let uri = format!("/api/v3/admin/users/{}", ada.id);
    let (status, body) = call(&app, &admin, "DELETE", &uri, None).await;
    assert!(status.is_success(), "{status}: {body}");

    assert_eq!(rows_of(&app, &adas), [0, 0, 0]);
    assert_eq!(rows_of(&app, &bobs), [1, 2, 1]);
}
