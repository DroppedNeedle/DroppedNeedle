//! Remote media servers (Jellyfin, Navidrome, Plex) through the real
//! adapters and routes against the in-repo loopback mocks: paging wire
//! shapes, auth mapping, folder and section scoping that fails closed,
//! sealed credentials that never echo, and the per-source feature matrix.

use droppedneedle_media::remotes;
use droppedneedle_media::remotes::connections::AccountMode;

use crate::common::auth::{test_principal, with_test_principal};

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use droppedneedle_auth::users::roles::{Role, SessionKind};
use droppedneedle_catalog::collections::remote_import::PlaylistImportSink;
use droppedneedle_kernel::platform::Platform;
use droppedneedle_kernel::runtime_config::Secret;
use droppedneedle_kernel::runtime_config::secret_sections::{
    JellyfinConnection, NavidromeConnection, PlexConnection,
};
use droppedneedle_providers::RequestPriority;
use droppedneedle_testkit::remotes::{
    JELLYFIN_KEY, MATCH_MBID, MockAlbum, MockOptions, NAVIDROME_USER, PLEX_TOKEN, serve_jellyfin,
    serve_navidrome, serve_navidrome_with, serve_plex, serve_plex_with,
};
use remotes::connections::{ConnectionResolver, ResolveError, UserLink};
use remotes::folders::{FolderMode, FolderPreference, SqliteFolderStore, resolve_scope};
use remotes::handlers::{self as remotes_handlers, RemotesDeps};
use remotes::jellyfin::JellyfinAdapter;
use remotes::models::SourceName;
use remotes::navidrome::NavidromeAdapter;
use remotes::plex::PlexAdapter;
use remotes::service::RemotesService;
use remotes::source::{AdapterError, AlbumBrowse, ArtistBrowse, RemoteHandle, TrackBrowse};
use remotes::warmup::{MbidIndex, Warmups};
use serde_json::Value;
use tower::ServiceExt as _;

fn http_client() -> reqwest::Client {
    reqwest::Client::new()
}

/// The signed-in caller of the route tests.
const USER_ID: &str = "user-ada";

/// The remotes stores the app builds, on a scratch copy of the migrated
/// database holding the signed-in user's row. Admin servers are saved
/// settings sections, read live as in the app.
struct Rig {
    platform: Platform,
    _runtime: droppedneedle_kernel::db::DbRuntime,
    index: MbidIndex,
    _dir: crate::common::ScratchDir,
}

impl Rig {
    async fn open(tag: &str) -> Self {
        let dir = crate::common::ScratchDir::new(tag);
        let runtime = crate::common::scratch_runtime(&dir.join("app.db")).await;
        runtime
            .db()
            .write(droppedneedle_kernel::db::Lane::Foreground, "seed", |tx| {
                tx.execute(
                    "INSERT INTO auth_users (id, username, display_name, role, created_at) \
                     VALUES (?1, 'ada', 'Ada', 'user', 0)",
                    [USER_ID],
                )?;
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            })
            .await
            .expect("user seeds");
        let platform = crate::common::TestPlatform::on(runtime.db(), &dir)
            .build()
            .await;
        Self {
            platform,
            _runtime: runtime,
            index: MbidIndex::default(),
            _dir: dir,
        }
    }

    /// Save the admin's Jellyfin server with its API key and user.
    async fn jellyfin(&self, base_url: &str, api_key: &str, user_id: &str) {
        self.platform
            .settings
            .save_secret(JellyfinConnection {
                jellyfin_url: base_url.to_owned(),
                api_key: Secret::new(api_key),
                user_id: user_id.to_owned(),
                enabled: true,
                ..JellyfinConnection::default()
            })
            .await
            .expect("jellyfin saves");
    }

    /// Save the admin's Navidrome server; an empty username shares no
    /// account.
    async fn navidrome(&self, base_url: &str, username: &str, password: &str) {
        self.platform
            .settings
            .save_secret(NavidromeConnection {
                navidrome_url: base_url.to_owned(),
                username: username.to_owned(),
                password: Secret::new(password),
                enabled: true,
                ..NavidromeConnection::default()
            })
            .await
            .expect("navidrome saves");
    }

    /// Save the admin's Plex server; an empty token shares no account.
    async fn plex(&self, base_url: &str, token: &str) {
        self.platform
            .settings
            .save_secret(PlexConnection {
                plex_url: base_url.to_owned(),
                plex_token: Secret::new(token),
                enabled: true,
                ..PlexConnection::default()
            })
            .await
            .expect("plex saves");
    }

    fn resolver(&self) -> ConnectionResolver {
        crate::common::bundles::remotes_resolver(&self.platform)
    }

    /// One warmup pass for `source`, filling the index the routes read.
    async fn warm(&self, source: SourceName) {
        Warmups::new(http_client(), Arc::new(self.resolver()), self.index.clone())
            .pass(source)
            .await
            .expect("warmup passes");
    }

    fn folders(&self) -> SqliteFolderStore {
        SqliteFolderStore::new(self.platform.db.clone(), self.platform.clock.clone())
    }

    /// Route deps over the real stores, imports landing in the user's
    /// playlists.
    fn deps(&self) -> RemotesDeps {
        RemotesDeps {
            service: RemotesService::new(
                http_client(),
                Arc::new(self.resolver()),
                Arc::new(self.folders()),
                Arc::new(PlaylistImportSink::new(
                    crate::common::bundles::collections_at(&self.platform).wired(),
                )),
                self.index.clone(),
                self.platform.clock.clone(),
            ),
        }
    }

    fn app(&self) -> Router {
        authed_app(self.deps())
    }
}

fn authed_app(deps: RemotesDeps) -> Router {
    with_test_principal(
        remotes_handlers::routes().with_state(deps).into_router(),
        test_principal(USER_ID, Role::User, "sess-1", SessionKind::Standard),
    )
}

/// The caller's plain connection status through the route: whether the
/// server is set up, whether they can browse it, their link and the label.
async fn connection_status(rig: &Rig, source: SourceName) -> (bool, bool, String, String) {
    let path = format!("/api/v3/remotes/{}/connection", source.as_str());
    let (status, body) = get_json(rig.app(), &path).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let text = |field: &str| body[field].as_str().unwrap_or_default().to_owned();
    (
        body["configured"].as_bool().unwrap_or_default(),
        body["connected"].as_bool().unwrap_or_default(),
        text("link"),
        text("account_label"),
    )
}

async fn get_json(app: Router, path: &str) -> (StatusCode, Value) {
    let response = app
        .oneshot(
            Request::get(path)
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router answers");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body reads");
    let json: Value = serde_json::from_slice(&bytes).expect("body is json");
    (status, json)
}

async fn put_json(app: Router, path: &str, payload: Value) -> (StatusCode, Value) {
    let response = app
        .oneshot(
            Request::put(path)
                .header("content-type", "application/json")
                .body(Body::from(payload.to_string()))
                .expect("request builds"),
        )
        .await
        .expect("router answers");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body reads");
    let json: Value = serde_json::from_slice(&bytes).expect("body is json");
    (status, json)
}

async fn delete_json(app: Router, path: &str) -> (StatusCode, Value) {
    let response = app
        .oneshot(
            Request::delete(path)
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router answers");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body reads");
    let json: Value = serde_json::from_slice(&bytes).expect("body is json");
    (status, json)
}

async fn get_bytes(app: Router, path: &str) -> (StatusCode, Vec<(String, String)>, Vec<u8>) {
    let response = app
        .oneshot(
            Request::get(path)
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router answers");
    let status = response.status();
    let headers = response
        .headers()
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_str().unwrap_or("").to_owned()))
        .collect();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body reads");
    (status, headers, bytes.to_vec())
}

fn error_code(body: &Value) -> &str {
    body.get("error")
        .and_then(|error| error.get("code"))
        .and_then(Value::as_str)
        .unwrap_or("<missing>")
}

fn jellyfin_handle(base_url: &str) -> RemoteHandle {
    RemoteHandle::Jellyfin(JellyfinAdapter::new(
        http_client(),
        base_url.to_owned(),
        JELLYFIN_KEY.to_owned(),
        "jf-user-1".to_owned(),
    ))
}

fn navidrome_handle(base_url: &str, folders: Option<Vec<String>>) -> RemoteHandle {
    RemoteHandle::Navidrome(
        NavidromeAdapter::new(
            http_client(),
            base_url.to_owned(),
            NAVIDROME_USER.to_owned(),
            "nd-pass".to_owned(),
        )
        .with_folders(folders),
    )
}

fn plex_handle(base_url: &str, sections: Vec<String>) -> RemoteHandle {
    RemoteHandle::Plex(PlexAdapter::new(
        http_client(),
        base_url.to_owned(),
        PLEX_TOKEN.to_owned(),
        String::new(),
        sections,
    ))
}

// ---------------------------------------------------------------------------
// Wire shapes per server
// ---------------------------------------------------------------------------

