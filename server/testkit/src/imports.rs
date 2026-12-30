//! In-repo mock Lidarr and Spotify servers.
//!
//! These axum apps are the executable record of the live-verified quirks
//! the imports code ports: the Lidarr mock pins the `/api/v1` + `X-Api-Key`
//! contract (key in query is ignored, wrong key 401s) and the tolerant
//! decode shape (extra fields, `mbId` present-but-ignored); the Spotify
//! mock pins the `/me/playlists` current shape (`items: {total}`, `tracks`
//! null, `collaborative`), the `/items` tracks endpoint (the legacy `/tracks`
//! path 403s, as it does for dev-mode apps after the March 2026 migration),
//! and the `track`/`item` entry alias. No test touches a live Lidarr or Spotify.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};
use tokio::sync::{Notify, oneshot};

use crate::scripted::ScriptedStatuses;
use crate::usenet::ServerGuard;

/// API key the Lidarr mock accepts.
pub const LIDARR_KEY: &str = "lidarr-test-key";
/// Version the Lidarr mock reports.
pub const LIDARR_VERSION: &str = "3.1.3.4968";
/// Bearer token the Spotify mock accepts.
pub const SPOTIFY_TOKEN: &str = "spotify-test-token";
/// Refresh token the Spotify mock accepts.
pub const SPOTIFY_REFRESH: &str = "spotify-refresh-token";
/// Spotify user id the mock owns.
pub const SPOTIFY_USER_ID: &str = "spotify-user-1";
/// A playlist whose one track arrives without its `id`, a changed answer.
pub const SPOTIFY_PLAYLIST_NO_TRACK_ID: &str = "sp-playlist-noid";
/// A collaborative playlist the user follows but has not joined: Spotify
/// refuses its details and its songs (403).
pub const SPOTIFY_PLAYLIST_NOT_JOINED: &str = "sp-not-joined";
/// MBIDs the Lidarr mock serves.
pub const LIDARR_MBID_ALL: &str = "11111111-1111-1111-1111-111111111111";
/// Second mock MBID (monitor `none`).
pub const LIDARR_MBID_NONE: &str = "22222222-2222-2222-2222-222222222222";
/// Unmonitored mock MBID (never imported).
pub const LIDARR_MBID_UNMONITORED: &str = "33333333-3333-3333-3333-333333333333";

/// Loopback mock server handle. Dropping it stops the server.
pub struct MockServer {
    /// Base URL (scheme + host + port, no trailing slash).
    pub base_url: String,
    _guard: ServerGuard,
}

/// Serve `app` on a loopback port.
async fn serve(app: axum::Router) -> Result<MockServer, std::io::Error> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr: SocketAddr = listener.local_addr()?;
    let guard = ServerGuard::new(tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap_or(());
    }));
    Ok(MockServer {
        base_url: format!("http://{addr}"),
        _guard: guard,
    })
}

/// Recorded upstream calls for test assertions.
#[derive(Debug, Clone, Default)]
pub struct RecordedCalls {
    /// Paths the Lidarr mock served (management paths would show here).
    pub lidarr_paths: Vec<String>,
    /// `X-Api-Key` values the Lidarr mock saw.
    pub lidarr_keys: Vec<String>,
    /// Token-endpoint grant types the accounts mock saw.
    pub spotify_grants: Vec<String>,
    /// API paths the Spotify mock served.
    pub spotify_paths: Vec<String>,
}

/// The redirect URI the mock Spotify app lists by default: the v3 callback
/// as the test routers derive it (host `app.test`, no origin, no base
/// path).
pub const SPOTIFY_REGISTERED_REDIRECT: &str =
    "http://app.test/api/v3/acquire/spotify/auth/callback";

/// The scopes the mock's token answers name: every scope the app asks for.
pub const SPOTIFY_SCOPES: &str = "playlist-read-private playlist-read-collaborative \
     user-read-private user-library-read user-follow-read";

/// Liked Songs the mock lists until a test sets its own: more than one
/// page of 50.
pub const SPOTIFY_LIKED_DEFAULT: usize = 52;