/// Each server's paging and scoping wire shapes: Jellyfin pages by
/// `startIndex`, Navidrome reports its stats totals and spells its offsets,
/// Plex merges its music sections and pins queries to an allowlisted one.
#[tokio::test]
async fn browse_pages_and_scopes_per_server() {
    // Jellyfin: startIndex paging with the total.
    let jellyfin = serve_jellyfin().await.expect("mock serves");
    let handle = jellyfin_handle(&jellyfin.base_url);
    let first = handle
        .albums(&AlbumBrowse {
            limit: 2,
            offset: 0,
            ..AlbumBrowse::default()
        })
        .await
        .expect("page one loads");
    assert_eq!(first.items.len(), 2, "jellyfin");
    assert_eq!(first.total, 3, "jellyfin");
    let second = handle
        .albums(&AlbumBrowse {
            limit: 2,
            offset: 2,
            ..AlbumBrowse::default()
        })
        .await
        .expect("page two loads");
    assert_eq!(second.items.len(), 1, "jellyfin");
    assert_eq!(second.items[0].title, "Paper Satellites", "jellyfin");
    let calls = jellyfin.recorder.snapshot();
    assert!(
        calls.jellyfin_items_queries.iter().any(|query| {
            query.contains(&("startIndex".to_owned(), "2".to_owned()))
                && query.contains(&("limit".to_owned(), "2".to_owned()))
        }),
        "jellyfin spells startIndex=2"
    );

    // Navidrome: stats totals on every page, offset and songOffset.
    let navidrome = serve_navidrome().await.expect("mock serves");
    let handle = navidrome_handle(&navidrome.base_url, None);
    let stats = handle.stats().await.expect("stats load");
    assert_eq!(
        (stats.total_albums, stats.total_artists, stats.total_tracks),
        (3, 2, 4),
        "navidrome stats"
    );
    let full = handle
        .albums(&AlbumBrowse {
            limit: 2,
            offset: 0,
            ..AlbumBrowse::default()
        })
        .await
        .expect("page loads");
    assert_eq!(full.items.len(), 2, "navidrome");
    assert_eq!(full.total, 3, "navidrome full pages report the stats total");
    let tail = handle
        .albums(&AlbumBrowse {
            limit: 2,
            offset: 2,
            ..AlbumBrowse::default()
        })
        .await
        .expect("page loads");
    assert_eq!((tail.items.len(), tail.total), (1, 3), "navidrome tail");
    let queries = navidrome.recorder.snapshot().navidrome_queries;
    assert!(
        queries
            .iter()
            .any(|(endpoint, params)| endpoint == "getAlbumList2"
                && params.contains(&("size".to_owned(), "2".to_owned()))
                && params.contains(&("offset".to_owned(), "2".to_owned()))),
        "the second album page spells offset=2"
    );
    let songs = handle
        .tracks(&TrackBrowse {
            limit: 2,
            offset: 2,
            ..TrackBrowse::default()
        })
        .await
        .expect("songs page loads");
    assert_eq!(songs.items.len(), 2, "navidrome songs");
    let queries = navidrome.recorder.snapshot().navidrome_queries;
    assert!(
        queries
            .iter()
            .any(|(endpoint, params)| endpoint == "search3"
                && params.contains(&("songCount".to_owned(), "2".to_owned()))
                && params.contains(&("songOffset".to_owned(), "2".to_owned()))),
        "the second songs page spells songOffset=2"
    );
    let playlists = handle.playlists().await.expect("playlists load");
    assert_eq!(
        playlists
            .iter()
            .map(|playlist| (playlist.id.as_str(), playlist.is_smart))
            .collect::<Vec<_>>(),
        [
            ("nd-pl-1", false),
            ("nd-smart-1", true),
            ("nd-smart-2", true),
            ("nd-other-readonly", false),
        ],
        "navidrome marks smart playlists from validUntil or owned readonly"
    );

    // Plex: the music sections merge into one paged list.
    let plex = serve_plex().await.expect("mock serves");
    let handle = plex_handle(&plex.base_url, Vec::new());
    let stats = handle.stats().await.expect("stats load");
    assert_eq!(
        (stats.total_albums, stats.total_artists, stats.total_tracks),
        (3, 2, 4),
        "plex stats"
    );
    let first = handle
        .albums(&AlbumBrowse {
            limit: 2,
            offset: 0,
            ..AlbumBrowse::default()
        })
        .await
        .expect("page one loads");
    assert_eq!(first.items.len(), 2, "plex");
    assert_eq!(first.total, 3, "plex");
    let second = handle
        .albums(&AlbumBrowse {
            limit: 2,
            offset: 2,
            ..AlbumBrowse::default()
        })
        .await
        .expect("page two loads");
    assert_eq!(second.items.len(), 1, "plex");
    assert_eq!(second.items[0].title, "Paper Satellites", "plex");
    let calls = plex.recorder.snapshot();
    let endpoints: Vec<&str> = calls
        .plex_section_queries
        .iter()
        .map(|(endpoint, _)| endpoint.as_str())
        .collect();
    assert!(endpoints.contains(&"/library/sections/1/all"), "plex");
    assert!(endpoints.contains(&"/library/sections/2/all"), "plex");
    assert!(
        !endpoints.iter().any(|endpoint| endpoint.contains("/3/")),
        "movie sections stay out"
    );
    assert!(
        calls.plex_section_queries.iter().any(|(_, query)| {
            query.contains(&("X-Plex-Container-Size".to_owned(), "0".to_owned()))
        }),
        "counts query with zero size"
    );

    // Plex with a section allowlist, on its own mock so every recorded
    // query is the pinned browse's.
    let pinned = serve_plex().await.expect("mock serves");
    let handle = plex_handle(&pinned.base_url, vec!["1".to_owned()]);
    let page = handle
        .albums(&AlbumBrowse {
            limit: 50,
            ..AlbumBrowse::default()
        })
        .await
        .expect("pinned albums load");
    assert_eq!(page.items.len(), 2, "section 1 holds two albums");
    let queries = pinned.recorder.snapshot().plex_section_queries;
    assert!(!queries.is_empty(), "the pinned browse queried upstream");
    for (endpoint, _) in &queries {
        assert!(
            endpoint.starts_with("/library/sections/1/"),
            "allowlist pins every query to section 1: {endpoint}"
        );
    }
}

/// A stub that answers 403 to everything. Dropping aborts the listener.
struct ForbiddenStub {
    base_url: String,
    handle: Option<tokio::task::JoinHandle<()>>,
}

impl ForbiddenStub {
    async fn serve() -> Self {
        let app = Router::new().fallback(|| async { StatusCode::FORBIDDEN });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("stub binds");
        let base_url = format!(
            "http://{}",
            listener.local_addr().expect("stub has an address")
        );
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("stub serves");
        });
        Self {
            base_url,
            handle: Some(handle),
        }
    }
}

impl Drop for ForbiddenStub {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

/// A refusal is `AdapterError::Auth` on every server, apart from other
/// faults: Jellyfin signs in through the MediaBrowser header only (verified
/// against 10.11.11), Navidrome's Subsonic auth codes map to it, and a 403
/// from any server does too. The version probes and the account check a
/// person's link is tried with run beside them.
#[tokio::test]
async fn each_server_maps_refusals_to_auth() {
    // Jellyfin: the MediaBrowser header, never the legacy Emby one.
    let jellyfin = serve_jellyfin().await.expect("mock serves");
    let handle = jellyfin_handle(&jellyfin.base_url);
    handle.stats().await.expect("authed call passes");
    for seen in &jellyfin.recorder.snapshot().jellyfin_auth {
        assert_eq!(
            seen,
            &format!("MediaBrowser Token=\"{JELLYFIN_KEY}\""),
            "jellyfin"
        );
    }
    // The live 10.11.11 behavior: legacy Emby headers 401 the same key.
    let denied = http_client()
        .get(format!("{}/System/Info", jellyfin.base_url))
        .header("X-Emby-Token", JELLYFIN_KEY)
        .send()
        .await
        .expect("mock answers");
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED, "jellyfin emby");
    let wrong = JellyfinAdapter::new(
        http_client(),
        jellyfin.base_url.clone(),
        "wrong".to_owned(),
        "jf-user-1".to_owned(),
    );
    assert_eq!(wrong.stats().await, Err(AdapterError::Auth), "jellyfin");
    let probe = JellyfinAdapter::new(
        http_client(),
        jellyfin.base_url.clone(),
        JELLYFIN_KEY.to_owned(),
        "jf-user-1".to_owned(),
    );
    let label = probe.validate_connection().await.expect("probe runs");
    assert!(label.contains("10.11.11"), "probe reports the live version");

    // Navidrome: a Subsonic auth code.
    let navidrome = serve_navidrome().await.expect("mock serves");
    let wrong = NavidromeAdapter::new(
        http_client(),
        navidrome.base_url.clone(),
        "intruder".to_owned(),
        "nope".to_owned(),
    );
    assert_eq!(wrong.stats().await, Err(AdapterError::Auth), "navidrome");
    let probe = NavidromeAdapter::new(
        http_client(),
        navidrome.base_url.clone(),
        NAVIDROME_USER.to_owned(),
        "nd-pass".to_owned(),
    );
    let label = probe.validate_connection().await.expect("probe runs");
    assert!(label.contains("1.16.1"), "probe reports the API version");
    assert_eq!(
        probe.music_folders().await.expect("folders list"),
        vec![("folder-1".to_owned(), "Library".to_owned())],
        "the 0.62.0 probe shape is a single folder"
    );