/// What a test sets on the mock's Spotify library: Liked Songs, newest
/// first, and playlists whose version and songs it changes as it goes.
#[derive(Debug, Default)]
struct MockLibrary {
    liked: Option<Vec<Value>>,
    playlists: HashMap<String, (String, Vec<Value>)>,
    saved_albums: Vec<Value>,
    tracks: HashMap<String, Value>,
    followed: Vec<Value>,
}

/// One Spotify track in the shape the Web API sends, on an album of its
/// own artist.
pub fn spotify_track(id: &str, name: &str, artist: &str, album: (&str, &str), isrc: &str) -> Value {
    json!({
        "id": id, "type": "track", "name": name,
        "artists": [{"name": artist}],
        "album": {
            "id": album.0, "name": album.1, "images": [],
            "artists": [{"name": artist}], "album_type": "album", "total_tracks": 10,
        },
        "external_ids": {"isrc": isrc},
        "track_number": 1, "disc_number": 1, "duration_ms": 200_000,
    })
}

type ItemsGate = (Arc<Notify>, oneshot::Receiver<()>);

/// Cloneable recorder handle shared by a mock app and its test.
#[derive(Debug, Clone, Default)]
pub struct MockRecorder {
    inner: Arc<Mutex<RecordedCalls>>,
    limit_playlists: Arc<std::sync::atomic::AtomicBool>,
    limit_playlist_items: Arc<Mutex<(usize, u64)>>,
    playlist_items_gates: Arc<Mutex<HashMap<String, ItemsGate>>>,
    refuse_refresh: Arc<Mutex<Option<(u16, &'static str)>>>,
    library: Arc<Mutex<MockLibrary>>,
    lidarr_statuses: ScriptedStatuses,
    registered_redirect: Arc<Mutex<Option<String>>>,
}

impl MockRecorder {
    /// Statuses the Lidarr mock answers its next requests with, ahead of
    /// its routes, and the requests it saw.
    pub fn lidarr_statuses(&self) -> &ScriptedStatuses {
        &self.lidarr_statuses
    }

    /// Answer every refresh with `status` and the OAuth error `error`:
    /// 400 `invalid_grant` is how Spotify answers a refresh token it no
    /// longer honours, `invalid_client` a wrong app id or secret (with 401
    /// where the server follows RFC 6749 for a client that failed Basic
    /// authentication).
    pub fn refuse_refresh(&self, status: u16, error: &'static str) {
        if let Ok(mut refusal) = self.refuse_refresh.lock() {
            *refusal = Some((status, error));
        }
    }

    fn refresh_refusal(&self) -> Option<(u16, &'static str)> {
        self.refuse_refresh.lock().ok().and_then(|refusal| *refusal)
    }

    /// List `tracks` as the Liked Songs, newest first.
    pub fn set_liked(&self, tracks: Vec<Value>) {
        if let Ok(mut library) = self.library.lock() {
            library.liked = Some(tracks);
        }
    }

    /// List saved albums, each `(id, title, artist, tracks)` with its
    /// tracks as [`spotify_track`] makes them, in order. The album lists
    /// its tracks without ISRCs, as Spotify does; `/tracks/{id}` answers
    /// each in full.
    pub fn set_saved_albums(&self, albums: Vec<(&str, &str, &str, Vec<Value>)>) {
        if let Ok(mut library) = self.library.lock() {
            library.saved_albums = albums
                .into_iter()
                .map(|(id, title, artist, tracks)| {
                    let listed: Vec<Value> = tracks
                        .iter()
                        .map(|track| json!({"id": track["id"], "name": track["name"]}))
                        .collect();
                    for track in tracks {
                        if let Some(track_id) = track["id"].as_str() {
                            library.tracks.insert(track_id.to_owned(), track.clone());
                        }
                    }
                    json!({
                        "added_at": "2026-12-18T10:00:00Z",
                        "album": {
                            "id": id, "name": title, "album_type": "album",
                            "artists": [{"name": artist}], "total_tracks": listed.len(),
                            "tracks": {"items": listed},
                        },
                    })
                })
                .collect();
        }
    }