    // A 403 from any server.
    let stub = ForbiddenStub::serve().await;
    let jellyfin = jellyfin_handle(&stub.base_url);
    assert_eq!(
        jellyfin.stats().await,
        Err(AdapterError::Auth),
        "403 jellyfin"
    );
    let navidrome = navidrome_handle(&stub.base_url, None);
    assert_eq!(
        navidrome.stats().await,
        Err(AdapterError::Auth),
        "403 navidrome"
    );
    let plex = plex_handle(&stub.base_url, Vec::new());
    assert_eq!(plex.stats().await, Err(AdapterError::Auth), "403 plex");
    for refused in [&jellyfin, &navidrome, &plex] {
        assert_eq!(
            refused.check_account().await,
            Err(AdapterError::Auth),
            "403 account check on {:?}",
            refused.source()
        );
    }
    let plex = serve_plex().await.expect("mock serves");
    let jellyfin = serve_jellyfin().await.expect("mock serves");
    let navidrome = serve_navidrome().await.expect("mock serves");
    for taken in [
        jellyfin_handle(&jellyfin.base_url),
        navidrome_handle(&navidrome.base_url, None),
        plex_handle(&plex.base_url, Vec::new()),
    ] {
        assert_eq!(
            taken.check_account().await,
            Ok(()),
            "account check on {:?}",
            taken.source()
        );
    }
}

/// A Navidrome folder scope fails closed: an empty or stale scope sends
/// nothing, an outage keeps the saved one, the saved scope reaches browse,
/// and one folder lookup serves a grid of covers between two browse pages.
#[tokio::test]
async fn navidrome_folder_scope_fails_closed() {
    let mock = serve_navidrome().await.expect("mock serves");

    // The adapter: all folders omits the param, a selection sends it, and
    // an empty selection answers empty without a request.
    let calls_before = mock.recorder.snapshot().navidrome_queries.len();
    let all = navidrome_handle(&mock.base_url, None);
    assert_eq!(
        all.artists(&ArtistBrowse::default())
            .await
            .expect("all loads")
            .total,
        2,
        "all folders"
    );
    let snapshot = mock.recorder.snapshot();
    let folders = snapshot
        .navidrome_folder_params
        .get("getArtists")
        .and_then(|calls| calls.last())
        .cloned()
        .unwrap_or_default();
    assert!(folders.is_empty(), "all-folders scope omits the param");

    let selected = navidrome_handle(
        &mock.base_url,
        Some(vec!["folder-1".to_owned(), "folder-2".to_owned()]),
    );
    assert_eq!(
        selected
            .artists(&ArtistBrowse::default())
            .await
            .expect("selected loads")
            .total,
        2,
        "selected folders"
    );
    let folders = mock
        .recorder
        .snapshot()
        .navidrome_folder_params
        .get("getArtists")
        .and_then(|calls| calls.last())
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        folders,
        vec!["folder-1".to_owned(), "folder-2".to_owned()],
        "selected folders"
    );

    let empty = navidrome_handle(&mock.base_url, Some(Vec::new()));
    assert!(
        empty
            .artists(&ArtistBrowse::default())
            .await
            .expect("empty is fine")
            .items
            .is_empty(),
        "empty scope"
    );
    assert!(
        empty
            .search("x", 5)
            .await
            .expect("empty is fine")
            .albums
            .is_empty(),
        "empty scope"
    );
    assert_eq!(
        mock.recorder.snapshot().navidrome_queries.len(),
        calls_before + 2,
        "empty scope fails closed without any request"
    );

    // A scope saved on another server keeps nothing; an outage echoes it.
    let available = vec![
        ("folder-1".to_owned(), "Library".to_owned()),
        ("folder-2".to_owned(), "Singles".to_owned()),
    ];
    let moved = FolderPreference {
        mode: FolderMode::Selected,
        selected_folder_ids: vec!["folder-1".to_owned()],
        server_identity: Some("old-server".to_owned()),
    };
    let resolved = resolve_scope(&moved, Some(&available), "new-server");
    assert_eq!(
        resolved.scope.folder_ids,
        Some(Vec::new()),
        "server changed"
    );
    assert_eq!(
        resolved.stale_folder_ids,
        vec!["folder-1".to_owned()],
        "server changed"
    );
    let down = resolve_scope(&moved, None, "new-server");
    assert!(!down.source_available, "outage");
    assert_eq!(
        down.scope.folder_ids,
        Some(vec!["folder-1".to_owned()]),
        "outage echoes the preference"
    );

    // The routes save and check the preference.
    let rig = Rig::open("remotes-folders").await;
    rig.navidrome(&mock.base_url, NAVIDROME_USER, "nd-pass")
        .await;
    let app = rig.app();
    let (status, body) = get_json(app.clone(), "/api/v3/remotes/navidrome/folders").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.get("mode").and_then(Value::as_str), Some("all"));

    // With mode == all, browsing skips getMusicFolders, hub() scans stats once
    // (not twice), and a second hub() within 60s reuses the stats cache.
    let count_nd = |endpoint: &str| {
        mock.recorder
            .snapshot()
            .navidrome_queries
            .iter()
            .filter(|(ep, _)| ep == endpoint)
            .count()
    };
    let folders_before = count_nd("getMusicFolders");
    let artists_before = count_nd("getArtists");
    let (status, _) = get_json(app.clone(), "/api/v3/remotes/navidrome/hub").await;
    assert_eq!(status, StatusCode::OK, "first navidrome hub");
    assert_eq!(
        count_nd("getMusicFolders") - folders_before,
        0,
        "mode=all skips getMusicFolders on browse"
    );
    assert_eq!(
        count_nd("getArtists") - artists_before,
        1,
        "navidrome hub scans stats once, not twice"
    );
    let (status, _) = get_json(app.clone(), "/api/v3/remotes/navidrome/hub").await;
    assert_eq!(status, StatusCode::OK, "second navidrome hub");
    assert_eq!(
        count_nd("getArtists") - artists_before,
        1,
        "second navidrome hub reuses the 60s stats cache"
    );

    let payload = serde_json::json!({"mode": "selected", "selected_folder_ids": ["folder-1"]});
    let (status, body) = put_json(app.clone(), "/api/v3/remotes/navidrome/folders", payload).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.get("mode").and_then(Value::as_str), Some("selected"));
    assert_eq!(
        body.get("folder_ids")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );

    let bad = serde_json::json!({"mode": "selected", "selected_folder_ids": ["nope"]});
    let (status, body) = put_json(app.clone(), "/api/v3/remotes/navidrome/folders", bad).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "unknown folder");
    assert_eq!(error_code(&body), "INVALID_INPUT", "unknown folder");

    let duplicate =
        serde_json::json!({"mode": "selected", "selected_folder_ids": ["folder-1", "folder-1"]});
    let (status, body) =
        put_json(app.clone(), "/api/v3/remotes/navidrome/folders", duplicate).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "duplicate folder");
    assert_eq!(error_code(&body), "CONFLICT", "duplicate folder");

    // A grid of covers between two browse pages costs one folder lookup:
    // the list is reused while fresh, and an image read by id skips the
    // folder scope. Browse lists keep the saved scope.
    let folder_calls = || {
        mock.recorder
            .snapshot()
            .navidrome_queries
            .iter()
            .filter(|(endpoint, _)| endpoint == "getMusicFolders")
            .count()
    };
    let before = folder_calls();
    let (status, _) = get_json(app.clone(), "/api/v3/remotes/navidrome/albums").await;
    assert_eq!(status, StatusCode::OK, "first browse");
    for _ in 0..5 {
        let (status, _, _) = get_bytes(
            app.clone(),
            "/api/v3/remotes/navidrome/images/nd-al-1?size=200",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "cover");
    }
    let (status, _) = get_json(app.clone(), "/api/v3/remotes/navidrome/albums").await;
    assert_eq!(status, StatusCode::OK, "second browse");
    assert_eq!(folder_calls() - before, 1, "one folder lookup");
    let scoped = mock
        .recorder
        .snapshot()
        .navidrome_folder_params
        .get("getAlbumList2")
        .and_then(|calls| calls.last())
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        scoped,
        vec!["folder-1".to_owned()],
        "browse keeps the scope"
    );
}

// ---------------------------------------------------------------------------
// Connection store
// ---------------------------------------------------------------------------