    /// List the followed artists, each `(id, name)`, in order.
    pub fn set_followed(&self, artists: &[(&str, &str)]) {
        if let Ok(mut library) = self.library.lock() {
            library.followed = artists
                .iter()
                .map(|(id, name)| json!({"id": id, "name": name, "type": "artist"}))
                .collect();
        }
    }

    fn followed(&self) -> Vec<Value> {
        self.library
            .lock()
            .map(|library| library.followed.clone())
            .unwrap_or_default()
    }

    /// Serve playlist `id` at version `snapshot` with `tracks`, in order.
    pub fn set_playlist(&self, id: &str, snapshot: &str, tracks: Vec<Value>) {
        if let Ok(mut library) = self.library.lock() {
            library
                .playlists
                .insert(id.to_owned(), (snapshot.to_owned(), tracks));
        }
    }

    fn liked(&self) -> Vec<Value> {
        self.library
            .lock()
            .ok()
            .and_then(|library| library.liked.clone())
            .unwrap_or_else(|| {
                (0..SPOTIFY_LIKED_DEFAULT)
                    .map(|n| {
                        spotify_track(
                            &format!("sp-liked-{n}"),
                            &format!("Liked {n}"),
                            "Aurora Current",
                            ("sp-album-liked", "Liked Album"),
                            &format!("QZLIK26{n:05}"),
                        )
                    })
                    .collect()
            })
    }

    fn saved_albums(&self) -> Vec<Value> {
        self.library
            .lock()
            .map(|library| library.saved_albums.clone())
            .unwrap_or_default()
    }

    fn track(&self, id: &str) -> Option<Value> {
        self.library
            .lock()
            .ok()
            .and_then(|library| library.tracks.get(id).cloned())
    }

    fn playlist(&self, id: &str) -> Option<(String, Vec<Value>)> {
        self.library
            .lock()
            .ok()
            .and_then(|library| library.playlists.get(id).cloned())
    }