/// A user's own link needs the admin's server (its URL is the admin's), so
/// without one nothing resolves, though the status still names the link so
/// it can be removed. With one, a user reads the shared account until they
/// link, then their own, sealed at rest and never echoed; a link that no
/// longer opens falls back to the shared account, as unlinking does, and
/// the status asks for a reconnect apart from whether the server is set up.
#[tokio::test]
async fn a_users_own_link_is_sealed_wins_and_needs_the_admin_server() {
    // No admin server: a saved link resolves nothing.
    let rig = Rig::open("remotes-no-server").await;
    let resolver = rig.resolver();
    resolver
        .save_link(
            USER_ID,
            &UserLink::Navidrome {
                username: "ada".to_owned(),
                password: "s3cret".to_owned(),
            },
        )
        .await
        .expect("link saves");
    assert!(
        matches!(
            resolver
                .resolve(
                    USER_ID,
                    SourceName::Navidrome,
                    RequestPriority::UserInitiated
                )
                .await,
            Err(ResolveError::NotConfigured)
        ),
        "no admin server"
    );
    let status = connection_status(&rig, SourceName::Navidrome).await;
    assert_eq!(
        (status.0, status.1, status.2.as_str()),
        (false, false, "linked"),
        "no admin server: the link is still named"
    );

    // The resolver: shared, then the sealed own link, then a stale link
    // falls back.
    let rig = Rig::open("remotes-own-link").await;
    rig.navidrome("http://navidrome.test", "admin", "admin-pass")
        .await;
    let resolver = rig.resolver();
    let shared = resolver
        .resolve(
            USER_ID,
            SourceName::Navidrome,
            RequestPriority::UserInitiated,
        )
        .await
        .expect("shared resolves");
    assert_eq!(shared.account_mode, Some(AccountMode::Shared));
    assert_eq!(shared.credential, "admin-pass");

    resolver
        .save_link(
            USER_ID,
            &UserLink::Navidrome {
                username: "ada".to_owned(),
                password: "s3cret".to_owned(),
            },
        )
        .await
        .expect("link saves");
    let rows = remotes::connections::SqliteConnectionStore::new(
        rig.platform.db.clone(),
        rig.platform.clock.clone(),
    );
    let row = rows
        .get(USER_ID, "navidrome")
        .await
        .expect("row reads")
        .expect("row exists");
    assert!(row.data.starts_with("v3:"), "sealed at rest");
    assert!(!row.data.contains("s3cret"), "sealed at rest");

    let own = resolver
        .resolve(
            USER_ID,
            SourceName::Navidrome,
            RequestPriority::UserInitiated,
        )
        .await
        .expect("own resolves");
    assert_eq!(own.account_mode, Some(AccountMode::Linked));
    assert_eq!(own.credential, "s3cret");

    rows.upsert(USER_ID, "navidrome", "v3:garbage".to_owned())
        .await
        .expect("row writes");
    let fallback = resolver
        .resolve(
            USER_ID,
            SourceName::Navidrome,
            RequestPriority::UserInitiated,
        )
        .await
        .expect("stale link falls back");
    assert_eq!(
        fallback.account_mode,
        Some(AccountMode::Shared),
        "stale link"
    );
    let status = connection_status(&rig, SourceName::Navidrome).await;
    assert_eq!(
        (status.0, status.1, status.2.as_str(), status.3.as_str()),
        (true, true, "reconnect", "Shared Navidrome account"),
        "stale link with a shared account"
    );
    rig.navidrome("http://navidrome.test", "", "").await;
    let status = connection_status(&rig, SourceName::Navidrome).await;
    assert_eq!(
        (status.0, status.1, status.2.as_str()),
        (true, false, "reconnect"),
        "stale link without a shared account"
    );
    rows.delete(USER_ID, "navidrome")
        .await
        .expect("row deletes");
    let status = connection_status(&rig, SourceName::Navidrome).await;
    assert_eq!(
        (status.0, status.1, status.2.as_str()),
        (true, false, "none"),
        "set up with neither a link nor a shared account"
    );

    // The routes: the same path for a plain user. The link never echoes
    // the password, lists under `/me/connections`, and unlinking falls
    // back to the shared account.
    let (app, _rig) = connected_testbed().await;
    let (status, body) = get_json(app.clone(), "/api/v3/remotes/navidrome/connection").await;
    assert_eq!(status, StatusCode::OK, "routes: {body}");
    assert_eq!(body.get("connected").and_then(Value::as_bool), Some(true));
    assert_eq!(
        body.get("link").and_then(Value::as_str),
        Some("none"),
        "routes: before linking"
    );

    let payload = serde_json::json!({"username": NAVIDROME_USER, "password": "super-secret"});
    let (status, body) =
        put_json(app.clone(), "/api/v3/remotes/navidrome/connection", payload).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body.get("link").and_then(Value::as_str),
        Some("linked"),
        "routes: linked"
    );
    assert!(!body.to_string().contains("super-secret"), "routes: echoed");

    let (status, body) = get_json(app.clone(), "/api/v3/me/connections").await;
    assert_eq!(status, StatusCode::OK, "routes: {body}");
    assert_eq!(
        body.pointer("/connections/0/service")
            .and_then(Value::as_str),
        Some("navidrome")
    );
    assert_eq!(
        body.pointer("/connections/0/username")
            .and_then(Value::as_str),
        Some(NAVIDROME_USER)
    );
    assert!(
        !body.to_string().contains("super-secret"),
        "routes: listed with the password"
    );

    let wrong = serde_json::json!({"username": "stranger", "password": "nope"});
    let (status, body) = put_json(app.clone(), "/api/v3/remotes/navidrome/connection", wrong).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "routes: wrong account");
    assert_eq!(error_code(&body), "INVALID_INPUT", "routes: wrong account");

    let (status, body) = delete_json(app.clone(), "/api/v3/remotes/navidrome/connection").await;
    assert_eq!(status, StatusCode::OK, "routes: unlink");
    assert_eq!(
        (
            body.get("link").and_then(Value::as_str),
            body.get("account_label").and_then(Value::as_str)
        ),
        (Some("none"), Some("Shared Navidrome account")),
        "routes: unlinked"
    );
}

/// A Plex link saved without a server token (v2 rows from the login flow)
/// looks the token up once through the server's machine id and plex.tv,
/// stores it, and browses with it. That lookup and the Plex sign-in read
/// plex.tv `/resources` through the one plex.tv client, so both are paced
/// and counted on its `plextv` row at user priority.
#[tokio::test]
async fn plex_links_without_a_server_token_look_one_up_and_keep_it() {
    use droppedneedle_auth::federated::plex_http::PlexTv;
    use droppedneedle_auth::federated::settings::InstallIds;
    use droppedneedle_kernel::runtime_config::sections::InternalState;
    use droppedneedle_providers::{CallOutcome, Providers, plextv};
    use droppedneedle_testkit::remotes::{PLEX_ACCOUNT_TOKEN, PLEX_MACHINE_ID};
    use remotes::plex::{ConfiguredPlexServer, PlexTokenProbe};

    let mock = serve_plex().await.expect("mock serves");
    let rig = Rig::open("remotes-plex-token").await;
    rig.plex(&mock.base_url, "").await;
    rig.platform
        .settings
        .save(InternalState {
            plex_client_id: Some("client-1".to_owned()),
            ..InternalState::default()
        })
        .await
        .expect("client id saves");
    let providers = Providers::build(
        &rig.platform,
        droppedneedle_providers::ProviderEndpoints {
            plex_tv: format!("{}/api/v2", mock.base_url),
            ..droppedneedle_providers::ProviderEndpoints::closed()
        },
        droppedneedle_kernel::db::cache::CacheDb::scratch(),
    );
    let resolver = ConnectionResolver::over(
        &rig.platform,
        Arc::new(PlexTokenProbe::new(http_client(), providers.plextv.clone())),
    );
    resolver
        .save_link(
            USER_ID,
            &UserLink::Plex {
                auth_token: PLEX_ACCOUNT_TOKEN.to_owned(),
                server_access_token: String::new(),
                plex_user_id: "plex-ada".to_owned(),
                username: "ada".to_owned(),
            },
        )
        .await
        .expect("link saves");

    let resolved = resolver
        .resolve(USER_ID, SourceName::Plex, RequestPriority::UserInitiated)
        .await
        .expect("link resolves");
    assert_eq!(resolved.account_mode, Some(AccountMode::Linked));
    assert_eq!(resolved.credential, PLEX_TOKEN);
    let stored = resolver
        .link(USER_ID, SourceName::Plex)
        .await
        .expect("link reads");
    assert!(
        matches!(stored, Some(UserLink::Plex { server_access_token, .. }) if server_access_token == PLEX_TOKEN),
        "server token stored"
    );

    let settings = Arc::clone(&rig.platform.settings);
    let sign_in = PlexTv::new(
        providers.plextv.clone(),
        Arc::clone(&settings),
        Arc::new(ConfiguredPlexServer::new(
            http_client(),
            settings.live(),
            InstallIds::new(Arc::clone(&settings)),
        )),
    );
    let access = sign_in
        .server_access(PLEX_ACCOUNT_TOKEN, PLEX_MACHINE_ID)
        .await
        .expect("the sign-in reads plex.tv");
    assert!(access.member);
    assert_eq!(access.token.as_deref(), Some(PLEX_TOKEN));
    let calls: Vec<_> = providers
        .limiter(plextv::SOURCE)
        .expect("plex.tv has a rate row")
        .calls()
        .into_iter()
        .map(|count| (count.priority, count.outcome, count.calls))
        .collect();
    assert_eq!(
        calls,
        vec![(RequestPriority::UserInitiated, CallOutcome::Ok, 2)],
        "both /resources reads went through the plextv row"
    );
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

/// A plain user with no links of their own, on an instance where the admin
/// configured all three servers with shared credentials (the shared
/// mode). Every route below runs through the admin's accounts.
async fn connected_testbed() -> (Router, Rig) {
    // Mocks leak for the life of the test process; routes need their URLs
    // after this helper returns, so the servers stay up detached.
    let jellyfin = Box::leak(Box::new(serve_jellyfin().await.expect("mock serves")));
    let navidrome = Box::leak(Box::new(serve_navidrome().await.expect("mock serves")));
    let plex = Box::leak(Box::new(serve_plex().await.expect("mock serves")));
    let rig = Rig::open("remotes-routes").await;
    rig.jellyfin(&jellyfin.base_url, JELLYFIN_KEY, "jf-user-1")
        .await;
    rig.navidrome(&navidrome.base_url, NAVIDROME_USER, "nd-pass")
        .await;
    rig.plex(&plex.base_url, PLEX_TOKEN).await;
    (rig.app(), rig)
}

/// Bad input answers the error envelope: a source the admin has not set
/// up, an unknown source, and a query that does not read or is blank.
#[tokio::test]
async fn routes_refuse_bad_input_in_envelope() {
    let rig = Rig::open("remotes-bad-input").await;
    let (status, body) = get_json(rig.app(), "/api/v3/remotes/plex/hub").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "unconfigured");
    assert_eq!(error_code(&body), "REMOTE_NOT_CONFIGURED", "unconfigured");

    let plex = serve_plex().await.expect("mock serves");
    rig.plex(&plex.base_url, PLEX_TOKEN).await;
    let app = rig.app();
    for path in [
        "/api/v3/remotes/emby/hub",
        "/api/v3/remotes/plex/albums?limit=nope",
        "/api/v3/remotes/plex/search?q=%20",
    ] {
        let (status, body) = get_json(app.clone(), path).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
        assert_eq!(error_code(&body), "INVALID_INPUT", "{path}");
    }
}

/// The album match rule against the Plex and Navidrome mocks, whose search
/// here cannot find an album by its MBID: an indexed album matches by MBID;
/// one without an id matches by title and artist once folded; two albums
/// sharing that title and artist match nothing; and an indexed album
/// outside the caller's Navidrome folders does not match. On Jellyfin an
/// MBID miss reads no album pages. An indexed album the server fails to
/// open stops the match with the outage instead of falling through to a
/// same-name album, and an index read from one Plex server is not used once
/// the admin points Plex at another: the old ids would open other albums.
#[tokio::test]
async fn albums_match_by_index_then_by_name() {
    const UNKNOWN: &str = "99999999-9999-9999-9999-999999999999";
    const FAR_MBID: &str = "44444444-4444-4444-4444-444444444444";
    const BROKEN_MBID: &str = "55555555-5555-5555-5555-555555555555";
    let extra = |id: &str, title: &str, artist: &str, mbid: Option<&str>, folder: &str| MockAlbum {
        id: id.to_owned(),
        title: title.to_owned(),
        artist: artist.to_owned(),
        mbid: mbid.map(str::to_owned),
        folder: folder.to_owned(),
    };
    let navidrome = serve_navidrome_with(MockOptions {
        mbid_search: false,
        extra_albums: vec![
            extra("nd-al-8", "GLASS TIDES", "AURORA CURRENT", None, "folder-1"),
            extra(
                "nd-al-9",
                "Far Shore",
                "Boreal Static",
                Some(FAR_MBID),
                "folder-2",
            ),
            extra(
                "nd-al-7",
                "Broken Record",
                "Aurora Current",
                Some(BROKEN_MBID),
                "folder-1",
            ),
        ],
        failing_albums: vec!["nd-al-7".to_owned()],
    })
    .await
    .expect("mock serves");
    let plex = serve_plex_with(MockOptions {
        mbid_search: false,
        extra_albums: vec![extra("px-al-8", "GLASS TIDES", "AURORA CURRENT", None, "1")],
        ..MockOptions::default()
    })
    .await
    .expect("mock serves");
    let jellyfin = serve_jellyfin().await.expect("mock serves");
    let rig = Rig::open("remotes-match").await;
    rig.navidrome(&navidrome.base_url, NAVIDROME_USER, "nd-pass")
        .await;
    rig.plex(&plex.base_url, PLEX_TOKEN).await;
    rig.jellyfin(&jellyfin.base_url, JELLYFIN_KEY, "jf-user-1")
        .await;
    for source in [
        SourceName::Navidrome,
        SourceName::Plex,
        SourceName::Jellyfin,
    ] {
        rig.warm(source).await;
    }
    let app = rig.app();
    let scoped = serde_json::json!({"mode": "selected", "selected_folder_ids": ["folder-1"]});
    let (status, _) = put_json(app.clone(), "/api/v3/remotes/navidrome/folders", scoped).await;
    assert_eq!(status, StatusCode::OK);
    let album_pages = || {
        jellyfin
            .recorder
            .snapshot()
            .jellyfin_items_queries
            .iter()
            .filter(|query| {
                query
                    .iter()
                    .any(|(key, value)| key == "includeItemTypes" && value == "MusicAlbum")
            })
            .count()
    };
    let pages_before = album_pages();

    let by_name = format!("mbid={UNKNOWN}&title=paper%20satellites&artist=BOREAL%20STATIC");
    let shared = format!("mbid={UNKNOWN}&title=Glass%20Tides&artist=Aurora%20Current");
    let index = format!("mbid={MATCH_MBID}");
    let far = format!("mbid={FAR_MBID}");
    let unknown = format!("mbid={UNKNOWN}");
    let rows: [(&str, &str, &str, Option<&str>); 8] = [
        ("by index", "navidrome", &index, Some("nd-al-1")),
        ("by index", "plex", &index, Some("px-al-1")),
        (
            "by title and artist",
            "navidrome",
            &by_name,
            Some("nd-al-3"),
        ),
        ("by title and artist", "plex", &by_name, Some("px-al-3")),
        ("two share title and artist", "navidrome", &shared, None),
        ("two share title and artist", "plex", &shared, None),
        ("indexed outside the folders", "navidrome", &far, None),
        ("unknown id", "jellyfin", &unknown, None),
    ];
    let mut wrong = Vec::new();
    for (case, source, query, want) in rows {
        let (status, body) = get_json(
            app.clone(),
            &format!("/api/v3/remotes/{source}/match?{query}"),
        )
        .await;
        let got = body
            .get("remote_album_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let found = body.get("found").and_then(Value::as_bool);
        if status != StatusCode::OK || got.as_deref() != want || found != Some(want.is_some()) {
            wrong.push(format!("{source} {case}: {status} {body}"));
        }
    }
    if album_pages() != pages_before {
        wrong.push("jellyfin: an MBID miss read album pages".to_owned());
    }

    // An indexed album that fails to open is an outage, not a name match.
    let (status, body) = get_json(
        app.clone(),
        &format!("/api/v3/remotes/navidrome/match?mbid={BROKEN_MBID}&title=Glass%20Tides&artist=Aurora%20Current"),
    )
    .await;
    if !status.is_server_error() || error_code(&body) != "REMOTE_UNAVAILABLE" {
        wrong.push(format!("navidrome indexed outage: {status} {body}"));
    }

    // Plex pointed at another server no longer uses the old index.
    let moved = serve_plex_with(MockOptions {
        mbid_search: false,
        ..MockOptions::default()
    })
    .await
    .expect("mock serves");
    rig.plex(&moved.base_url, PLEX_TOKEN).await;
    let (status, body) = get_json(rig.app(), &format!("/api/v3/remotes/plex/match?{index}")).await;
    if status != StatusCode::OK || body["found"] != false {
        wrong.push(format!("plex index from another server: {status} {body}"));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Which optional features each source serves; the rest answer
/// `REMOTE_UNSUPPORTED` rather than an empty success.
#[tokio::test]
async fn routes_serve_optional_features_per_source() {
    let (app, _rig) = connected_testbed().await;
    let matched = format!("match?mbid={MATCH_MBID}");
    let cases = [
        ("navidrome", "info/artists/nd-ar-1", true),
        ("jellyfin", "info/artists/jf-ar-1", false),
        ("plex", "info/artists/px-ar-1", false),
        ("navidrome", "lyrics/nd-t-1", true),
        ("jellyfin", "lyrics/jf-t-1", true),
        ("plex", "lyrics/px-t-1", false),
        ("navidrome", "top/Aurora%20Current", true),
        ("jellyfin", "top/Aurora%20Current", false),
        ("plex", "top/Aurora%20Current", false),
        ("navidrome", "similar/nd-t-1", true),
        ("jellyfin", "similar/jf-t-1", true),
        ("plex", "similar/px-t-1", false),
        ("navidrome", "random?limit=5", true),
        ("jellyfin", "random?limit=5", true),
        ("plex", "random", false),
        ("plex", "discovery?count=5", true),
        ("navidrome", "discovery", false),
        ("jellyfin", "discovery", false),
        ("jellyfin", "mix/jf-al-1?kind=item", true),
        ("navidrome", "mix/nd-al-1?kind=item", false),
        ("plex", "mix/px-al-1?kind=item", false),
        ("plex", "history?limit=10", true),
        ("jellyfin", "history?limit=10", false),
        ("navidrome", "history?limit=10", false),
        ("jellyfin", matched.as_str(), true),
        ("navidrome", matched.as_str(), true),
        ("plex", matched.as_str(), true),
    ];
    for (source, path, supported) in cases {
        let (status, body) =
            get_json(app.clone(), &format!("/api/v3/remotes/{source}/{path}")).await;
        if supported {
            assert_eq!(status, StatusCode::OK, "{source} {path}: {body}");
        } else {
            assert_eq!(status, StatusCode::BAD_REQUEST, "{source} {path}");
            assert_eq!(error_code(&body), "REMOTE_UNSUPPORTED", "{source} {path}");
        }
    }
}

/// Track rows carry the right art and recording on each server.
/// - A real Navidrome 0.62.0 gives each song a disc cover id with a colon in
///   it (`dc-<album id>:1_0`). A track row still gets an image, and the
///   image route serves it.
/// - A Jellyfin track's recording is its `MusicBrainzRecording`, never its
///   `MusicBrainzTrack`, which is the release track.
/// - Jellyfin art as a real 10.10.6 server holds it: a track whose album
///   folder has the cover has no image of its own, and a playlist has one
///   drawn from its members. A track row points at its album's cover, a
///   playlist cover is the playlist's own, and an item with no image is
///   absent (404), never a server failure.
#[tokio::test]
async fn track_rows_carry_art_and_recording_per_server() {
    let (app, _rig) = connected_testbed().await;

    let (status, body) = get_json(
        app.clone(),
        "/api/v3/remotes/navidrome/albums/nd-al-1/tracks",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "navidrome: {body}");
    let image = body["items"][0]["image_url"].as_str().unwrap_or_default();
    assert_eq!(
        image, "/api/v3/remotes/navidrome/images/dc-nd-al-1:1_0",
        "navidrome disc cover"
    );
    let (status, _, bytes) = get_bytes(app.clone(), image).await;
    assert_eq!(status, StatusCode::OK, "navidrome disc cover");
    assert_eq!(&bytes[..2], &[0xFF, 0xD8], "navidrome disc cover");

    let (status, body) = get_json(
        app.clone(),
        "/api/v3/remotes/jellyfin/albums/jf-al-1/tracks",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "jellyfin: {body}");
    let dawn = body["items"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|track| track["id"] == "jf-t-1")
        .unwrap_or_else(|| panic!("no jf-t-1 in {body}"));
    assert_eq!(
        dawn["recording_mbid"],
        droppedneedle_testkit::remotes::JELLYFIN_RECORDING,
        "jellyfin recording"
    );
    let dusk = body["items"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|track| track["id"] == "jf-t-2")
        .unwrap_or_else(|| panic!("no jf-t-2 in {body}"));
    assert_eq!(
        dusk["image_url"], "/api/v3/remotes/jellyfin/images/jf-al-1?tag=jf-al-1-tag",
        "jellyfin track art"
    );

    let (status, _, bytes) = get_bytes(
        app.clone(),
        "/api/v3/remotes/jellyfin/covers/playlists/jf-pl-1",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "jellyfin playlist cover");
    assert_eq!(&bytes[..2], &[0xFF, 0xD8], "jellyfin playlist cover");

    let (status, body) = get_json(app.clone(), "/api/v3/remotes/jellyfin/images/jf-t-2").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "jellyfin no image: {body}");
}

#[tokio::test]
async fn routes_serve_images_with_cache_contract() {
    let (app, _rig) = connected_testbed().await;
    let (status, headers, bytes) = get_bytes(
        app.clone(),
        "/api/v3/remotes/navidrome/images/nd-al-1?size=200",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&bytes[..2], &[0xFF, 0xD8]);
    let header_map: std::collections::HashMap<&str, &str> = headers
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    assert_eq!(header_map.get("content-type"), Some(&"image/jpeg"));
    assert_eq!(
        header_map.get("cache-control"),
        Some(&"private, max-age=31536000, immutable"),
        "a picture relayed through one user's sign-in is never shared"
    );
    assert_eq!(header_map.get("x-content-type-options"), Some(&"nosniff"));
    assert_eq!(header_map.get("content-security-policy"), Some(&"sandbox"));

    let (status, headers, _) =
        get_bytes(app.clone(), "/api/v3/remotes/plex/covers/playlists/px-pl-2").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers
            .iter()
            .any(|(key, value)| key == "cache-control" && value == "private, no-store")
    );
    assert!(
        headers
            .iter()
            .any(|(key, value)| key == "x-content-type-options" && value == "nosniff")
    );
    assert!(
        headers
            .iter()
            .any(|(key, value)| key == "content-security-policy" && value == "sandbox")
    );
}

// ---------------------------------------------------------------------------
// Hostile servers
// ---------------------------------------------------------------------------

/// Bind a scripted fake that answers every path the same way.
async fn serve_fake(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("fake binds");
    let address = listener.local_addr().expect("fake has an address");
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{address}"), task)
}

fn every_source(base_url: &str) -> [(&'static str, RemoteHandle); 3] {
    [
        ("jellyfin", jellyfin_handle(base_url)),
        ("navidrome", navidrome_handle(base_url, None)),
        ("plex", plex_handle(base_url, Vec::new())),
    ]
}

/// Answers past the read caps are refused on every source:
/// - an image that declares a length over the cap is no image, and one
///   exactly at the cap still loads;
/// - an image with no declared length that streams past the cap is refused
///   as soon as it crosses it, so most of the body is never read;
/// - an API answer that declares a length over the cap is an upstream
///   error before any of it is read (the session poller makes this call on
///   a timer).
#[tokio::test]
async fn answers_over_the_cap_are_refused() {
    use axum::http::header::CONTENT_TYPE;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    // An image declaring a length over the cap.
    let serve = |bytes: usize| {
        Router::new()
            .fallback(move || async move { ([(CONTENT_TYPE, "image/jpeg")], vec![0u8; bytes]) })
    };
    let (too_big, big_task) = serve_fake(serve(remotes::transport::MAX_IMAGE_BYTES + 1)).await;
    for (source, handle) in every_source(&too_big) {
        let outcome = handle.image_bytes("any", 300).await;
        assert!(
            matches!(outcome, Err(AdapterError::NotFound)),
            "{source} kept an oversized image: {:?}",
            outcome.map(|(bytes, _)| bytes.len())
        );
    }
    big_task.abort();

    let (at_cap, cap_task) = serve_fake(serve(remotes::transport::MAX_IMAGE_BYTES)).await;
    for (source, handle) in every_source(&at_cap) {
        let (bytes, content_type) = handle.image_bytes("any", 300).await.expect("image loads");
        assert_eq!(
            bytes.len(),
            remotes::transport::MAX_IMAGE_BYTES,
            "{source} at the cap"
        );
        assert_eq!(content_type, "image/jpeg", "{source} at the cap");
    }
    cap_task.abort();

    // An image with no declared length streaming past the cap.
    const CHUNK: usize = 64 * 1024;
    const TOTAL: usize = remotes::transport::MAX_IMAGE_BYTES * 4;

    /// The bytes one answer handed out, reported when its body is dropped:
    /// the server has stopped sending, so the count is final.
    struct Sent {
        bytes: usize,
        report: tokio::sync::mpsc::UnboundedSender<usize>,
    }
    impl Drop for Sent {
        fn drop(&mut self) {
            let _ = self.report.send(self.bytes);
        }
    }

    for source in ["jellyfin", "navidrome", "plex"] {
        let (report, mut reports) = tokio::sync::mpsc::unbounded_channel();
        let app = Router::new().fallback(move || {
            let sent = Sent {
                bytes: 0,
                report: report.clone(),
            };
            async move {
                let chunks = futures_util::stream::unfold(sent, |mut sent| async move {
                    (sent.bytes < TOTAL).then(|| {
                        sent.bytes += CHUNK;
                        (Ok::<_, std::io::Error>(vec![0u8; CHUNK]), sent)
                    })
                });
                Body::from_stream(chunks)
            }
        });
        let (base_url, task) = serve_fake(app).await;
        let handle = every_source(&base_url)
            .into_iter()
            .find_map(|(name, handle)| (name == source).then_some(handle))
            .expect("a source by that name");
        let outcome = handle.image_bytes("any", 300).await;
        assert!(
            matches!(outcome, Err(AdapterError::NotFound)),
            "{source} kept an endless image: {:?}",
            outcome.map(|(bytes, _)| bytes.len())
        );
        // The server notices the dropped connection in its own time; wait
        // for that rather than reading a count it may still be adding to.
        let sent = tokio::time::timeout(crate::common::PATIENCE, reports.recv())
            .await
            .expect("the server stops sending")
            .expect("the answer reports its bytes");
        assert!(sent < TOTAL / 2, "{source} read most of the oversized body");
        task.abort();
    }

    // An API answer declaring a length over the cap.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("fake binds");
    let base_url = format!(
        "http://{}",
        listener.local_addr().expect("fake has an address")
    );
    let task = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut request = [0u8; 4096];
                let _ = socket.read(&mut request).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{{",
                    remotes::transport::MAX_API_BYTES + 1
                );
                let _ = socket.write_all(head.as_bytes()).await;
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            });
        }
    });
    for (source, handle) in every_source(&base_url) {
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), handle.sessions())
            .await
            .map(|outcome| outcome.map(|_| ()));
        assert!(
            matches!(outcome, Ok(Err(AdapterError::Api(_)))),
            "{source} waited for an oversized answer: {outcome:?}"
        );
    }
    task.abort();
}