    /// Answer `/me/playlists` with a 429 asking for seven seconds from now on.
    pub fn limit_playlists(&self) {
        self.limit_playlists
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Answer `/playlists/{id}/items` with a 429 asking for `retry_after`
    /// seconds, `times` times, then answer as usual.
    pub fn limit_playlist_items(&self, times: usize, retry_after: u64) {
        if let Ok(mut limit) = self.limit_playlist_items.lock() {
            *limit = (times, retry_after);
        }
    }

    /// One turn of the item limit: the wait to answer with, then spent.
    fn item_limit(&self) -> Option<u64> {
        let mut limit = self.limit_playlist_items.lock().ok()?;
        if limit.0 == 0 {
            return None;
        }
        limit.0 -= 1;
        Some(limit.1)
    }

    /// Park the next `/playlists/{id}/items` call: `entered` is notified once
    /// the handler is reached and it waits on `release` before answering.
    /// Dropping `release` (including on panic) unparks the handler cleanly.
    /// One-shot per registration.
    pub fn gate_playlist_items(&self, id: &str) -> (Arc<Notify>, oneshot::Sender<()>) {
        let entered = Arc::new(Notify::new());
        let (release_tx, release_rx) = oneshot::channel();
        if let Ok(mut gates) = self.playlist_items_gates.lock() {
            gates.insert(id.to_owned(), (Arc::clone(&entered), release_rx));
        }
        (entered, release_tx)
    }

    fn take_playlist_items_gate(&self, id: &str) -> Option<ItemsGate> {
        self.playlist_items_gates
            .lock()
            .ok()
            .and_then(|mut gates| gates.remove(id))
    }

    /// Override the redirect URI the mock Spotify app lists for this test.
    pub fn set_registered_redirect_uri(&self, uri: &str) {
        if let Ok(mut slot) = self.registered_redirect.lock() {
            *slot = Some(uri.to_owned());
        }
    }

    /// The redirect URI the mock app lists.
    pub fn registered_redirect_uri(&self) -> String {
        self.registered_redirect
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
            .unwrap_or_else(|| SPOTIFY_REGISTERED_REDIRECT.to_owned())
    }

    /// Snapshot the calls recorded so far.
    pub fn snapshot(&self) -> RecordedCalls {
        self.inner
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn record(&self, visit: impl FnOnce(&mut RecordedCalls)) {
        if let Ok(mut guard) = self.inner.lock() {
            visit(&mut guard);
        }
    }
}

/// Shared mock state.
#[derive(Debug, Clone)]
struct MockState {
    recorder: MockRecorder,
}

/// Serve the mock Lidarr. Serves exactly the two sanctioned GETs; every
/// other path 404s, so a stray management call fails its test loudly.
pub async fn serve_lidarr() -> Result<(MockServer, MockRecorder), std::io::Error> {
    serve_lidarr_with(&[]).await
}

/// Serve the mock Lidarr with extra artists appended to the catalog.
pub async fn serve_lidarr_with(
    extra: &[Value],
) -> Result<(MockServer, MockRecorder), std::io::Error> {
    let recorder = MockRecorder::default();
    let mut artists = vec![
        json!({
            "foreignArtistId": LIDARR_MBID_ALL,
            "artistName": "Aurora Current",
            "monitored": true,
            "monitorNewItems": "all",
            "status": "continuing",
            "mbId": "not-a-mbid",
            "statistics": {"trackFileCount": 12},
        }),
        json!({
            "foreignArtistId": LIDARR_MBID_NONE,
            "artistName": "Boreal Static",
            "monitored": true,
            "monitorNewItems": "none",
            "status": "ended",
        }),
        json!({
            "foreignArtistId": LIDARR_MBID_UNMONITORED,
            "artistName": "Glass Tides",
            "monitored": false,
            "monitorNewItems": "all",
            "status": "continuing",
        }),
        json!({
            "foreignArtistId": "not-a-mbid",
            "artistName": "Broken Join Key",
            "monitored": true,
            "monitorNewItems": "all",
            "status": "continuing",
        }),
    ];
    artists.extend(extra.iter().cloned());
    let state = LidarrState {
        recorder: recorder.clone(),
        artists,
    };
    let app = axum::Router::new()
        .route("/api/v1/system/status", get(lidarr_status))
        .route("/api/v1/artist", get(lidarr_artists))
        .fallback(lidarr_fallback)
        .with_state(state);
    let app = recorder.lidarr_statuses().layer(app);
    Ok((serve(app).await?, recorder))
}

/// Lidarr mock state.
#[derive(Debug, Clone)]
struct LidarrState {
    recorder: MockRecorder,
    artists: Vec<Value>,
}

fn lidarr_authed(headers: &HeaderMap) -> bool {
    headers
        .get("X-Api-Key")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|key| key == LIDARR_KEY)
}

async fn lidarr_status(State(state): State<LidarrState>, headers: HeaderMap) -> Response {
    state.recorder.record(|calls| {
        calls.lidarr_paths.push("/api/v1/system/status".to_owned());
        calls.lidarr_keys.push(
            headers
                .get("X-Api-Key")
                .and_then(|value| value.to_str().ok())
                .unwrap_or("")
                .to_owned(),
        );
    });
    if !lidarr_authed(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({"appName": "Lidarr", "version": LIDARR_VERSION})).into_response()
}

async fn lidarr_artists(State(state): State<LidarrState>, headers: HeaderMap) -> Response {
    state.recorder.record(|calls| {
        calls.lidarr_paths.push("/api/v1/artist".to_owned());
        calls.lidarr_keys.push(
            headers
                .get("X-Api-Key")
                .and_then(|value| value.to_str().ok())
                .unwrap_or("")
                .to_owned(),
        );
    });
    if !lidarr_authed(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(state.artists.clone()).into_response()
}

async fn lidarr_fallback(
    State(state): State<LidarrState>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> Response {
    let path = uri.path().to_owned();
    state.recorder.record(|calls| {
        calls.lidarr_paths.push(path.clone());
        calls.lidarr_keys.push(
            headers
                .get("X-Api-Key")
                .and_then(|value| value.to_str().ok())
                .unwrap_or("")
                .to_owned(),
        );
    });
    StatusCode::NOT_FOUND.into_response()
}

/// Serve the mock Spotify pair. Returns `(api, accounts, covers, recorder)`
/// base URLs: the API mock, the accounts (token) mock, and the cover host
/// the playlist images point at.
pub async fn serve_spotify()
-> Result<(MockServer, MockServer, MockServer, MockRecorder), std::io::Error> {
    let recorder = MockRecorder::default();
    let covers = serve(cover_app()).await?;
    let state = SpotifyState {
        recorder: recorder.clone(),
        cover_base: covers.base_url.clone(),
    };
    let api = axum::Router::new()
        .route("/me", get(spotify_me))
        .route("/me/playlists", get(spotify_playlists))
        .route("/me/tracks", get(spotify_saved_tracks))
        .route("/me/albums", get(spotify_saved_albums))
        .route("/me/following", get(spotify_following))
        .route("/tracks/{id}", get(spotify_track_by_id))
        .route("/playlists/{id}", get(spotify_playlist))
        .route("/playlists/{id}/items", get(spotify_items))
        .route("/playlists/{id}/tracks", get(spotify_tracks_tombstone))
        .with_state(state);
    let accounts = axum::Router::new()
        .route("/api/token", axum::routing::post(spotify_token))
        .with_state(MockState {
            recorder: recorder.clone(),
        });
    Ok((serve(api).await?, serve(accounts).await?, covers, recorder))
}

/// Spotify API mock state.
#[derive(Debug, Clone)]
struct SpotifyState {
    recorder: MockRecorder,
    cover_base: String,
}

fn spotify_authed(headers: &HeaderMap) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == format!("Bearer {SPOTIFY_TOKEN}"))
}

async fn spotify_me(State(state): State<SpotifyState>, headers: HeaderMap) -> Response {
    state
        .recorder
        .record(|calls| calls.spotify_paths.push("/me".to_owned()));
    if !spotify_authed(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({"id": SPOTIFY_USER_ID, "display_name": "Mock Listener"})).into_response()
}

async fn spotify_playlists(
    State(state): State<SpotifyState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    state
        .recorder
        .record(|calls| calls.spotify_paths.push("/me/playlists".to_owned()));
    if state
        .recorder
        .limit_playlists
        .load(std::sync::atomic::Ordering::SeqCst)
    {
        return (StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, "7")]).into_response();
    }
    if !spotify_authed(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    // Current simplified-playlist shape: the count under `items` as a dict,
    // `tracks` null, `collaborative` on every entry. The list runs past one
    // page (the client asks for 50 at a time): sp-playlist-2 is its fiftieth
    // entry and comes again first on the second page, as Spotify can when the
    // list moves between requests. Followed playlists of other owners fill the
    // first page, and only the collaborative one is kept. One of them has an
    // owner whose fields are all null, as a playlist whose owner is gone can.
    let mut all = vec![
        json!({
            "id": "sp-playlist-1",
            "name": "Neon Nights",
            "description": "Synthwave staples",
            "images": [
                {"url": format!("{}/covers/neon-small.jpg", state.cover_base), "width": 60},
                {"url": format!("{}/covers/neon.jpg", state.cover_base), "width": 640},
            ],
            "owner": {"id": SPOTIFY_USER_ID, "display_name": "Mock Listener"},
            "collaborative": false,
            "items": {"href": "https://api.spotify.com/v1/x", "total": 2},
            "tracks": null,
        }),
        json!({
            "id": "sp-joined",
            "name": "Joined Mix",
            "description": "",
            "images": [],
            "owner": {"id": "another-user", "display_name": "Stranger"},
            "collaborative": true,
            "items": {"href": "https://api.spotify.com/v1/j", "total": 4},
            "tracks": null,
        }),
        json!({
            "id": "sp-foreign",
            "name": "Someone Else's",
            "description": "",
            "images": [],
            "owner": {"id": null, "display_name": null},
            "collaborative": false,
            "items": {"href": "https://api.spotify.com/v1/z", "total": 9},
            "tracks": null,
        }),
    ];
    all.extend((0..46).map(|n| {
        json!({
            "id": format!("sp-followed-{n}"),
            "name": format!("Followed {n}"),
            "description": "",
            "images": [],
            "owner": {"id": "another-user", "display_name": "Stranger"},
            "collaborative": false,
            "items": {"href": "https://api.spotify.com/v1/f", "total": 1},
            "tracks": null,
        })
    }));
    let page_boundary = json!({
        "id": "sp-playlist-2",
        "name": "Paper Satellites",
        "description": "",
        "images": [],
        "owner": {"id": SPOTIFY_USER_ID, "display_name": "Mock Listener"},
        "collaborative": false,
        "tracks": {"href": "https://api.spotify.com/v1/y", "total": 0},
    });
    all.push(page_boundary.clone());
    all.push(page_boundary);
    let offset: usize = params
        .get("offset")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let limit: usize = params
        .get("limit")
        .and_then(|value| value.parse().ok())
        .unwrap_or(50);
    let total = all.len();
    let items: Vec<Value> = all.into_iter().skip(offset).take(limit).collect();
    Json(json!({"items": items, "total": total, "limit": limit, "offset": offset})).into_response()
}

async fn spotify_saved_tracks(
    State(state): State<SpotifyState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    state
        .recorder
        .record(|calls| calls.spotify_paths.push("/me/tracks".to_owned()));
    if !spotify_authed(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let offset: usize = params
        .get("offset")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let limit: usize = params
        .get("limit")
        .and_then(|value| value.parse().ok())
        .unwrap_or(20);
    let all = state.recorder.liked();
    let total = all.len();
    let items: Vec<Value> = all
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|track| json!({"added_at": "2026-11-20T10:00:00Z", "track": track}))
        .collect();
    let next = (offset + limit < total).then(|| {
        format!(
            "https://api.spotify.com/v1/me/tracks?offset={}&limit={limit}",
            offset + limit
        )
    });
    Json(json!({"items": items, "next": next, "total": total, "limit": limit, "offset": offset}))
        .into_response()
}

async fn spotify_saved_albums(
    State(state): State<SpotifyState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    state
        .recorder
        .record(|calls| calls.spotify_paths.push("/me/albums".to_owned()));
    if !spotify_authed(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let offset: usize = params
        .get("offset")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let limit: usize = params
        .get("limit")
        .and_then(|value| value.parse().ok())
        .unwrap_or(20);
    let all = state.recorder.saved_albums();
    let total = all.len();
    let items: Vec<Value> = all.into_iter().skip(offset).take(limit).collect();
    let next = (offset + limit < total).then(|| {
        format!(
            "https://api.spotify.com/v1/me/albums?offset={}&limit={limit}",
            offset + limit
        )
    });
    Json(json!({"items": items, "next": next, "total": total, "limit": limit, "offset": offset}))
        .into_response()
}

async fn spotify_following(
    State(state): State<SpotifyState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    state
        .recorder
        .record(|calls| calls.spotify_paths.push("/me/following".to_owned()));
    if !spotify_authed(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if params.get("type").map(String::as_str) != Some("artist") {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let limit: usize = params
        .get("limit")
        .and_then(|value| value.parse().ok())
        .unwrap_or(20);
    let all = state.recorder.followed();
    let total = all.len();
    let start = params.get("after").map_or(0, |after| {
        all.iter()
            .position(|artist| artist["id"] == after.as_str())
            .map_or(total, |at| at + 1)
    });
    let items: Vec<Value> = all.into_iter().skip(start).take(limit).collect();
    let more = start + items.len() < total;
    let after = items.last().map(|artist| artist["id"].clone());
    let next = more.then(|| {
        format!(
            "https://api.spotify.com/v1/me/following?type=artist&after={}&limit={limit}",
            after.as_ref().and_then(Value::as_str).unwrap_or_default()
        )
    });
    Json(json!({"artists": {
        "items": items, "next": next, "total": total, "limit": limit,
        "cursors": {"after": if more { after } else { None }},
    }}))
    .into_response()
}

async fn spotify_track_by_id(
    State(state): State<SpotifyState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    state
        .recorder
        .record(|calls| calls.spotify_paths.push(format!("/tracks/{id}")));
    if !spotify_authed(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match state.recorder.track(&id) {
        Some(track) => Json(track).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn spotify_playlist(
    State(state): State<SpotifyState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    state
        .recorder
        .record(|calls| calls.spotify_paths.push(format!("/playlists/{id}")));
    if !spotify_authed(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if id == SPOTIFY_PLAYLIST_NOT_JOINED {
        return StatusCode::FORBIDDEN.into_response();
    }
    // The `fields` filter answers only the version, with no id.
    if params
        .get("fields")
        .is_some_and(|fields| fields == "snapshot_id")
    {
        return match state.recorder.playlist(&id) {
            // An empty version stands for one Spotify left out.
            Some((snapshot, _)) if snapshot.is_empty() => Json(json!({})).into_response(),
            Some((snapshot, _)) => Json(json!({"snapshot_id": snapshot})).into_response(),
            None if id == "sp-playlist-1" => Json(json!({"snapshot_id": "snap-1"})).into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        };
    }
    if state.recorder.playlist(&id).is_some() {
        return Json(json!({"id": id, "name": "Synced", "images": []})).into_response();
    }
    if id != "sp-playlist-1" && id != SPOTIFY_PLAYLIST_NO_TRACK_ID {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(json!({
        "id": id,
        "name": "Neon Nights",
        "images": [
            {"url": format!("{}/covers/neon-small.jpg", state.cover_base), "width": 60},
            {"url": format!("{}/covers/neon.jpg", state.cover_base), "width": 640},
        ],
        "tracks": {"total": 2},
    }))
    .into_response()
}

async fn spotify_items(
    State(state): State<SpotifyState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    state
        .recorder
        .record(|calls| calls.spotify_paths.push(format!("/playlists/{id}/items")));
    if !spotify_authed(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if let Some(retry_after) = state.recorder.item_limit() {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, retry_after.to_string())],
        )
            .into_response();
    }
    if id == SPOTIFY_PLAYLIST_NOT_JOINED {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some((entered, release)) = state.recorder.take_playlist_items_gate(&id) {
        entered.notify_one();
        let _ = release.await;
    }
    if let Some((_, tracks)) = state.recorder.playlist(&id) {
        let items: Vec<Value> = tracks
            .into_iter()
            .map(|track| json!({"item": track}))
            .collect();
        return Json(json!({"items": items, "next": null})).into_response();
    }
    if id == SPOTIFY_PLAYLIST_NO_TRACK_ID {
        return Json(json!({
            "items": [{"track": {
                "type": "track", "name": "Nameless",
                "artists": [{"name": "Aurora Current"}],
                "album": {"id": "sp-album-1", "name": "Neon Meridian", "images": []},
            }}],
            "next": null,
        }))
        .into_response();
    }
    if id != "sp-playlist-1" {
        return StatusCode::NOT_FOUND.into_response();
    }
    // One entry under the legacy `track` alias, one under the new `item`
    // key, plus an `is_local` row the client must skip.
    Json(json!({
        "items": [
            {"track": {
                "id": "sp-track-1", "type": "track", "name": "Midnight Drive",
                "artists": [{"name": "Aurora Current"}],
                "album": {
                    "id": "sp-album-1", "name": "Neon Meridian", "images": [],
                    "artists": [{"name": "Aurora Current"}],
                    "album_type": "album", "total_tracks": 10,
                },
                "external_ids": {"isrc": "USRC17607839"},
                "track_number": 1, "disc_number": 1, "duration_ms": 183000,
            }},
            {"item": {
                "id": "sp-track-2", "type": "track", "name": "Glass Tides",
                "artists": [{"name": "Boreal Static"}],
                "album": {"id": "sp-album-2", "name": "Glass Tides", "images": []},
                "external_ids": {"isrc": "USRC17607840"},
                "track_number": 2, "disc_number": 1, "duration_ms": 201000,
            }},
            {"is_local": true, "track": {
                "id": "sp-local", "type": "track", "name": "Local File",
                "artists": [{"name": "Nobody"}],
                "album": {"id": "sp-album-3", "name": "Local", "images": []},
            }},
        ],
        "next": null,
    }))
    .into_response()
}

/// The deprecated `/tracks` path: 403, as live Spotify answers dev-mode
/// apps after the March 2026 migration. Pins the `/items` choice.
async fn spotify_tracks_tombstone(State(state): State<SpotifyState>) -> Response {
    state
        .recorder
        .record(|calls| calls.spotify_paths.push("LEGACY_TRACKS_PATH".to_owned()));
    StatusCode::FORBIDDEN.into_response()
}

async fn spotify_token(
    State(state): State<MockState>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let params: HashMap<String, String> = serde_urlencoded_parse(&body).into_iter().collect();
    let grant = params.get("grant_type").cloned().unwrap_or_default();
    state
        .recorder
        .record(|calls| calls.spotify_grants.push(grant.clone()));
    // Basic auth required, any test client id accepted.
    let authed = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("Basic "));
    if !authed {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match grant.as_str() {
        "authorization_code"
            if params.get("code").is_some_and(|code| code == "good-code")
                && params
                    .get("redirect_uri")
                    .is_some_and(|uri| *uri == state.recorder.registered_redirect_uri()) =>
        {
            Json(json!({
                "access_token": SPOTIFY_TOKEN,
                "refresh_token": SPOTIFY_REFRESH,
                "expires_in": 3600,
                "scope": SPOTIFY_SCOPES,
            }))
            .into_response()
        }
        "refresh_token" if state.recorder.refresh_refusal().is_some() => {
            let (status, error) = state.recorder.refresh_refusal().unwrap_or_default();
            (
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST),
                Json(json!({"error": error, "error_description": "Refused by the mock"})),
            )
                .into_response()
        }
        "refresh_token"
            if params
                .get("refresh_token")
                .is_some_and(|token| token == SPOTIFY_REFRESH) =>
        {
            Json(json!({
                "access_token": SPOTIFY_TOKEN,
                "expires_in": 3600,
                "scope": SPOTIFY_SCOPES,
            }))
            .into_response()
        }
        _ => StatusCode::BAD_REQUEST.into_response(),
    }
}

/// Minimal form decoder (no new dependency).
fn serde_urlencoded_parse(body: &str) -> Vec<(String, String)> {
    body.split('&')
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            Some((percent_decode(key), percent_decode(value)))
        })
        .collect()
}

fn percent_decode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut bytes = value.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let hi = bytes.next().unwrap_or(b'0');
            let lo = bytes.next().unwrap_or(b'0');
            let hex = |digit: u8| match digit {
                b'0'..=b'9' => digit - b'0',
                b'a'..=b'f' => digit - b'a' + 10,
                b'A'..=b'F' => digit - b'A' + 10,
                _ => 0,
            };
            out.push((hex(hi) * 16 + hex(lo)) as char);
        } else if byte == b'+' {
            out.push(' ');
        } else {
            out.push(byte as char);
        }
    }
    out
}

/// Cover host: one real image, one redirect (must be refused), one
/// non-image (must be refused).
fn cover_app() -> axum::Router {
    axum::Router::new()
        .route("/covers/neon.jpg", get(cover_image))
        .route("/covers/neon-small.jpg", get(cover_image))
        .route("/covers/redirect.jpg", get(cover_redirect))
        .route("/covers/not-an-image.jpg", get(cover_text))
}

async fn cover_image() -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "image/jpeg"),
            (header::CONTENT_LENGTH, "16"),
        ],
        Body::from(vec![
            0xFF, 0xD8, 0xFF, 0xE0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11,
        ]),
    )
        .into_response()
}

async fn cover_redirect() -> Response {
    (StatusCode::FOUND, [(header::LOCATION, "/covers/neon.jpg")]).into_response()
}

async fn cover_text() -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html")],
        "nope",
    )
        .into_response()
}