/// Navidrome's Last.fm link and image address reach the browser as a link
/// and an image source, so anything that is not a web address comes out
/// absent.
#[tokio::test]
async fn navidrome_links_are_dropped_unless_they_are_web_addresses() {
    let info_with = |link: &'static str| {
        Router::new().fallback(move || async move {
            axum::Json(serde_json::json!({"subsonic-response": {
                "status": "ok",
                "version": "1.16.1",
                "artistInfo2": {"biography": "bio", "lastFmUrl": link, "largeImageUrl": link},
                "albumInfo": {"notes": "notes", "lastFmUrl": link, "largeImageUrl": link},
            }}))
        })
    };
    for (link, expected) in [
        ("javascript:alert(1)", ""),
        ("  JavaScript:alert(1)", ""),
        ("data:text/html,<script>alert(1)</script>", ""),
        ("/music/Artist", ""),
        ("//www.last.fm/music/Artist", ""),
        ("https:/music/Artist", "https://music/Artist"),
        (
            "ht\ttps:\\\\www.last.fm\\music",
            "https://www.last.fm/music",
        ),
        (
            "https://www.last.fm/music/Artist",
            "https://www.last.fm/music/Artist",
        ),
    ] {
        let (base_url, task) = serve_fake(info_with(link)).await;
        let handle = navidrome_handle(&base_url, None);
        let artist = handle.artist_info("ar-1").await.expect("artist info");
        let album = handle.album_info("al-1").await.expect("album info");
        assert_eq!(artist.lastfm_url, expected, "artist link {link:?}");
        assert_eq!(album.lastfm_url, expected, "album link {link:?}");
        assert_eq!(artist.image_url, expected, "artist image {link:?}");
        assert_eq!(album.image_url, expected, "album image {link:?}");
        assert_eq!(artist.biography, "bio");
        task.abort();
    }
}

/// The image route never relays a page: a server that answers an image id
/// with markup or SVG gets the fixed 404, and none of its body goes out.
#[tokio::test]
async fn routes_refuse_image_answers_that_are_not_images() {
    use axum::http::header::CONTENT_TYPE;
    const PAGE: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>";
    for content_type in ["text/html", "image/svg+xml", "IMAGE/SVG+XML; charset=utf-8"] {
        let (base_url, task) = serve_fake(
            Router::new().fallback(move || async move { ([(CONTENT_TYPE, content_type)], PAGE) }),
        )
        .await;
        let rig = Rig::open("remotes-image-pages").await;
        rig.jellyfin(&base_url, JELLYFIN_KEY, "jf-user-1").await;
        rig.plex(&base_url, PLEX_TOKEN).await;
        let app = rig.app();
        for source in ["jellyfin", "plex"] {
            let (status, headers, bytes) =
                get_bytes(app.clone(), &format!("/api/v3/remotes/{source}/images/any")).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{source} {content_type}");
            let body = String::from_utf8_lossy(&bytes);
            assert!(!body.contains("script"), "{source} relayed {body}");
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes)
                    .ok()
                    .as_ref()
                    .map(error_code),
                Some("NOT_FOUND")
            );
            assert!(
                headers
                    .iter()
                    .any(|(key, value)| key == "content-type" && value == "application/json")
            );
        }
        task.abort();
    }
}

/// Plex paths stay on their own server.
/// - A playlist cover path comes from the server and is joined onto the
///   server's address. One that would turn that address into another host
///   (`@host/x` makes the real host the username) is no image, and nothing
///   is sent to the other host.
/// - A part key comes from the listener's stream address and a cover path
///   from the server. Neither may walk out of its own folder to another
///   Plex path, however the dots are spelled: nothing is sent for such a
///   value, and an ordinary key still goes to its part.
#[tokio::test]
async fn plex_paths_stay_on_their_server() {
    use axum::response::IntoResponse as _;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // A cover path pointing at another host.
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let (other, other_task) = serve_fake(Router::new().fallback(move || {
        counter.fetch_add(1, Ordering::SeqCst);
        async {
            (
                [(axum::http::header::CONTENT_TYPE, "image/jpeg")],
                vec![0xFFu8, 0xD8],
            )
        }
    }))
    .await;
    let other_host = other.trim_start_matches("http://").to_owned();

    for composite in [
        format!("@{other_host}/x"),
        format!("//{other_host}/x"),
        format!("{other}/x"),
        format!("/\\{other_host}/x"),
        "/playlists/../x".to_owned(),
    ] {
        let listed = composite.clone();
        let (base_url, task) = serve_fake(Router::new().fallback(move || {
            let listed = listed.clone();
            async move {
                axum::Json(serde_json::json!({"MediaContainer": {"Metadata": [{
                    "ratingKey": "pl-1", "title": "Mix", "playlistType": "audio",
                    "composite": listed,
                }]}}))
            }
        }))
        .await;
        let outcome = plex_handle(&base_url, Vec::new())
            .playlist_cover_bytes("pl-1", 300)
            .await;
        assert!(
            matches!(outcome, Err(AdapterError::NotFound)),
            "{composite:?} was fetched: {:?}",
            outcome.map(|(bytes, kind)| (bytes.len(), kind))
        );
        task.abort();
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0, "another host was asked");
    other_task.abort();

    // Keys and cover paths walking to other Plex paths.
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let log = seen.clone();
    let listed = Arc::new(std::sync::Mutex::new(String::new()));
    let composite = listed.clone();
    let (base_url, task) = serve_fake(Router::new().fallback(move |request: Request<Body>| {
        let path = request.uri().path().to_owned();
        let composite = composite.lock().expect("lock").clone();
        log.lock().expect("lock").push(path.clone());
        async move {
            if path == "/playlists" {
                axum::Json(serde_json::json!({"MediaContainer": {"Metadata": [{
                    "ratingKey": "pl-1", "title": "Mix", "playlistType": "audio",
                    "composite": composite,
                }]}}))
                .into_response()
            } else {
                (
                    [(axum::http::header::CONTENT_TYPE, "image/jpeg")],
                    vec![0xFFu8, 0xD8],
                )
                    .into_response()
            }
        }
    }))
    .await;
    let handle = plex_handle(&base_url, Vec::new());
    let client = http_client();
    let take_seen = || std::mem::take(&mut *seen.lock().expect("lock"));

    let request = handle
        .audio_request("library/parts/7/1700000000/file.flac")
        .expect("an ordinary key builds");
    client.execute(request).await.expect("fake answers");
    assert_eq!(take_seen(), ["/library/parts/7/1700000000/file.flac"]);

    let long_key = format!("library/parts/{}/file.flac", "7".repeat(4000));
    for key in [
        "library/parts/%2e%2e/%2e%2e/status/sessions",
        "library/parts/.%2E/%2e./status/sessions",
        "library/parts/%252e%252e/%252e%252e/status/sessions",
        "library/parts/..%2f..%2fstatus/sessions",
        "library/parts/..\\..\\status/sessions",
        "library/parts/7/file.flac?X-Plex-Token=other",
        "library/parts/7/file.flac#x",
        long_key.as_str(),
    ] {
        match handle.audio_request(key) {
            Err(AdapterError::Unsupported(_)) => {}
            Err(other) => panic!("{key:?} failed as {other:?}"),
            Ok(request) => {
                let sent_to = request.url().path().to_owned();
                panic!("{key:?} would be sent to {sent_to}");
            }
        }
    }

    "/playlists/pl-1/composite/1700000000".clone_into(&mut listed.lock().expect("lock"));
    handle
        .playlist_cover_bytes("pl-1", 300)
        .await
        .expect("an ordinary cover loads");
    assert_eq!(
        take_seen(),
        ["/playlists", "/playlists/pl-1/composite/1700000000"]
    );
    for path in [
        "/playlists/%2e%2e/%2e%2e/status/sessions",
        "/playlists/%252e%252e/%252e%252e/status/sessions",
        "/playlists/pl-1/composite?X-Plex-Token=other",
    ] {
        path.clone_into(&mut listed.lock().expect("lock"));
        let outcome = handle.playlist_cover_bytes("pl-1", 300).await;
        assert!(
            matches!(outcome, Err(AdapterError::NotFound)),
            "{path:?} was fetched: {:?}",
            outcome.map(|(bytes, kind)| (bytes.len(), kind))
        );
        assert_eq!(take_seen(), ["/playlists"], "{path:?} reached Plex");
    }
    task.abort();
}

/// Ids in a request are the listener's to choose, and Plex and Jellyfin
/// take them as part of the path. One that is not a plain id (it could
/// walk to another path, or add a query) sends nothing and reads as not
/// found, on browse, image and stream calls alike; a plain id reaches
/// exactly its own path, and a genre name travels as one path segment.
#[tokio::test]
async fn request_ids_cannot_steer_plex_or_jellyfin_calls() {
    use remotes::jellyfin::MixSeed;
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let log = seen.clone();
    let (base_url, task) = serve_fake(Router::new().fallback(move |request: Request<Body>| {
        let asked = request
            .uri()
            .path_and_query()
            .map(|full| full.as_str().to_owned())
            .unwrap_or_default();
        log.lock().expect("lock").push(asked);
        async { StatusCode::NOT_FOUND }
    }))
    .await;
    let take_seen = || std::mem::take(&mut *seen.lock().expect("lock"));
    let paths = |seen: Vec<String>| -> Vec<String> {
        seen.into_iter()
            .map(|asked| asked.split('?').next().unwrap_or_default().to_owned())
            .collect()
    };
    let client = http_client();
    let plex = plex_handle(&base_url, Vec::new());
    let jellyfin = jellyfin_handle(&base_url);
    let jellyfin_adapter = JellyfinAdapter::new(
        http_client(),
        base_url.clone(),
        JELLYFIN_KEY.to_owned(),
        "jf-user-1".to_owned(),
    );

    let long_id = "7".repeat(600);
    for id in [
        "../Users",
        "..",
        "12/children",
        "12?X-Plex-Token=other",
        "12#x",
        "%2e%2e",
        "",
        long_id.as_str(),
    ] {
        for (source, handle) in [("plex", &plex), ("jellyfin", &jellyfin)] {
            let refused = [
                handle.album_detail(id).await.err(),
                handle.album_tracks(id).await.err(),
                handle.artist_detail(id).await.err(),
                handle.playlist_detail(id).await.err(),
                handle.image_bytes(id, 300).await.err(),
                handle.playlist_cover_bytes(id, 300).await.err(),
            ];
            assert!(
                refused
                    .iter()
                    .all(|outcome| *outcome == Some(AdapterError::NotFound)),
                "{source} took the id {id:?}: {refused:?}"
            );
        }
        let refused = [
            jellyfin_adapter.lyrics(id).await.err(),
            jellyfin_adapter.similar(id, 10).await.err(),
            jellyfin_adapter
                .mix(&MixSeed::Item(id.to_owned()), 10)
                .await
                .err(),
            jellyfin_adapter
                .mix(&MixSeed::Artist(id.to_owned()), 10)
                .await
                .err(),
        ];
        assert!(
            refused
                .iter()
                .all(|outcome| *outcome == Some(AdapterError::NotFound)),
            "jellyfin took the id {id:?}: {refused:?}"
        );
        for (source, key) in [
            ("jellyfin", id.to_owned()),
            ("plex", format!("library/parts/{id}/file.flac")),
        ] {
            // A Plex part key is a path by nature, so a slash alone is fine.
            if source == "plex" && id == "12/children" {
                continue;
            }
            let handle = if source == "plex" { &plex } else { &jellyfin };
            match handle.audio_request(&key) {
                Err(AdapterError::Unsupported(_)) => {}
                Err(other) => panic!("{source} stream key {key:?} failed as {other:?}"),
                Ok(request) => panic!(
                    "{source} stream key {key:?} would be sent to {}",
                    request.url().path()
                ),
            }
        }
        assert_eq!(take_seen(), Vec::<String>::new(), "{id:?} reached a server");
    }
    for genre in ["..", "."] {
        let outcome = jellyfin_adapter
            .mix(&MixSeed::Genre(genre.to_owned()), 10)
            .await;
        assert_eq!(outcome.err(), Some(AdapterError::NotFound), "{genre:?}");
    }
    assert_eq!(take_seen(), Vec::<String>::new());

    let _ = plex.album_detail("12").await;
    let _ = plex.album_tracks("12").await;
    let _ = plex.playlist_detail("12").await;
    let _ = plex.image_bytes("12", 300).await;
    assert_eq!(
        paths(take_seen()),
        [
            "/library/metadata/12",
            "/library/metadata/12/children",
            "/playlists",
            "/library/metadata/12/thumb",
        ]
    );
    let id = "0123456789abcdef0123456789abcdef";
    let dashed = "01234567-89ab-cdef-0123-456789abcdef";
    let _ = jellyfin.album_detail(id).await;
    let _ = jellyfin.playlist_detail(dashed).await;
    let _ = jellyfin.image_bytes(id, 300).await;
    let _ = jellyfin_adapter.lyrics(id).await;
    let _ = jellyfin_adapter.similar(id, 10).await;
    let _ = jellyfin_adapter
        .mix(&MixSeed::Genre("Rock/Pop? 100%#1".to_owned()), 10)
        .await;
    let request = jellyfin.audio_request(id).expect("a plain id builds");
    let _ = client.execute(request).await;
    assert_eq!(
        paths(take_seen()),
        [
            format!("/Items/{id}"),
            format!("/Items/{dashed}"),
            format!("/Items/{id}/Images/Primary"),
            format!("/Audio/{id}/Lyrics"),
            format!("/Items/{id}/Similar"),
            "/MusicGenres/Rock%2FPop%3F%20100%25%231/InstantMix".to_owned(),
            format!("/Audio/{id}/stream"),
        ]
    );
    task.abort();
}

/// A media server's token rides in a header or the query, so a redirect
/// to another address is never followed: neither the settings Test of each
/// server nor a browse over the saved connection sends anything where it
/// points, and the Test says to set the URL the server answers on. Each
/// redirect carries the request's own query, Navidrome's token included.
/// The app is built through its own wiring.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_redirect_takes_no_media_token_elsewhere() {
    use axum::http::{Uri, header};
    use droppedneedle_testkit::scripted::ScriptedStatuses;
    use serde_json::json;

    let app = crate::common::TestApp::start("media-redirect").await;
    let admin = app.login_admin().await;
    let admin = [("authorization", admin.as_str())];
    let elsewhere = ScriptedStatuses::default();
    let (target, _elsewhere) = serve_fake(elsewhere.layer(Router::new())).await;
    let asked = ScriptedStatuses::default();
    let (origin, _origin) = serve_fake(asked.layer(Router::new().fallback(move |uri: Uri| {
        let location = format!("{target}{uri}");
        async move { (StatusCode::FOUND, [(header::LOCATION, location)]) }
    })))
    .await;

    let servers = [
        (
            "jellyfin",
            json!({
                "jellyfin_url": origin,
                "api_key": JELLYFIN_KEY,
                "user_id": "jf-user",
                "enabled": true,
            }),
        ),
        (
            "navidrome",
            json!({
                "navidrome_url": origin,
                "username": NAVIDROME_USER,
                "password": "pw",
                "enabled": true,
            }),
        ),
        (
            "plex",
            json!({"plex_url": origin, "plex_token": PLEX_TOKEN, "enabled": true}),
        ),
    ];
    for (source, settings) in servers {
        let (status, verdict) = app
            .call(
                "POST",
                &format!("/api/v3/settings/{source}/verify"),
                &admin,
                Some(settings.clone()),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{source}: {verdict}");
        assert_eq!(elsewhere.requests(), 0, "{source}'s Test went elsewhere");
        let passed = verdict.get("valid").or_else(|| verdict.get("success"));
        assert_eq!(passed, Some(&Value::Bool(false)), "{source}: {verdict}");
        let message = verdict["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("redirect") && message.contains("address it answers on"),
            "{source}: {message}"
        );

        let (status, body) = app
            .call(
                "PUT",
                &format!("/api/v3/settings/{source}"),
                &admin,
                Some(settings),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{source}: {body}");
        asked.reset();
        let (status, body) = app
            .call(
                "GET",
                &format!("/api/v3/remotes/{source}/albums"),
                &admin,
                None,
            )
            .await;
        assert!(!status.is_success(), "{source}: {status} {body}");
        assert!(asked.requests() > 0, "{source}'s browse asked nobody");
        assert_eq!(elsewhere.requests(), 0, "{source}'s browse went elsewhere");
    }
    app.stop().await;
}

#[tokio::test]
async fn recent_albums_paginates_with_offset_cursor() {
    let plex = serve_plex().await.expect("mock serves");
    let rig = Rig::open("remotes-recent-page").await;
    rig.plex(&plex.base_url, PLEX_TOKEN).await;
    let app = rig.app();

    let (status, p1) = get_json(app.clone(), "/api/v3/remotes/plex/recent?limit=1").await;
    assert_eq!(status, StatusCode::OK, "{p1}");
    assert_eq!(p1["items"].as_array().map(Vec::len), Some(1), "{p1}");
    let first_id = p1["items"][0]["id"].as_str().unwrap().to_owned();
    let cursor = p1["next_cursor"]
        .as_str()
        .expect("plex mock has >1 recent album so next_cursor is present");

    let (status, p2) = get_json(
        app.clone(),
        &format!("/api/v3/remotes/plex/recent?limit=1&cursor={cursor}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{p2}");
    assert_eq!(p2["items"].as_array().map(Vec::len), Some(1), "{p2}");
    assert_ne!(
        p2["items"][0]["id"].as_str().unwrap(),
        first_id,
        "second page advances past first album"
    );

    let (bad_status, bad_body) =
        get_json(app, "/api/v3/remotes/plex/recent?cursor=!!!bad!!!").await;
    assert_eq!(bad_status, StatusCode::BAD_REQUEST, "{bad_body}");
}
