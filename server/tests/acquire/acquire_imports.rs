//! Imports and acquisition health.
//!
//! Coverage of the Lidarr read-only import (monitored artists
//! become follows), the Spotify OAuth/playlist import plus settings rows,
//! the Spotify import jobs, and whether music can be acquired. Every test runs against the
//! in-repo loopback mocks or scripted probes; nothing touches a live
//! Lidarr, Spotify, slskd, SABnzbd, or indexer. The Spotify import runs on
//! the production stores over the rig's database and settings.

use crate::common::Probe;
use crate::common::auth::{AuthRig, test_principal, with_test_principal};
use droppedneedle_acquire::imports;

use std::sync::Arc;
use std::time::Duration;

use crate::common::acquire::FixedAlbums;
use crate::common::bundles::{idle_host, quiet_ticks};
use axum::Router;
use axum::body::Body;
use axum::http::header::{CACHE_CONTROL, COOKIE, LOCATION, PRAGMA, SET_COOKIE};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::response::Response;
use droppedneedle_acquire::clients::LiveClients;
use droppedneedle_acquire::db::AcquireDb;
use droppedneedle_acquire::downloads::journal::Journal;
use droppedneedle_acquire::downloads::worker::WorkerSettings;
use droppedneedle_acquire::follows::Follows;
use droppedneedle_acquire::imports::jobs::{ImportFailureReason, ImportState};
use droppedneedle_acquire::imports::saved_albums::SavedAlbumsFiling;
use droppedneedle_acquire::probes::{LiveProbes, ProbeCache, refresh_probes};
use droppedneedle_acquire::readiness::SourceReadiness;
use droppedneedle_acquire::settings::{ConfigLidarrSettings, ConfigSpotifySettings};
use droppedneedle_acquire::target::Targets;
use droppedneedle_acquire::test_support::imports_router;
use droppedneedle_acquire::wiring::ClientLives;
use droppedneedle_auth::session::stated::StatedAddresses;
use droppedneedle_auth::session::tokens::hash_token;
use droppedneedle_auth::users::roles::{Role, SessionKind};
use droppedneedle_catalog::collections::db::CollectionsDb;
use droppedneedle_catalog::collections::models::PlaylistTrack;
use droppedneedle_catalog::collections::store::PlaylistStore;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::Db;
use droppedneedle_kernel::jobs::BoxFuture;
use droppedneedle_kernel::jobs::queue::{
    Handlers, JobCtx, JobHandler, JobQueue, Outcome, State, start_runners,
};
use droppedneedle_kernel::runtime_config::Secret;
use droppedneedle_kernel::runtime_config::secret_sections::SpotifySettings as SpotifySection;
use droppedneedle_kernel::runtime_config::secret_sections::{
    DownloadClients, LidarrImportConnection, SabnzbdConnection, SlskdConnection,
};
use droppedneedle_kernel::runtime_config::sections::{
    MbSourceMode, MusicBrainzSettings, PublicAddress,
};
use droppedneedle_plugins::host::PluginHost;
use droppedneedle_providers::images::check_spotify_cover_url;
use droppedneedle_providers::spotify::TokenGrant;
use droppedneedle_providers::{ProviderEndpoints, Providers, RequestPriority, ReqwestWire};
use droppedneedle_testkit::imports::{
    LIDARR_KEY, LIDARR_MBID_ALL, LIDARR_MBID_NONE, MockRecorder, SPOTIFY_LIKED_DEFAULT,
    SPOTIFY_PLAYLIST_NO_TRACK_ID, SPOTIFY_PLAYLIST_NOT_JOINED, SPOTIFY_REFRESH, SPOTIFY_SCOPES,
    SPOTIFY_TOKEN, SPOTIFY_USER_ID, serve_lidarr, serve_spotify,
};
use droppedneedle_testkit::musicbrainz::MockMusicBrainz;
use droppedneedle_testkit::slskd::{MOCK_API_KEY, MockSlskd};
use imports::handlers::ImportsDeps;
use imports::jobs::{KIND, RATE_LIMITED, SPEC, SpotifyImportJobs, SpotifyImports, import_job_key};
use imports::lidarr::LidarrClient;
use imports::models::{LidarrConnectionSettings, SpotifySettings};
use imports::spotify::{ImportedTrack, SpotifyImportService};
use imports::spotify_albums::{AlbumResolver, FileAlbum, FileSong, FoundAlbum, SpotifyAlbum};
use imports::spotify_client::SpotifyClient;
use imports::spotify_oauth::{PendingAuth, SPOTIFY_CALLBACK_PATH, SpotifyConnection};
use imports::spotify_store::{
    CollectionsPlaylistBridge, SpotifyAlbumOverrides, SqliteSpotifyLinks, SqliteSpotifyStates,
};
use serde_json::{Value, json};
use tower::ServiceExt as _;

/// The shared providers over the real wire, with Spotify at the given
/// loopback mocks and every other provider closed.
fn providers_at(
    platform: &droppedneedle_kernel::platform::Platform,
    api_base: &str,
    accounts_base: &str,
    cover_cdn: Option<&str>,
) -> Providers {
    Providers::unpaced_at(
        Arc::new(ReqwestWire::new(&platform.http)),
        ProviderEndpoints {
            spotify_api: api_base.to_owned(),
            spotify_accounts: accounts_base.to_owned(),
            spotify_cover_cdn: cover_cdn.map(str::to_owned),
            ..ProviderEndpoints::closed()
        },
    )
}

/// Fully wired module bundle for tests: the Spotify import on the
/// production stores over the auth rig's database and settings, Lidarr on
/// the rig's follows and settings, health on the live probes over the
/// rig's settings.
#[allow(dead_code)]
struct Rig {
    deps: ImportsDeps,
    spotify_links: Arc<SqliteSpotifyLinks>,
    playlists: PlaylistStore,
    clients: Arc<LiveClients>,
    probe_cache: Arc<ProbeCache>,
    worker_settings: Arc<WorkerSettings>,
    plugins: Arc<PluginHost>,
    db: Db,
}

impl Rig {
    /// One probe pass over the saved settings, as the refresh loop runs it.
    async fn refresh_probes(&self) {
        refresh_probes(&self.probe_cache, &self.clients.current().probe_inputs).await;
    }
}

/// The release group the MusicBrainz mock proves _Neon Meridian_ is.
const NEON_MERIDIAN_GROUP: &str = "5907a1b0-0000-4000-8000-000000000b01";

fn rig_for(auth: &AuthRig, api_base: &str, accounts_base: &str, cover_cdn: Option<&str>) -> Rig {
    rig_with(auth, api_base, accounts_base, cover_cdn, None, None)
}

/// [`rig_for`] with plugins (a host that launches nothing when none is
/// given), and with the import job reading its Spotify app settings from
/// `job_settings` instead of the routes' store.
fn rig_with(
    auth: &AuthRig,
    api_base: &str,
    accounts_base: &str,
    cover_cdn: Option<&str>,
    plugins: Option<Arc<PluginHost>>,
    job_settings: Option<Arc<droppedneedle_kernel::runtime_config::ConfigStore>>,
) -> Rig {
    let platform = &auth.platform;
    let db = AcquireDb::new(platform.db.clone(), platform.clock.clone());
    let playlists = PlaylistStore::new(CollectionsDb::new(
        platform.db.clone(),
        platform.clock.clone(),
    ));
    let lidarr_settings = Arc::new(ConfigLidarrSettings::new(platform.settings.clone()));
    let follows = Follows::new(db.clone(), platform.events.clone());
    let spotify_settings = Arc::new(ConfigSpotifySettings::new(platform.settings.clone()));
    let spotify_states = Arc::new(SqliteSpotifyStates::new(db.clone()));
    let spotify_links = Arc::new(SqliteSpotifyLinks::new(db.clone(), platform.crypto.clone()));
    let spotify_playlists = Arc::new(CollectionsPlaylistBridge::new(
        playlists.clone(),
        db.clone(),
    ));
    let providers = providers_at(platform, api_base, accounts_base, cover_cdn);
    let resolver = Arc::new(AlbumResolver::new(&providers, platform.settings.live()));
    let spotify_client = SpotifyClient::new(&providers);
    let queue = JobQueue::new(platform.db.clone(), platform.clock.clone());
    let syncs = droppedneedle_acquire::spotify_sync::store::SyncStore::new(
        platform.db.clone(),
        platform.clock.clone(),
        queue.clone(),
    );
    let spotify_album_overrides = SpotifyAlbumOverrides::new(db.clone());
    let service = Arc::new(SpotifyImportService::new(
        spotify_client.clone(),
        job_settings.map_or_else(
            || spotify_settings.clone(),
            |store| Arc::new(ConfigSpotifySettings::new(store)),
        ),
        spotify_links.clone(),
        spotify_playlists.clone(),
        resolver.clone(),
        syncs.clone(),
        spotify_album_overrides.clone(),
    ));
    let import_jobs = SpotifyImportJobs::new(
        service,
        saved_albums_filing(auth),
        follows.clone(),
        platform.events.clone(),
    );
    let spotify_imports = SpotifyImports::new(platform.db.clone(), queue.clone());
    let journal = Arc::new(Journal::new(db, quiet_ticks()));
    let plugins = plugins.unwrap_or_else(|| {
        idle_host(
            platform,
            crate::common::library::library_core(platform, queue.clone()),
        )
    });
    let clients = Arc::new(LiveClients::new(
        platform.http.no_redirect().clone(),
        platform.http.same_host_redirects().clone(),
        platform.http.public_no_redirect().clone(),
        droppedneedle_providers::Providers::closed().newznab,
        ClientLives::new(&platform.settings),
        platform.config.slskd_downloads_path.clone(),
        journal.clone(),
        Arc::new(Targets::new(
            journal,
            Arc::new(FixedAlbums::default()),
            crate::common::bundles::offline_catalog(&platform.db, auth.deps.clone()),
        )),
        plugins.clone(),
        droppedneedle_acquire::test_support::deemix_wiring(
            &platform.settings,
            platform.clock.clone(),
        )
        .expect("deemix wiring"),
    ));
    let probe_cache = Arc::new(ProbeCache::new(clients.clone()));
    let probes = Arc::new(LiveProbes::new(probe_cache.clone()));
    let worker_settings = Arc::new(WorkerSettings::new(&platform.settings, clients.clone()));
    let deps = ImportsDeps {
        lidarr: LidarrClient::new(platform.http.same_host_redirects().clone()),
        lidarr_settings,
        follows,
        spotify: spotify_client,
        spotify_settings,
        spotify_states,
        spotify_links: spotify_links.clone(),
        spotify_playlists,
        resolver,
        spotify_album_overrides,
        spotify_imports,
        syncs,
        probes,
        base_path: String::new(),
        trusted_proxies: Default::default(),
        stated: StatedAddresses::new(platform.settings.live()),
    };
    start_runners(
        &queue,
        &platform.supervisor,
        Handlers::default().with(SPEC, Arc::new(import_jobs)),
    )
    .expect("import runner starts");
    Rig {
        deps,
        spotify_links,
        playlists,
        clients,
        probe_cache,
        worker_settings,
        plugins,
        db: platform.db.clone(),
    }
}

/// Saved albums filed through a production acquisition bundle of `auth`'s
/// platform.
fn saved_albums_filing(auth: &AuthRig) -> Arc<SavedAlbumsFiling> {
    let platform = &auth.platform;
    let (library, _) = crate::common::library::library_at(platform);
    let collections = crate::common::bundles::collections_at(platform);
    let requests = crate::common::bundles::acquire_at(
        platform,
        auth.deps.clone(),
        &library,
        &collections.stores,
    )
    .requests;
    Arc::new(SavedAlbumsFiling::new(
        requests,
        collections.stores.favorites.clone(),
    ))
}

/// The rows on one of the user's playlists, in order.
async fn playlist_rows(
    playlists: &PlaylistStore,
    user_id: &str,
    playlist_id: &str,
) -> Vec<PlaylistTrack> {
    playlists
        .owned_by(user_id)
        .tracks(playlist_id)
        .await
        .expect("rows read")
}

/// The row ids on one of the user's playlists, in order.
async fn track_ids(playlists: &PlaylistStore, user_id: &str, playlist_id: &str) -> Vec<String> {
    playlist_rows(playlists, user_id, playlist_id)
        .await
        .into_iter()
        .map(|row| row.id)
        .collect()
}

fn authed_app(deps: ImportsDeps, user_id: &str, role: Role) -> Router {
    let principal = test_principal(user_id, role, "sess-1", SessionKind::Standard);
    with_test_principal(imports_router(deps), principal)
}

fn anon_app(deps: ImportsDeps) -> Router {
    imports_router(deps)
}

async fn request_json(app: Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.oneshot(request).await.expect("router answers");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body reads");
    let json: Value = serde_json::from_slice(&bytes).expect("body is json");
    (status, json)
}

async fn get_json(app: Router, path: &str) -> (StatusCode, Value) {
    request_json(
        app,
        Request::get(path)
            .header("host", "app.test")
            .body(Body::empty())
            .expect("request builds"),
    )
    .await
}

async fn post_json(app: Router, path: &str, payload: Value) -> (StatusCode, Value) {
    request_json(
        app,
        Request::post(path)
            .header("host", "app.test")
            .header("content-type", "application/json")
            .body(Body::from(payload.to_string()))
            .expect("request builds"),
    )
    .await
}

async fn put_json(app: Router, path: &str, payload: Value) -> (StatusCode, Value) {
    request_json(
        app,
        Request::put(path)
            .header("host", "app.test")
            .header("content-type", "application/json")
            .body(Body::from(payload.to_string()))
            .expect("request builds"),
    )
    .await
}

/// Save the Lidarr connection to the mock in the rig's settings.
async fn seed_lidarr(auth: &AuthRig, base_url: &str) {
    auth.platform
        .settings
        .save_secret(LidarrImportConnection {
            url: base_url.to_owned(),
            api_key: Secret::new(LIDARR_KEY.to_owned()),
        })
        .await
        .expect("lidarr settings save");
}

async fn seed_rig() -> (AuthRig, String, String) {
    let rig = AuthRig::new("imports").await;
    let admin = rig.seed_user("root", Role::Admin).await;
    let user = rig.seed_user("ada", Role::User).await;
    (rig, admin.id, user.id)
}

// --- Spotify covers ---

/// A Spotify cover is fetched only from the CDN over https, never through a
/// redirect, and only when the answer is an image.
#[tokio::test]
async fn spotify_covers_come_only_from_the_cdn_as_images() {
    let allowed = |url: &str| check_spotify_cover_url(url, None).is_some();
    assert!(allowed("https://i.scdn.co/image/abc"), "allowlist: the CDN");
    assert!(
        !allowed("http://i.scdn.co/image/abc"),
        "allowlist: plain http"
    );
    assert!(
        !allowed("https://evil.example.com/x.jpg"),
        "allowlist: another host"
    );
    assert!(!allowed("not a url"), "allowlist: not a url");
    // A Spotify answer naming a local service is never fetched.
    assert!(!allowed("http://127.0.0.1:1/x"), "allowlist: loopback");
    assert!(!allowed("https://localhost/x"), "allowlist: localhost");

    let (_, _, covers, _) = serve_spotify().await.expect("mock serves");
    let auth = AuthRig::new("imports").await;
    let providers = providers_at(
        &auth.platform,
        "http://127.0.0.1:1",
        "http://127.0.0.1:1",
        Some(&covers.base_url),
    );
    let client = SpotifyClient::new(&providers);
    let fetch = |url: String| {
        let client = client.clone();
        async move {
            client
                .fetch_cover(&url, RequestPriority::BackgroundSync)
                .await
                .expect("fetch works")
        }
    };

    let direct = format!("{}/covers/neon.jpg", covers.base_url);
    let fetched = fetch(direct).await;
    assert!(fetched.is_some(), "fetch: a direct image");
    assert_eq!(
        fetched.map(|(_, content_type)| content_type).as_deref(),
        Some("image/jpeg"),
        "fetch: a direct image"
    );

    let redirect = format!("{}/covers/redirect.jpg", covers.base_url);
    assert_eq!(fetch(redirect).await, None, "fetch: a redirect");

    let text = format!("{}/covers/not-an-image.jpg", covers.base_url);
    assert_eq!(fetch(text).await, None, "fetch: not an image");
}

// --- Lidarr import tests ---

/// The Lidarr base URL is the user's and can hold a secret of its own (a
/// proxy path, basic-auth userinfo). A dead Lidarr must not put it in
/// the detail the import and the probe log.
#[tokio::test]
async fn lidarr_transport_errors_never_carry_the_url() {
    const MARKER: &str = "MARKERKEY7f3a91";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    drop(listener);
    let base = format!("http://127.0.0.1:{port}/{MARKER}");

    let http = droppedneedle_kernel::http_client::HttpClientFactory::new().expect("http");
    let err = LidarrClient::new(http.same_host_redirects().clone())
        .system_status(&base, "key")
        .await
        .expect_err("refused");
    let shown = format!("{err:?}");
    assert!(shown.contains("Unavailable"), "{shown}");
    assert!(!shown.contains(MARKER), "{shown}");
}

/// Lidarr's key stays on Lidarr's host: a redirect to another host or port
/// is not followed and the Test names it. A base where Lidarr's API isn't
/// says so on Test, and the candidate list answers that sentence as a 409,
/// not a 502.
#[tokio::test]
async fn lidarr_keeps_its_key_on_its_host_and_says_what_failed() {
    let (auth, admin_id, _) = seed_rig().await;
    let (server, recorder) = serve_lidarr().await.expect("mock serves");
    let (elsewhere, elsewhere_calls) = serve_lidarr().await.expect("mock serves");
    let bundle = rig_for(&auth, "http://127.0.0.1:1", "http://127.0.0.1:1", None);
    let test = |url: String| {
        post_json(
            authed_app(bundle.deps.clone(), &admin_id, Role::Admin),
            "/api/v3/acquire/lidarr-import/test",
            json!({"url": url, "api_key": LIDARR_KEY}),
        )
    };
    let port = reqwest::Url::parse(&server.base_url)
        .expect("base parses")
        .port()
        .expect("port");
    // The same server under another host name, and another server.
    for target in [
        format!("http://localhost:{port}/api/v1/system/status"),
        format!("{}/api/v1/system/status", elsewhere.base_url),
    ] {
        recorder.lidarr_statuses().redirect_next(&target);
        let (status, body) = test(server.base_url.clone()).await;
        assert_eq!(status, StatusCode::OK, "{target}: {body}");
        assert_eq!(body["valid"], false, "{target}: {body}");
        let message = body["message"].as_str().unwrap_or_default();
        assert!(message.contains("redirect"), "{target}: {message}");
    }
    assert!(
        recorder.snapshot().lidarr_keys.is_empty(),
        "the key never reached the mock under another name"
    );
    assert_eq!(
        elsewhere_calls.lidarr_statuses().requests(),
        0,
        "no request followed a redirect to another port"
    );

    const NOT_THERE: &str = "Lidarr's API isn't at that address. Check the URL and any URL Base.";
    let wrong = format!("{}/wrong", server.base_url);
    let (status, body) = test(wrong.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["valid"], false, "{body}");
    assert_eq!(body["message"], NOT_THERE, "{body}");

    seed_lidarr(&auth, &wrong).await;
    let (status, body) = get_json(
        authed_app(bundle.deps.clone(), &admin_id, Role::Admin),
        "/api/v3/acquire/lidarr-import/artists",
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "LIDARR_MISCONFIGURED", "{body}");
    assert_eq!(body["error"]["message"], NOT_THERE, "{body}");
}

/// One mock Lidarr: an admin's import follows once and a re-import never
/// re-arms, and Lidarr only ever sees the two read-only GETs with the stored
/// key.
#[tokio::test]
async fn lidarr_import_follows_once_and_reads_only() {
    let (auth, admin_id, _) = seed_rig().await;
    let (server, recorder) = serve_lidarr().await.expect("mock serves");
    let bundle = rig_for(&auth, "http://127.0.0.1:1", "http://127.0.0.1:1", None);
    seed_lidarr(&auth, &server.base_url).await;
    let payload = json!({"selected_mbids": [LIDARR_MBID_ALL, LIDARR_MBID_NONE]});

    let (status, body) = post_json(
        authed_app(bundle.deps.clone(), &admin_id, Role::Admin),
        "/api/v3/acquire/lidarr-import/import",
        payload.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "first import");
    assert_eq!(body["imported"], 2, "first import");
    assert_eq!(body["already_following"], 0, "first import");
    assert_eq!(body["skipped_invalid"], 0, "first import");
    assert_eq!(body["auto_download_enabled"], 1, "first import");

    // Re-import never re-arms or double-counts: disjoint pre-existing subset.
    let (status, body) = post_json(
        authed_app(bundle.deps.clone(), &admin_id, Role::Admin),
        "/api/v3/acquire/lidarr-import/import",
        payload,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "re-import");
    assert_eq!(body["imported"], 0, "re-import");
    assert_eq!(body["already_following"], 2, "re-import");
    assert_eq!(body["auto_download_enabled"], 0, "re-import");

    // Candidates now read as already following.
    let (status, body) = get_json(
        authed_app(bundle.deps.clone(), &admin_id, Role::Admin),
        "/api/v3/acquire/lidarr-import/artists",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "candidates");
    assert_eq!(body["artists"][0]["already_following"], true, "candidates");

    // The connection test is the last call; every call was a read-only GET.
    let _ = post_json(
        authed_app(bundle.deps, &admin_id, Role::Admin),
        "/api/v3/acquire/lidarr-import/test",
        json!({"url": server.base_url, "api_key": LIDARR_KEY}),
    )
    .await;
    let calls = recorder.snapshot();
    assert!(!calls.lidarr_paths.is_empty(), "read-only calls");
    for path in &calls.lidarr_paths {
        assert!(
            path == "/api/v1/system/status" || path == "/api/v1/artist",
            "sanctioned paths only, saw {path}"
        );
    }
    for key in &calls.lidarr_keys {
        assert_eq!(key, LIDARR_KEY, "read-only calls");
    }
}

/// A settings store in `dir` whose `section` was copied in from a
/// `config.json` unvalidated, as `stored`, a shape it does not decode to.
fn unreadable_settings(
    dir: &std::path::Path,
    section: &str,
    stored: Value,
) -> Arc<droppedneedle_kernel::runtime_config::ConfigStore> {
    std::fs::write(
        dir.join("config.json"),
        json!({ section: stored }).to_string(),
    )
    .expect("config.json");
    Arc::new(droppedneedle_acquire::test_support::scratch_settings(dir).expect("settings open"))
}

/// The bespoke Lidarr settings routes. Settings that do not read are never
/// an empty connection: the read, a save and a probe with the stored key
/// answer the settings error and Lidarr is never called. Readable ones
/// normalize the pasted address, mask the key, and a save of the mask
/// keeps the stored key for the probe.
#[tokio::test]
async fn lidarr_settings_mask_keep_and_refuse_when_unreadable() {
    let (auth, admin_id, _) = seed_rig().await;
    let (server, recorder) = serve_lidarr().await.expect("mock serves");
    let bundle = rig_for(&auth, "http://127.0.0.1:1", "http://127.0.0.1:1", None);

    let dir = crate::common::ScratchDir::new("lidarr-unreadable");
    let mut unreadable = bundle.deps.clone();
    unreadable.lidarr_settings = Arc::new(ConfigLidarrSettings::new(unreadable_settings(
        &dir,
        "lidarr_import",
        json!({"url": 7}),
    )));
    let broken = || authed_app(unreadable.clone(), &admin_id, Role::Admin);
    let (status, body) = get_json(broken(), "/api/v3/acquire/lidarr-import/config").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "unreadable read: {body}");
    assert_eq!(body["error"]["code"], "INVALID_INPUT", "unreadable read");
    let (status, _) = put_json(
        broken(),
        "/api/v3/acquire/lidarr-import/config",
        json!({"url": server.base_url, "api_key": "********"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "unreadable save");
    let (status, body) = post_json(
        broken(),
        "/api/v3/acquire/lidarr-import/test",
        json!({"url": server.base_url, "api_key": "********"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "unreadable probe: {body}");
    assert_eq!(body["error"]["code"], "INVALID_INPUT", "unreadable probe");
    assert!(
        recorder.snapshot().lidarr_paths.is_empty(),
        "unreadable: Lidarr is never called"
    );

    let pasted = format!("{}/api/v1", server.base_url);
    let (status, body) = put_json(
        authed_app(bundle.deps.clone(), &admin_id, Role::Admin),
        "/api/v3/acquire/lidarr-import/config",
        json!({"url": pasted, "api_key": LIDARR_KEY}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "save");
    assert_eq!(body["url"], server.base_url, "save normalizes the address");
    assert_eq!(body["api_key"], "********", "save masks the key");

    // Saving the masked sentinel preserves the stored key: the probe still
    // authenticates afterwards.
    let (status, _) = put_json(
        authed_app(bundle.deps.clone(), &admin_id, Role::Admin),
        "/api/v3/acquire/lidarr-import/config",
        json!({"url": server.base_url, "api_key": "********"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "save of the mask");
    let (status, body) = post_json(
        authed_app(bundle.deps, &admin_id, Role::Admin),
        "/api/v3/acquire/lidarr-import/test",
        json!({"url": server.base_url, "api_key": "********"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "probe with the mask");
    assert_eq!(body["valid"], true, "probe with the mask");
}

#[tokio::test]
async fn test_lidarr_refuses_masked_key_on_origin_change() {
    let (auth, admin_id, _) = seed_rig().await;
    let (legit, _legit_rec) = serve_lidarr().await.expect("legit mock serves");
    let (attacker, attacker_rec) = serve_lidarr().await.expect("attacker mock serves");
    let bundle = rig_for(&auth, "http://127.0.0.1:1", "http://127.0.0.1:1", None);

    seed_lidarr(&auth, &legit.base_url).await;

    // Cross-origin probe with masked key (verbatim and padded) must return 400 and never dial attacker.
    for masked in ["********", "  ********  "] {
        let (status, body) = post_json(
            authed_app(bundle.deps.clone(), &admin_id, Role::Admin),
            "/api/v3/acquire/lidarr-import/test",
            json!({"url": attacker.base_url, "api_key": masked}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "lidarr probe: {body}");
        assert_eq!(body["error"]["details"]["field"], "api_key", "{body}");
        let text = body.to_string();
        assert!(!text.contains(LIDARR_KEY), "leaked lidarr key: {text}");
        assert!(
            !text.contains(&attacker.base_url),
            "leaked attacker URL: {text}"
        );
    }
    assert!(
        attacker_rec.snapshot().lidarr_paths.is_empty(),
        "attacker Lidarr listener received exfiltrated probe requests"
    );

    // Cross-origin save with masked key must fail closed 400 and preserve stored URL + key.
    let (status, body) = put_json(
        authed_app(bundle.deps.clone(), &admin_id, Role::Admin),
        "/api/v3/acquire/lidarr-import/config",
        json!({"url": attacker.base_url, "api_key": "********"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "lidarr save: {body}");
    assert_eq!(body["error"]["details"]["field"], "api_key", "{body}");
    let stored = bundle.deps.lidarr_settings.get_raw().expect("stored reads");
    assert_eq!(stored.url, legit.base_url);
    assert_eq!(stored.api_key.expose(), LIDARR_KEY);

    // Same-origin probe with pasted /api/v1 suffix and masked key succeeds.
    let (status, body) = post_json(
        authed_app(bundle.deps, &admin_id, Role::Admin),
        "/api/v3/acquire/lidarr-import/test",
        json!({"url": format!("{}/api/v1", legit.base_url), "api_key": "********"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "same-origin lidarr probe: {body}");
    assert_eq!(body["valid"], true, "{body}");
}

// --- Spotify tests ---

/// The MusicBrainz mock, saved as the rig's MusicBrainz source.
async fn serve_musicbrainz(auth: &AuthRig) -> MockMusicBrainz {
    let mock = MockMusicBrainz::start().await.expect("mock serves");
    auth.config
        .save(MusicBrainzSettings {
            source_mode: MbSourceMode::Mirror,
            selected_source_mode: MbSourceMode::Mirror,
            api_url: mock.base_url(),
            rate_limit: 0.0,
            ..MusicBrainzSettings::default()
        })
        .await
        .expect("source saves");
    mock
}

/// Seed the admin Spotify app via the settings route.
async fn seed_spotify_app(bundle_deps: ImportsDeps, admin_id: &str) {
    let (status, body) = put_json(
        authed_app(bundle_deps, admin_id, Role::Admin),
        "/api/v3/acquire/spotify/settings",
        json!({
            "client_id": "test-client",
            "client_secret": "test-secret",
            "enabled": true,
            "spotify_redirect_origin": "",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["client_id"], "test-client");
    assert_eq!(body["client_secret"], "********");
}

/// Pull the `state` token out of an authorize URL.
fn state_from_auth_url(auth_url: &str) -> String {
    auth_url
        .split('?')
        .nth(1)
        .unwrap_or("")
        .split('&')
        .find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            (key == "state").then(|| value.to_owned())
        })
        .expect("state param present")
}

/// Pull all `Set-Cookie` headers from a response as strings.
fn set_cookie_headers(response: &Response) -> Vec<String> {
    response
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .map(str::to_owned)
        .collect()
}

/// Extract the `name=value` pair from the active (non-clearing) `Set-Cookie` header.
fn active_cookie_pair(set_cookies: &[String]) -> String {
    set_cookies
        .iter()
        .find(|line| !line.contains("Max-Age=0"))
        .and_then(|line| line.split(';').next())
        .expect("active Set-Cookie header present")
        .to_owned()
}

/// Assert `Cache-Control: no-store` and `Pragma: no-cache`.
fn assert_no_store(headers: &HeaderMap) {
    assert_eq!(
        headers.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
        Some("no-store"),
        "expected Cache-Control: no-store"
    );
    assert_eq!(
        headers.get(PRAGMA).and_then(|v| v.to_str().ok()),
        Some("no-cache"),
        "expected Pragma: no-cache"
    );
}

/// Assert the response clears both plain and `__Secure-` Spotify state cookies
/// at `expected_path`.
fn assert_clears_both_spotify_cookies(set_cookies: &[String], expected_path: &str) {
    assert_eq!(
        set_cookies.len(),
        2,
        "expected both plain and __Secure- clears, saw {set_cookies:?}"
    );
    let path_attr = format!("Path={expected_path}");
    assert!(
        set_cookies[0].starts_with("droppedneedle_spotify_state=; HttpOnly; SameSite=Lax; ")
            && !set_cookies[0].contains("Secure")
            && set_cookies[0].contains(&path_attr)
            && set_cookies[0].contains("Max-Age=0"),
        "unexpected plain clear: {}",
        set_cookies[0]
    );
    assert!(
        set_cookies[1]
            .starts_with("__Secure-droppedneedle_spotify_state=; HttpOnly; SameSite=Lax; Secure; ")
            && set_cookies[1].contains(&path_attr)
            && set_cookies[1].contains("Max-Age=0"),
        "unexpected __Secure- clear: {}",
        set_cookies[1]
    );
}

/// Send `request` and decode both JSON body and headers.
async fn request_json_with_headers(
    app: Router,
    request: Request<Body>,
) -> (StatusCode, HeaderMap, Value) {
    let response = app.oneshot(request).await.expect("router answers");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body reads");
    let json: Value = serde_json::from_slice(&bytes).expect("body is json");
    (status, headers, json)
}

/// Count rows currently in `spotify_auth_requests`.
async fn count_spotify_auth_requests(db: &Db) -> i64 {
    db.read("test.spotify_auth_requests.count", |conn| {
        conn.query_row("SELECT COUNT(*) FROM spotify_auth_requests", [], |row| {
            row.get(0)
        })
        .map_err(droppedneedle_kernel::db::DbError::from)
    })
    .await
    .expect("state count reads")
}

/// Start the authorize step for `user_id` over plain HTTP; answers the
/// authorize URL, its state token, the active cookie `name=value`, and all
/// emitted `Set-Cookie` lines.
async fn authorize_with_cookies(
    bundle_deps: ImportsDeps,
    user_id: &str,
) -> (String, String, String, Vec<String>) {
    let response = authed_app(bundle_deps, user_id, Role::User)
        .oneshot(
            Request::post("/api/v3/acquire/spotify/auth/url")
                .header("host", "app.test")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_eq!(response.status(), StatusCode::OK);
    assert_no_store(response.headers());
    let set_cookies = set_cookie_headers(&response);
    let cookie_pair = active_cookie_pair(&set_cookies);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body reads");
    let body: Value = serde_json::from_slice(&bytes).expect("body is json");
    let auth_url = body["auth_url"].as_str().expect("auth url").to_owned();
    // The accounts host is the mock's, so the page is under its address.
    assert!(auth_url.starts_with("http://127.0.0.1:"));
    assert!(auth_url.contains("/authorize?"));
    assert!(auth_url.contains("test-client"));
    let state = state_from_auth_url(&auth_url);
    (auth_url, state, cookie_pair, set_cookies)
}

/// Start the authorize step for `user_id`; answers the authorize URL, its
/// state token, and the binding cookie header pair.
async fn authorize(bundle_deps: ImportsDeps, user_id: &str) -> (String, String, String) {
    let (auth_url, state, cookie_pair, _) = authorize_with_cookies(bundle_deps, user_id).await;
    (auth_url, state, cookie_pair)
}

/// Link `user_id` through the real authorize + callback flow. Authorize
/// must name the URI the mock app lists, as Spotify requires.
async fn link_spotify(bundle_deps: ImportsDeps, recorder: &MockRecorder, user_id: &str) {
    let (auth_url, state, cookie_pair, set_cookies) =
        authorize_with_cookies(bundle_deps.clone(), user_id).await;
    assert_eq!(
        set_cookies.len(),
        2,
        "plain HTTP auth/url sets plain cookie + __Secure- clear: {set_cookies:?}"
    );
    assert!(
        set_cookies[0].starts_with("droppedneedle_spotify_state=")
            && set_cookies[0].contains(
                "HttpOnly; SameSite=Lax; Path=/api/v3/acquire/spotify/auth/callback; Max-Age=600"
            )
            && !set_cookies[0].contains("Secure"),
        "plain cookie line: {}",
        set_cookies[0]
    );
    assert!(
        set_cookies[1].starts_with("__Secure-droppedneedle_spotify_state=;")
            && set_cookies[1]
                .contains("Secure; Path=/api/v3/acquire/spotify/auth/callback; Max-Age=0"),
        "__Secure- clear line: {}",
        set_cookies[1]
    );
    let listed = recorder
        .registered_redirect_uri()
        .replace(':', "%3A")
        .replace('/', "%2F");
    assert!(
        auth_url.contains(&format!("redirect_uri={listed}&")),
        "authorize names an unlisted URI: {auth_url}"
    );
    let callback = format!("{SPOTIFY_CALLBACK_PATH}?code=good-code&state={state}");
    let response = anon_app(bundle_deps)
        .oneshot(
            Request::get(callback)
                .header("host", "app.test")
                .header(COOKIE, cookie_pair)
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_no_store(response.headers());
    assert_clears_both_spotify_cookies(&set_cookie_headers(&response), SPOTIFY_CALLBACK_PATH);
    let location = response
        .headers()
        .get(LOCATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    assert!(
        location.ends_with("/profile?spotify=connected"),
        "saw {location}"
    );
}

/// Wall-clock bound on a wait for the import runner. The rig's clock is a
/// ManualClock, so tokio's timers run in real time.
const PATIENCE: Duration = Duration::from_secs(30);

/// Re-reads with `read` after each database commit until it answers, so a
/// wait follows the job row instead of a timer. A settings save wakes the
/// queue through a write the commit count may not see, so a short tick
/// re-reads too.
async fn after_commits<T, Fut>(db: &Db, what: &str, mut read: impl FnMut() -> Fut) -> T
where
    Fut: std::future::Future<Output = Option<T>>,
{
    let mut commits = db.commits();
    let wait = async {
        loop {
            commits.borrow_and_update();
            if let Some(found) = read().await {
                return found;
            }
            tokio::select! {
                changed = commits.changed() => changed.expect("the write lane is open"),
                () = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }
    };
    tokio::time::timeout(PATIENCE, wait)
        .await
        .unwrap_or_else(|_| panic!("{what} within {PATIENCE:?}"))
}

/// The import's state once it stops running.
async fn poll_job_done(rig: &Rig, user_id: &str, spotify_id: &str) -> ImportState {
    let imports = &rig.deps.spotify_imports;
    after_commits(&rig.db, "the import finishes", move || async move {
        match imports.state(user_id, spotify_id).await.expect("job reads") {
            Some(ImportState::Running) | None => None,
            Some(done) => Some(done),
        }
    })
    .await
}

/// A request as a reverse proxy at `peer` would forward it: the browser asked
/// for `https://music.example`, the proxy reached the server as `app.test`.
fn forwarded_request(method: Method, path: &str, peer: &str) -> Request<Body> {
    let peer: std::net::SocketAddr = peer.parse().expect("peer parses");
    Request::builder()
        .method(method)
        .uri(path)
        .header("host", "app.test")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", "music.example")
        .extension(axum::extract::ConnectInfo(peer))
        .body(Body::empty())
        .expect("request builds")
}

/// The callback address the admin page shows and the one the authorize
/// link carries, which must be the same.
async fn callback_addresses(deps: &ImportsDeps, admin_id: &str, peer: &str) -> String {
    let (status, shown) = request_json(
        authed_app(deps.clone(), admin_id, Role::Admin),
        forwarded_request(Method::GET, "/api/v3/acquire/spotify/redirect-uri", peer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let shown = shown["redirect_uri"].as_str().expect("address").to_owned();
    let (status, link) = request_json(
        authed_app(deps.clone(), admin_id, Role::Admin),
        forwarded_request(Method::POST, "/api/v3/acquire/spotify/auth/url", peer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let encoded = shown.replace(':', "%3A").replace('/', "%2F");
    let link = link["auth_url"].as_str().expect("auth url");
    assert!(
        link.contains(&format!("redirect_uri={encoded}&")),
        "authorize names another address than {shown}: {link}"
    );
    shown
}

/// The Spotify app settings round trip, and the callback address: a bad
/// origin is refused, the address follows the one the browser used as a
/// trusted proxy reports it, forwarded headers from anyone else count for
/// nothing, and a stated origin wins.
#[tokio::test]
async fn spotify_callback_address_follows_the_origin_or_a_trusted_proxy() {
    const TRUSTED: &str = "127.0.0.1:4000";
    const STRANGER: &str = "203.0.113.9:4000";
    let (auth, admin_id, _) = seed_rig().await;
    let (api, accounts, covers, _) = serve_spotify().await.expect("mock serves");
    let bundle = rig_for(
        &auth,
        &api.base_url,
        &accounts.base_url,
        Some(&covers.base_url),
    );

    let (status, body) = get_json(
        authed_app(bundle.deps.clone(), &admin_id, Role::Admin),
        "/api/v3/acquire/spotify/settings",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "settings before the app is saved");
    assert_eq!(body["enabled"], false, "settings before the app is saved");

    seed_spotify_app(bundle.deps.clone(), &admin_id).await;

    let (status, body) = put_json(
        authed_app(bundle.deps.clone(), &admin_id, Role::Admin),
        "/api/v3/acquire/spotify/settings",
        json!({
            "client_id": "test-client",
            "client_secret": "********",
            "enabled": true,
            "spotify_redirect_origin": "not-a-url",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "bad origin");
    assert_eq!(body["error"]["code"], "INVALID_INPUT", "bad origin");

    // The plain request's host, with no proxy in front.
    let (status, body) = get_json(
        authed_app(bundle.deps.clone(), &admin_id, Role::Admin),
        "/api/v3/acquire/spotify/redirect-uri",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "plain host");
    assert_eq!(
        body["redirect_uri"], "http://app.test/api/v3/acquire/spotify/auth/callback",
        "plain host"
    );

    assert_eq!(
        callback_addresses(&bundle.deps, &admin_id, TRUSTED).await,
        "https://music.example/api/v3/acquire/spotify/auth/callback",
        "trusted proxy"
    );
    assert_eq!(
        callback_addresses(&bundle.deps, &admin_id, STRANGER).await,
        "http://app.test/api/v3/acquire/spotify/auth/callback",
        "stranger"
    );

    let mut mounted = bundle.deps.clone();
    mounted.base_path = "/needle".to_owned();
    assert_eq!(
        callback_addresses(&mounted, &admin_id, TRUSTED).await,
        "https://music.example/needle/api/v3/acquire/spotify/auth/callback",
        "trusted proxy under a base path"
    );

    // No address to work out: an honest 400 that names the field, no guess.
    for (method, path) in [
        (Method::GET, "/api/v3/acquire/spotify/redirect-uri"),
        (Method::POST, "/api/v3/acquire/spotify/auth/url"),
    ] {
        let (status, body) = request_json(
            authed_app(bundle.deps.clone(), &admin_id, Role::Admin),
            Request::builder()
                .method(method)
                .uri(path)
                .body(Body::empty())
                .expect("builds"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "no host: {path}");
        assert_eq!(body["error"]["code"], "INVALID_INPUT", "no host: {path}");
        let message = body["error"]["message"].as_str().unwrap_or("");
        assert!(
            message.contains("Redirect address"),
            "no host: saw {message}"
        );
    }

    let (status, _) = put_json(
        authed_app(bundle.deps.clone(), &admin_id, Role::Admin),
        "/api/v3/acquire/spotify/settings",
        json!({
            "client_id": "test-client",
            "client_secret": "********",
            "enabled": true,
            "spotify_redirect_origin": "https://stated.example",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "stated origin");
    for peer in [TRUSTED, STRANGER] {
        assert_eq!(
            callback_addresses(&bundle.deps, &admin_id, peer).await,
            "https://stated.example/api/v3/acquire/spotify/auth/callback",
            "stated origin from {peer}"
        );
    }
}

#[tokio::test]
async fn spotify_callback_rejects_error_and_replayed_state() {
    let (auth, admin_id, user_id) = seed_rig().await;
    let (api, accounts, covers, _) = serve_spotify().await.expect("mock serves");
    let bundle = rig_for(
        &auth,
        &api.base_url,
        &accounts.base_url,
        Some(&covers.base_url),
    );
    seed_spotify_app(bundle.deps.clone(), &admin_id).await;

    // Provider-side error redirects plain.
    let response = anon_app(bundle.deps.clone())
        .oneshot(
            Request::get("/api/v3/acquire/spotify/auth/callback?error=access_denied")
                .header("host", "app.test")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);

    // Unknown state names its reason.
    let response = anon_app(bundle.deps.clone())
        .oneshot(
            Request::get("/api/v3/acquire/spotify/auth/callback?code=good-code&state=nope")
                .header("host", "app.test")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router answers");
    let location = response
        .headers()
        .get("location")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    assert!(
        location.ends_with("/profile?spotify=error&reason=state"),
        "saw {location}"
    );

    // Bad code names the token reason and clears both cookie names.
    let (_, state, cookie_pair) = authorize(bundle.deps.clone(), &user_id).await;
    let response = anon_app(bundle.deps.clone())
        .oneshot(
            Request::get(format!(
                "/api/v3/acquire/spotify/auth/callback?code=bad-code&state={state}"
            ))
            .header("host", "app.test")
            .header(COOKIE, &cookie_pair)
            .body(Body::empty())
            .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_no_store(response.headers());
    assert_clears_both_spotify_cookies(&set_cookie_headers(&response), SPOTIFY_CALLBACK_PATH);
    let location = response
        .headers()
        .get(LOCATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    assert!(
        location.ends_with("/profile?spotify=error&reason=token"),
        "saw {location}"
    );

    // Replaying the consumed state with the same cookie fails closed and clears both cookie names.
    let response = anon_app(bundle.deps)
        .oneshot(
            Request::get(format!(
                "/api/v3/acquire/spotify/auth/callback?code=good-code&state={state}"
            ))
            .header("host", "app.test")
            .header(COOKIE, &cookie_pair)
            .body(Body::empty())
            .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_no_store(response.headers());
    assert_clears_both_spotify_cookies(&set_cookie_headers(&response), SPOTIFY_CALLBACK_PATH);
    let location = response
        .headers()
        .get(LOCATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    assert!(
        location.ends_with("/profile?spotify=error&reason=state"),
        "saw {location}"
    );
}

#[tokio::test]
async fn spotify_callback_blocks_cross_user_csrf_and_state_burn() {
    let (auth, admin_id, user_a) = seed_rig().await;
    let user_b = auth.seed_user("bob", Role::User).await.id;
    let (api, accounts, covers, _) = serve_spotify().await.expect("mock serves");
    let bundle = rig_for(
        &auth,
        &api.base_url,
        &accounts.base_url,
        Some(&covers.base_url),
    );
    seed_spotify_app(bundle.deps.clone(), &admin_id).await;

    // User A starts linking Spotify; User B also starts their own flow.
    let (_, state_a, cookie_a) = authorize(bundle.deps.clone(), &user_a).await;
    let (_, _state_b, cookie_b) = authorize(bundle.deps.clone(), &user_b).await;

    // 1. User B's browser without any cookie hits callback with User A's state.
    let response = anon_app(bundle.deps.clone())
        .oneshot(
            Request::get(format!(
                "{SPOTIFY_CALLBACK_PATH}?code=good-code&state={state_a}"
            ))
            .header("host", "app.test")
            .body(Body::empty())
            .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_no_store(response.headers());
    assert!(
        set_cookie_headers(&response).is_empty(),
        "missing cookie must not emit Set-Cookie clear"
    );
    let location = response
        .headers()
        .get(LOCATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    assert_eq!(location, "/profile?spotify=error&reason=state");

    // 2. User B's browser holding Cookie_b hits callback with User A's state.
    let response = anon_app(bundle.deps.clone())
        .oneshot(
            Request::get(format!(
                "{SPOTIFY_CALLBACK_PATH}?code=good-code&state={state_a}"
            ))
            .header("host", "app.test")
            .header(COOKIE, &cookie_b)
            .body(Body::empty())
            .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_no_store(response.headers());
    assert!(
        set_cookie_headers(&response).is_empty(),
        "foreign cookie mismatch must not wipe the browser's active cookie"
    );
    let location = response
        .headers()
        .get(LOCATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    assert_eq!(location, "/profile?spotify=error&reason=state");
    assert!(
        bundle
            .spotify_links
            .get(&user_a)
            .await
            .expect("link reads")
            .is_none(),
        "user A must not receive a Spotify link from User B's browser"
    );

    // 3. Zero state-burn DoS: User A's state is still intact and completes cleanly.
    let response = anon_app(bundle.deps.clone())
        .oneshot(
            Request::get(format!(
                "{SPOTIFY_CALLBACK_PATH}?code=good-code&state={state_a}"
            ))
            .header("host", "app.test")
            .header(COOKIE, &cookie_a)
            .body(Body::empty())
            .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_no_store(response.headers());
    assert_clears_both_spotify_cookies(&set_cookie_headers(&response), SPOTIFY_CALLBACK_PATH);
    assert_eq!(
        response
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/profile?spotify=connected")
    );
    assert!(
        bundle
            .spotify_links
            .get(&user_a)
            .await
            .expect("link reads")
            .is_some(),
        "user A's legitimate callback must still link after unauthenticated probes"
    );
}

#[tokio::test]
async fn spotify_callback_rejects_stolen_state_with_forged_nonce_without_burning_row() {
    let (auth, admin_id, user_a) = seed_rig().await;
    let (api, accounts, covers, _) = serve_spotify().await.expect("mock serves");
    let bundle = rig_for(
        &auth,
        &api.base_url,
        &accounts.base_url,
        Some(&covers.base_url),
    );
    seed_spotify_app(bundle.deps.clone(), &admin_id).await;

    let (_, state_a, cookie_a) = authorize(bundle.deps.clone(), &user_a).await;
    let stolen_hash = hash_token(&state_a);
    let wrong_nonce_43 = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    // Valid-length forged nonce reaches storage-key lookup, matches 0 rows, never burns real row.
    let response = anon_app(bundle.deps.clone())
        .oneshot(
            Request::get(format!(
                "{SPOTIFY_CALLBACK_PATH}?code=good-code&state={state_a}"
            ))
            .header("host", "app.test")
            .header(
                COOKIE,
                format!("droppedneedle_spotify_state={stolen_hash}.{wrong_nonce_43}"),
            )
            .body(Body::empty())
            .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_no_store(response.headers());
    assert_eq!(
        response
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/profile?spotify=error&reason=state")
    );
    assert!(
        bundle
            .spotify_links
            .get(&user_a)
            .await
            .expect("link reads")
            .is_none()
    );

    // User A's real row is still intact and completes with the real cookie.
    let response = anon_app(bundle.deps.clone())
        .oneshot(
            Request::get(format!(
                "{SPOTIFY_CALLBACK_PATH}?code=good-code&state={state_a}"
            ))
            .header("host", "app.test")
            .header(COOKIE, &cookie_a)
            .body(Body::empty())
            .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_eq!(
        response
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/profile?spotify=connected")
    );
}

#[tokio::test]
async fn spotify_callback_binds_secure_cookie_slot_and_subpath() {
    const TRUSTED: &str = "127.0.0.1:4000";
    let (auth, admin_id, user_a) = seed_rig().await;
    let (api, accounts, covers, recorder) = serve_spotify().await.expect("mock serves");
    let bundle = rig_for(
        &auth,
        &api.base_url,
        &accounts.base_url,
        Some(&covers.base_url),
    );
    seed_spotify_app(bundle.deps.clone(), &admin_id).await;

    // 1. Trusted HTTPS proxy sets __Secure- cookie and binds slot="sec".
    let response = authed_app(bundle.deps.clone(), &user_a, Role::User)
        .oneshot(forwarded_request(
            Method::POST,
            "/api/v3/acquire/spotify/auth/url",
            TRUSTED,
        ))
        .await
        .expect("router answers");
    assert_eq!(response.status(), StatusCode::OK);
    assert_no_store(response.headers());
    let set_cookies = set_cookie_headers(&response);
    assert_eq!(
        set_cookies.len(),
        1,
        "HTTPS sets only __Secure-: {set_cookies:?}"
    );
    assert!(
        set_cookies[0].starts_with("__Secure-droppedneedle_spotify_state=")
            && set_cookies[0].contains("HttpOnly; SameSite=Lax; Secure; Path=/api/v3/acquire/spotify/auth/callback; Max-Age=600"),
        "unexpected __Secure- Set-Cookie: {}",
        set_cookies[0]
    );
    let secure_cookie_pair = active_cookie_pair(&set_cookies);
    let cookie_value = secure_cookie_pair
        .split_once('=')
        .expect("pair")
        .1
        .to_owned();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body reads");
    let body: Value = serde_json::from_slice(&bytes).expect("body is json");
    let state_a = state_from_auth_url(body["auth_url"].as_str().expect("auth_url"));

    // Plain-HTTP cookie tossing: replaying the exact cookie value under the plain name fails
    // because slot="plain" != slot="sec", and leaves User A's row unburned.
    let response = anon_app(bundle.deps.clone())
        .oneshot(
            Request::get(format!(
                "{SPOTIFY_CALLBACK_PATH}?code=good-code&state={state_a}"
            ))
            .header("host", "music.example")
            .header(
                COOKIE,
                format!("droppedneedle_spotify_state={cookie_value}"),
            )
            .body(Body::empty())
            .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        response
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/profile?spotify=error&reason=state")
    );
    assert!(
        bundle
            .spotify_links
            .get(&user_a)
            .await
            .expect("link reads")
            .is_none()
    );

    // Completing with the genuine __Secure- cookie succeeds and clears both names.
    recorder
        .set_registered_redirect_uri("https://music.example/api/v3/acquire/spotify/auth/callback");
    let response = anon_app(bundle.deps.clone())
        .oneshot(
            Request::get(format!(
                "{SPOTIFY_CALLBACK_PATH}?code=good-code&state={state_a}"
            ))
            .header("host", "music.example")
            .header(COOKIE, &secure_cookie_pair)
            .body(Body::empty())
            .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_no_store(response.headers());
    assert_clears_both_spotify_cookies(&set_cookie_headers(&response), SPOTIFY_CALLBACK_PATH);
    assert_eq!(
        response
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/profile?spotify=connected")
    );

    // 2. Stated public_address behind an unlisted HTTPS-hiding proxy still emits __Secure-.
    auth.config
        .save(PublicAddress {
            origins: vec!["https://stated.example".to_owned()],
        })
        .await
        .expect("public_address saves");
    let (status, _) = put_json(
        authed_app(bundle.deps.clone(), &admin_id, Role::Admin),
        "/api/v3/acquire/spotify/settings",
        json!({
            "client_id": "test-client",
            "client_secret": "********",
            "enabled": true,
            "spotify_redirect_origin": "https://stated.example",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let response = authed_app(bundle.deps.clone(), &user_a, Role::User)
        .oneshot(
            Request::post("/api/v3/acquire/spotify/auth/url")
                .header("host", "internal.lan:8688")
                .header("origin", "https://stated.example")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_eq!(response.status(), StatusCode::OK);
    let stated_cookies = set_cookie_headers(&response);
    assert_eq!(stated_cookies.len(), 1, "{stated_cookies:?}");
    assert!(
        stated_cookies[0].starts_with("__Secure-droppedneedle_spotify_state=")
            && stated_cookies[0].contains("Secure;"),
        "stated https address must set __Secure-: {}",
        stated_cookies[0]
    );

    // 3. Sub-path normalization ("/needle", "/needle/", and "/"): single-slash Path & Location.
    let (status, _) = put_json(
        authed_app(bundle.deps.clone(), &admin_id, Role::Admin),
        "/api/v3/acquire/spotify/settings",
        json!({
            "client_id": "test-client",
            "client_secret": "********",
            "enabled": true,
            "spotify_redirect_origin": "",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    for (base_path, expected_cookie_path, expected_redirect_prefix, expected_registered) in [
        (
            "/needle",
            "/needle/api/v3/acquire/spotify/auth/callback",
            "/needle/profile?spotify=connected",
            "http://app.test/needle/api/v3/acquire/spotify/auth/callback",
        ),
        (
            "/needle/",
            "/needle/api/v3/acquire/spotify/auth/callback",
            "/needle/profile?spotify=connected",
            "http://app.test/needle/api/v3/acquire/spotify/auth/callback",
        ),
        (
            "/",
            "/api/v3/acquire/spotify/auth/callback",
            "/profile?spotify=connected",
            "http://app.test/api/v3/acquire/spotify/auth/callback",
        ),
    ] {
        recorder.set_registered_redirect_uri(expected_registered);
        let mut mounted = bundle.deps.clone();
        mounted.base_path = base_path.to_owned();
        let (_, state, cookie_pair, set_cookies) =
            authorize_with_cookies(mounted.clone(), &user_a).await;
        assert!(
            set_cookies[0].contains(&format!("Path={expected_cookie_path};")),
            "base_path={base_path:?}: {}",
            set_cookies[0]
        );
        let response = anon_app(mounted)
            .oneshot(
                Request::get(format!(
                    "{SPOTIFY_CALLBACK_PATH}?code=good-code&state={state}"
                ))
                .header("host", "app.test")
                .header(COOKIE, &cookie_pair)
                .body(Body::empty())
                .expect("request builds"),
            )
            .await
            .expect("router answers");
        assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_no_store(response.headers());
        assert_clears_both_spotify_cookies(&set_cookie_headers(&response), expected_cookie_path);
        assert_eq!(
            response
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok()),
            Some(expected_redirect_prefix),
            "base_path={base_path:?}"
        );
    }
}

#[tokio::test]
async fn spotify_callback_cookie_clearing_discipline_across_outcomes() {
    let (auth, admin_id, user_a) = seed_rig().await;
    let (api, accounts, covers, _) = serve_spotify().await.expect("mock serves");
    let bundle = rig_for(
        &auth,
        &api.base_url,
        &accounts.base_url,
        Some(&covers.base_url),
    );
    seed_spotify_app(bundle.deps.clone(), &admin_id).await;

    // 1. Expired state (>600s) with matching cookie -> reason=state + clears both cookie names.
    let (_, expired_state, expired_cookie) = authorize(bundle.deps.clone(), &user_a).await;
    auth.clock().advance(601_000);
    let response = anon_app(bundle.deps.clone())
        .oneshot(
            Request::get(format!(
                "{SPOTIFY_CALLBACK_PATH}?code=good-code&state={expired_state}"
            ))
            .header("host", "app.test")
            .header(COOKIE, &expired_cookie)
            .body(Body::empty())
            .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_no_store(response.headers());
    assert_clears_both_spotify_cookies(&set_cookie_headers(&response), SPOTIFY_CALLBACK_PATH);
    assert_eq!(
        response
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/profile?spotify=error&reason=state")
    );

    // 2. /me network failure (closed Spotify API host) -> reason=network + clears both cookie names.
    let mut offline_deps = bundle.deps.clone();
    offline_deps.spotify = SpotifyClient::new(&providers_at(
        &auth.platform,
        "http://127.0.0.1:9",
        &accounts.base_url,
        None,
    ));
    let (_, net_state, net_cookie) = authorize(offline_deps.clone(), &user_a).await;
    let response = anon_app(offline_deps)
        .oneshot(
            Request::get(format!(
                "{SPOTIFY_CALLBACK_PATH}?code=good-code&state={net_state}"
            ))
            .header("host", "app.test")
            .header(COOKIE, &net_cookie)
            .body(Body::empty())
            .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_no_store(response.headers());
    assert_clears_both_spotify_cookies(&set_cookie_headers(&response), SPOTIFY_CALLBACK_PATH);
    assert_eq!(
        response
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/profile?spotify=error&reason=network")
    );

    // 3. Provider error with matching state -> cleans up DB row, clears both cookies, never echoes query.
    let (_, err_state, err_cookie) = authorize(bundle.deps.clone(), &user_a).await;
    let response = anon_app(bundle.deps.clone())
        .oneshot(
            Request::get(format!(
                "{SPOTIFY_CALLBACK_PATH}?error=access_denied&state={err_state}"
            ))
            .header("host", "app.test")
            .header(COOKIE, &err_cookie)
            .body(Body::empty())
            .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_no_store(response.headers());
    assert_clears_both_spotify_cookies(&set_cookie_headers(&response), SPOTIFY_CALLBACK_PATH);
    let location = response
        .headers()
        .get(LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert_eq!(location, "/profile?spotify=error");
    assert!(!location.contains("access_denied") && !location.contains(&err_state));
    // Verify DB row was cleaned up on matched provider error.
    let replay = anon_app(bundle.deps.clone())
        .oneshot(
            Request::get(format!(
                "{SPOTIFY_CALLBACK_PATH}?code=good-code&state={err_state}"
            ))
            .header("host", "app.test")
            .header(COOKIE, &err_cookie)
            .body(Body::empty())
            .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_eq!(
        replay.headers().get(LOCATION).and_then(|v| v.to_str().ok()),
        Some("/profile?spotify=error&reason=state")
    );

    // 4. Provider error without state, cookie present -> clears both cookies.
    let (_, _, present_cookie) = authorize(bundle.deps.clone(), &user_a).await;
    let response = anon_app(bundle.deps.clone())
        .oneshot(
            Request::get(format!("{SPOTIFY_CALLBACK_PATH}?error=access_denied"))
                .header("host", "app.test")
                .header(COOKIE, &present_cookie)
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_no_store(response.headers());
    assert_clears_both_spotify_cookies(&set_cookie_headers(&response), SPOTIFY_CALLBACK_PATH);
    assert_eq!(
        response
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/profile?spotify=error")
    );

    // 5. Provider error with NO cookie -> 0 Set-Cookie headers (blocks <img> cookie wiping).
    let response = anon_app(bundle.deps.clone())
        .oneshot(
            Request::get(format!("{SPOTIFY_CALLBACK_PATH}?error=access_denied"))
                .header("host", "app.test")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_no_store(response.headers());
    assert!(
        set_cookie_headers(&response).is_empty(),
        "error without cookie must not emit Set-Cookie"
    );

    // 6. Provider error with mismatched state -> 0 Set-Cookie headers and preserves active row.
    let (_, active_state, active_cookie) = authorize(bundle.deps.clone(), &user_a).await;
    let response = anon_app(bundle.deps.clone())
        .oneshot(
            Request::get(format!(
                "{SPOTIFY_CALLBACK_PATH}?error=access_denied&state=foreign-state"
            ))
            .header("host", "app.test")
            .header(COOKIE, &active_cookie)
            .body(Body::empty())
            .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_no_store(response.headers());
    assert!(
        set_cookie_headers(&response).is_empty(),
        "foreign error state must not wipe active cookie"
    );
    let ok = anon_app(bundle.deps)
        .oneshot(
            Request::get(format!(
                "{SPOTIFY_CALLBACK_PATH}?code=good-code&state={active_state}"
            ))
            .header("host", "app.test")
            .header(COOKIE, &active_cookie)
            .body(Body::empty())
            .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_eq!(
        ok.headers().get(LOCATION).and_then(|v| v.to_str().ok()),
        Some("/profile?spotify=connected")
    );
}

#[tokio::test]
async fn spotify_auth_url_preflight_checks_cookie_jar_compatibility() {
    const TRUSTED: &str = "127.0.0.1:4000";
    let (auth, admin_id, user_a) = seed_rig().await;
    let (api, accounts, covers, _) = serve_spotify().await.expect("mock serves");
    let bundle = rig_for(
        &auth,
        &api.base_url,
        &accounts.base_url,
        Some(&covers.base_url),
    );
    seed_spotify_app(bundle.deps.clone(), &admin_id).await;

    // 1. Cross-host spotify_redirect_origin -> 400 INVALID_INPUT, 0 rows inserted.
    let (status, _) = put_json(
        authed_app(bundle.deps.clone(), &admin_id, Role::Admin),
        "/api/v3/acquire/spotify/settings",
        json!({
            "client_id": "test-client",
            "client_secret": "********",
            "enabled": true,
            "spotify_redirect_origin": "http://127.0.0.1:8688",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, body) = request_json_with_headers(
        authed_app(bundle.deps.clone(), &user_a, Role::User),
        Request::post("/api/v3/acquire/spotify/auth/url")
            .header("host", "localhost:8688")
            .header("origin", "http://localhost:8688")
            .body(Body::empty())
            .expect("request builds"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "INVALID_INPUT");
    assert_eq!(
        body["error"]["message"],
        "Open DroppedNeedle at the configured Spotify redirect address to connect Spotify."
    );
    assert_eq!(
        count_spotify_auth_requests(&bundle.db).await,
        0,
        "preflight failure must not insert any state row"
    );

    // 2. HTTPS -> HTTP downgrade on same host (trusted proxy) -> 400 INVALID_INPUT, 0 rows.
    let (status, _) = put_json(
        authed_app(bundle.deps.clone(), &admin_id, Role::Admin),
        "/api/v3/acquire/spotify/settings",
        json!({
            "client_id": "test-client",
            "client_secret": "********",
            "enabled": true,
            "spotify_redirect_origin": "http://music.example:8688",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let peer: std::net::SocketAddr = TRUSTED.parse().expect("peer");
    let (status, _, body) = request_json_with_headers(
        authed_app(bundle.deps.clone(), &user_a, Role::User),
        Request::post("/api/v3/acquire/spotify/auth/url")
            .header("host", "music.example")
            .header("origin", "https://music.example")
            .header("x-forwarded-proto", "https")
            .extension(axum::extract::ConnectInfo(peer))
            .body(Body::empty())
            .expect("request builds"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "INVALID_INPUT");
    assert_eq!(
        body["error"]["message"],
        "The configured Spotify redirect address uses http:// while you are connected over https://. Update Redirect address under Settings > Services, Spotify."
    );
    assert_eq!(count_spotify_auth_requests(&bundle.db).await, 0);

    // 3. Same-host unlisted proxy (Origin matches spotify_redirect_origin) -> 200 OK.
    let (status, _) = put_json(
        authed_app(bundle.deps.clone(), &admin_id, Role::Admin),
        "/api/v3/acquire/spotify/settings",
        json!({
            "client_id": "test-client",
            "client_secret": "********",
            "enabled": true,
            "spotify_redirect_origin": "https://stated.example",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, headers, _) = request_json_with_headers(
        authed_app(bundle.deps.clone(), &user_a, Role::User),
        Request::post("/api/v3/acquire/spotify/auth/url")
            .header("host", "internal.lan:8688")
            .header("origin", "https://stated.example")
            .body(Body::empty())
            .expect("request builds"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_no_store(&headers);

    // 4. Same-host HTTP page -> HTTPS redirect -> 200 OK with plain (non-Secure) cookie.
    let (status, headers, _) = request_json_with_headers(
        authed_app(bundle.deps.clone(), &user_a, Role::User),
        Request::post("/api/v3/acquire/spotify/auth/url")
            .header("host", "stated.example:8688")
            .header("origin", "http://stated.example:8688")
            .body(Body::empty())
            .expect("request builds"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let cookies: Vec<&str> = headers
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    assert!(
        cookies[0].starts_with("droppedneedle_spotify_state=") && !cookies[0].contains("Secure"),
        "HTTP page must receive plain cookie even when callback is https: {cookies:?}"
    );
}

#[tokio::test]
async fn spotify_auth_multi_tab_latest_wins_without_wiping_active_cookie() {
    let (auth, admin_id, user_a) = seed_rig().await;
    let (api, accounts, covers, _) = serve_spotify().await.expect("mock serves");
    let bundle = rig_for(
        &auth,
        &api.base_url,
        &accounts.base_url,
        Some(&covers.base_url),
    );
    seed_spotify_app(bundle.deps.clone(), &admin_id).await;

    // Tab 1 starts (S1), then Tab 2 starts (S2) overwriting the browser cookie to C2.
    let (_, state_1, _cookie_1) = authorize(bundle.deps.clone(), &user_a).await;
    let (_, state_2, cookie_2) = authorize(bundle.deps.clone(), &user_a).await;

    // Tab 1 completes with C2 -> reason=state and does NOT clear C2.
    let response = anon_app(bundle.deps.clone())
        .oneshot(
            Request::get(format!(
                "{SPOTIFY_CALLBACK_PATH}?code=good-code&state={state_1}"
            ))
            .header("host", "app.test")
            .header(COOKIE, &cookie_2)
            .body(Body::empty())
            .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_no_store(response.headers());
    assert!(
        set_cookie_headers(&response).is_empty(),
        "stale tab 1 must not wipe tab 2's active cookie"
    );
    assert_eq!(
        response
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/profile?spotify=error&reason=state")
    );

    // Tab 2 completes immediately with C2 -> connected and clears both cookie names.
    let response = anon_app(bundle.deps)
        .oneshot(
            Request::get(format!(
                "{SPOTIFY_CALLBACK_PATH}?code=good-code&state={state_2}"
            ))
            .header("host", "app.test")
            .header(COOKIE, &cookie_2)
            .body(Body::empty())
            .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_no_store(response.headers());
    assert_clears_both_spotify_cookies(&set_cookie_headers(&response), SPOTIFY_CALLBACK_PATH);
    assert_eq!(
        response
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/profile?spotify=connected")
    );
}

/// An album MusicBrainz knows is proven by a recording search for its
/// ISRCs, with no title search: a soundtrack credited to Various Artists
/// is found. A same-named album and single go to the kind Spotify names,
/// then its track count, and stay unresolved when it names neither (#779).
#[tokio::test]
async fn spotify_albums_are_proven_by_their_isrcs() {
    const SOUNDTRACK: &str = "5907a1b0-0000-4000-8000-000000000f01";
    const ALBUM: &str = "5907a1b0-0000-4000-8000-000000000f03";
    const SINGLE: &str = "5907a1b0-0000-4000-8000-000000000f04";
    let auth = AuthRig::new("imports-isrc").await;
    let _musicbrainz = serve_musicbrainz(&auth).await;
    let closed = "http://127.0.0.1:9";
    let providers = providers_at(&auth.platform, closed, closed, None);
    let resolver = AlbumResolver::new(&providers, auth.platform.settings.live());
    let resolve =
        |title: &str, artist: &str, isrc: &str, kind: Option<&str>, tracks: Option<u32>| {
            let mut album = SpotifyAlbum {
                title: title.to_owned(),
                artist: artist.to_owned(),
                kind: kind.map(str::to_owned),
                total_tracks: tracks,
                isrcs: std::collections::BTreeSet::new(),
                songs: std::collections::BTreeSet::new(),
            };
            album.add_isrc(isrc);
            let resolver = resolver.clone();
            async move {
                resolver
                    .resolve(&album, RequestPriority::BackgroundSync)
                    .await
                    .expect("musicbrainz answers")
            }
        };

    let soundtrack = resolve(
        "Night Signals: Music From the Film (Original Soundtrack)",
        "Various Artists",
        "QZAAA2600001",
        Some("compilation"),
        Some(12),
    )
    .await;
    assert_eq!(soundtrack.as_deref(), Some(SOUNDTRACK));
    for (kind, tracks, group) in [
        (Some("single"), Some(1), Some(SINGLE)),
        (Some("album"), Some(10), Some(ALBUM)),
        (None, Some(1), Some(SINGLE)),
        (None, None, None),
    ] {
        let found = resolve(
            "Glass Bloom",
            "Aurora Current",
            "QZAAA2600002",
            kind,
            tracks,
        )
        .await;
        assert_eq!(found.as_deref(), group, "{kind:?} with {tracks:?} tracks");
    }
}

/// An album whose ISRCs MusicBrainz doesn't know is proven by its listing
/// when its release lists no ISRCs at all: the album's title and artist,
/// Spotify's track count and type, and every song on the playlist on it.
/// A release listing other ISRCs, a different count or a missing song
/// leaves it unresolved (#779).
#[tokio::test]
async fn spotify_albums_without_isrcs_in_musicbrainz_are_proven_by_their_listing() {
    const HARBOR: &str = "5907a1b0-0000-4000-8000-000000000f05";
    let auth = AuthRig::new("imports-listing").await;
    let _musicbrainz = serve_musicbrainz(&auth).await;
    let closed = "http://127.0.0.1:9";
    let providers = providers_at(&auth.platform, closed, closed, None);
    let resolver = AlbumResolver::new(&providers, auth.platform.settings.live());
    let resolve = |title: &str, tracks: u32, songs: &[&str]| {
        let mut album = SpotifyAlbum {
            title: title.to_owned(),
            artist: "Aurora Current".to_owned(),
            kind: Some("album".to_owned()),
            total_tracks: Some(tracks),
            isrcs: std::collections::BTreeSet::new(),
            songs: songs.iter().map(|song| (*song).to_owned()).collect(),
        };
        album.add_isrc("QZAAA2600003");
        let resolver = resolver.clone();
        async move {
            resolver
                .resolve(&album, RequestPriority::BackgroundSync)
                .await
                .expect("musicbrainz answers")
        }
    };

    let found = resolve("Quiet Harbor", 3, &["Low Tide", "Lantern Light - Acoustic"]).await;
    assert_eq!(found.as_deref(), Some(HARBOR));
    for (title, tracks, songs, why) in [
        ("Quiet Harbor", 4, &["Low Tide"][..], "another track count"),
        (
            "Quiet Harbor",
            3,
            &["Low Tide", "Second Wind"][..],
            "a song not on it",
        ),
        (
            "Ember Line",
            2,
            &["Cinders"][..],
            "a release listing other ISRCs",
        ),
    ] {
        assert_eq!(resolve(title, tracks, songs).await, None, "{why}");
    }
}

/// The resolver of playlist file albums, over the MusicBrainz mock.
async fn file_album_resolver(tag: &str) -> (AuthRig, MockMusicBrainz, AlbumResolver) {
    let auth = AuthRig::new(tag).await;
    let musicbrainz = serve_musicbrainz(&auth).await;
    let closed = "http://127.0.0.1:9";
    let providers = providers_at(&auth.platform, closed, closed, None);
    let resolver = AlbumResolver::new(&providers, auth.platform.settings.live());
    (auth, musicbrainz, resolver)
}

/// A file album of `title` by `artist` holding `songs`, each with the
/// ISRC given beside it.
fn file_album(title: &str, artist: &str, songs: &[(&str, Option<&str>)]) -> FileAlbum {
    FileAlbum {
        title: title.to_owned(),
        artist: artist.to_owned(),
        songs: songs
            .iter()
            .map(|(song, isrc)| FileSong {
                title: (*song).to_owned(),
                isrc: isrc.map(str::to_owned),
            })
            .collect(),
    }
}

/// A playlist file's album is the group of a release under its title that
/// carries a recording with an ISRC the file gives, with nothing to break
/// a tie: a same-named album and single both carrying it leave it unknown.
/// An ISRC that proves no group, MusicBrainz knowing it only under another
/// title or not at all, falls back to the listing, where a recording
/// MusicBrainz lists under another ISRC does not count.
#[tokio::test]
async fn file_album_proof_by_isrc() {
    const SOUNDTRACK: &str = "5907a1b0-0000-4000-8000-000000000f01";
    let (_auth, _musicbrainz, resolver) = file_album_resolver("file-album-isrc").await;
    for (title, isrc, group) in [
        (
            "Night Signals: Music From the Film",
            "QZAAA2600001",
            Some(SOUNDTRACK),
        ),
        ("Glass Bloom", "QZAAA2600002", None),
        ("Another Night", "QZAAA2600001", None),
    ] {
        let album = file_album(title, "Aurora Current", &[("Signal Fire", Some(isrc))]);
        let found = resolver
            .resolve_file_album(&album)
            .await
            .expect("musicbrainz answers");
        assert_eq!(
            found.as_ref().map(|found| found.group.as_str()),
            group,
            "{title} by {isrc}"
        );
    }
    for (song, isrc, group, why) in [
        (
            "Paper Lanterns",
            "QZBBB2600001",
            Some("5907a1b0-0000-4000-8000-000000001001"),
            "an ISRC MusicBrainz lacks falls back to the listing",
        ),
        (
            "Salt Road",
            "QZBBB2600002",
            None,
            "a recording listed under another ISRC does not count",
        ),
    ] {
        let album = file_album("Harbour Lights", "Willow Fen", &[(song, Some(isrc))]);
        let found = resolver
            .resolve_file_album(&album)
            .await
            .expect("musicbrainz answers");
        assert_eq!(found.map(|found| found.group).as_deref(), group, "{why}");
    }
}

/// One listing case: the album's title, its artist, its songs, the group
/// it proves (none for nothing found) and what the case shows.
type ListingCase<'a> = (&'a str, &'a str, &'a [&'a str], Option<String>, &'a str);

/// With no ISRC a playlist file's album is the one release group where a
/// recording of each song, credited to the album's artist by exact name,
/// sits on an official release of two or more tracks under the album's
/// title. A same-named EP ties, a one-track single, a bootleg, a credit
/// that only contains the artist's name, two compilations of one title and
/// a search counting more than it shows find nothing. A soundtrack is
/// found through the recording's credit, and a song only on the deluxe
/// edition still proves the album's group.
#[tokio::test]
async fn file_album_proof_by_listing() {
    let group = |n: u64| format!("5907a1b0-0000-4000-8000-{n:012}");
    let (_auth, _musicbrainz, resolver) = file_album_resolver("file-album-listing").await;
    let cases: [ListingCase; 9] = [
        (
            "Harbour Lights",
            "Willow Fen",
            &["Paper Lanterns"],
            Some(group(1001)),
            "one song on one album",
        ),
        (
            "Copper Sky",
            "Willow Fen",
            &["Tin Roof"],
            None,
            "a same-named EP",
        ),
        (
            "Lone Star",
            "Willow Fen",
            &["Lone Star"],
            None,
            "only a single",
        ),
        (
            "Harbour Lights",
            "Fen",
            &["Paper Lanterns"],
            None,
            "part of a name",
        ),
        (
            "Midnight Run (Original Soundtrack)",
            "Willow Fen",
            &["Night Drive"],
            Some(group(1005)),
            "a soundtrack",
        ),
        (
            "Greatest Hits",
            "Willow Fen",
            &["Bright Days"],
            None,
            "two compilations",
        ),
        (
            "Deep Water",
            "Willow Fen, Guest Singer",
            &["Copper Wire", "Iron Gate"],
            Some(group(1008)),
            "two songs, one on the deluxe edition",
        ),
        (
            "Everyday",
            "Willow Fen",
            &["Common Song"],
            None,
            "a search over its limit",
        ),
        (
            "Live at the Mill",
            "Willow Fen",
            &["Ghost Light"],
            None,
            "a bootleg",
        ),
    ];
    for (title, artist, songs, want, why) in cases {
        let songs: Vec<(&str, Option<&str>)> = songs.iter().map(|song| (*song, None)).collect();
        let found = resolver
            .resolve_file_album(&file_album(title, artist, &songs))
            .await
            .expect("musicbrainz answers");
        assert_eq!(found.map(|found| found.group), want, "{why}");
    }
    let found = resolver
        .resolve_file_album(&file_album(
            "Deep Water",
            "Willow Fen",
            &[("Copper Wire", None), ("Iron Gate", None)],
        ))
        .await
        .expect("musicbrainz answers");
    assert_eq!(
        found,
        Some(FoundAlbum {
            group: group(1008),
            recordings: [
                ("copper wire".to_owned(), group(1106)),
                ("iron gate".to_owned(), group(1107)),
            ]
            .into(),
        }),
        "each song gets the one recording of its title on the group"
    );
}

/// An import answers at once, then fills the playlist from the `/items`
/// listing (never the legacy `/tracks`), and a name alone never resolves
/// an album.
#[tokio::test]
async fn spotify_import_populates_tracks_from_items() {
    let (auth, admin_id, user_id) = seed_rig().await;
    let (api, accounts, covers, recorder) = serve_spotify().await.expect("mock serves");
    let _musicbrainz = serve_musicbrainz(&auth).await;
    let bundle = rig_for(
        &auth,
        &api.base_url,
        &accounts.base_url,
        Some(&covers.base_url),
    );
    seed_spotify_app(bundle.deps.clone(), &admin_id).await;
    link_spotify(bundle.deps.clone(), &recorder, &user_id).await;

    let (status, body) = post_json(
        authed_app(bundle.deps.clone(), &user_id, Role::User),
        "/api/v3/acquire/spotify/playlists/sp-playlist-1/import",
        json!({"name": "Neon Nights"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let playlist_id = body["playlist_id"]
        .as_str()
        .expect("playlist id")
        .to_owned();

    let done = poll_job_done(&bundle, &user_id, "sp-playlist-1").await;
    assert_eq!(done, ImportState::Done);
    assert_eq!(
        playlist_rows(&bundle.playlists, &user_id, &playlist_id)
            .await
            .len(),
        2
    );

    // The `is_local` row never lands. MusicBrainz proves the first album
    // by its track's ISRC, so it carries its release group. The second
    // album's namesake carries another ISRC: a name alone proves nothing,
    // so it stays unresolved.
    let rows = playlist_rows(&bundle.playlists, &user_id, &playlist_id).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].track_name, "Midnight Drive");
    assert_eq!(rows[0].artist_name, "Aurora Current");
    assert_eq!(rows[0].album_id.as_deref(), Some(NEON_MERIDIAN_GROUP));
    assert_eq!(
        rows[0].cover_url.as_deref(),
        Some(format!("/api/v3/covers/release-group/{NEON_MERIDIAN_GROUP}?size=250").as_str())
    );
    assert_eq!(rows[0].duration, Some(183.0));
    assert_eq!(rows[1].track_name, "Glass Tides");
    assert_eq!(rows[1].album_id, None);
    assert_eq!(rows[1].duration, Some(201.0));

    // Each row is kept as the Spotify song it is, with what Spotify says
    // about its album, and carries the song's ISRC.
    let songs = |playlist_id: &str| {
        bundle.db.column::<String>(
            "SELECT s.source_song_id || '|' || e.track_name || '|' || e.isrc || '|' \
             || COALESCE(s.album_source_id, '') || '|' || s.album_title || '|' \
             || s.album_artist || '|' || COALESCE(s.album_kind, '') || '|' \
             || COALESCE(s.album_tracks, '') \
             FROM catalog_playlist_source_songs s \
             JOIN catalog_playlist_tracks e ON e.id = s.entry_id \
             WHERE s.playlist_id = ?1 ORDER BY e.position",
            [playlist_id],
        )
    };
    let kept = [
        "sp-track-1|Midnight Drive|USRC17607839|sp-album-1|Neon Meridian|Aurora Current|album|10",
        "sp-track-2|Glass Tides|USRC17607840|sp-album-2|Glass Tides|Boreal Static||",
    ];
    assert_eq!(songs(&playlist_id), kept);

    // The cover persisted best-effort.
    let cover = bundle
        .playlists
        .owned_by(&user_id)
        .cover(&playlist_id)
        .await
        .expect("cover reads");
    assert!(cover.is_some());

    // Re-import answers the same record and replaces the rows wholesale.
    let (status, body) = post_json(
        authed_app(bundle.deps.clone(), &user_id, Role::User),
        "/api/v3/acquire/spotify/playlists/sp-playlist-1/import",
        json!({"name": "Neon Nights"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["playlist_id"], playlist_id);
    let done = poll_job_done(&bundle, &user_id, "sp-playlist-1").await;
    assert_eq!(done, ImportState::Done);
    assert_eq!(
        playlist_rows(&bundle.playlists, &user_id, &playlist_id)
            .await
            .len(),
        2
    );
    assert_eq!(songs(&playlist_id), kept, "the songs follow the new rows");
    assert_eq!(
        bundle.db.one::<i64>(
            "SELECT COUNT(*) FROM catalog_playlist_source_songs WHERE playlist_id = ?1",
            [&playlist_id],
        ),
        2,
        "a repeat import replaces the songs it kept"
    );

    // Playlists now carry the imported mapping.
    let (status, body) = get_json(
        authed_app(bundle.deps, &user_id, Role::User),
        "/api/v3/acquire/spotify/playlists",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["playlists"][0]["imported_playlist_id"], playlist_id);

    let calls = recorder.snapshot();
    assert!(
        calls
            .spotify_paths
            .iter()
            .any(|path| path.ends_with("/items")),
        "tracks come from /items"
    );
    assert!(
        !calls
            .spotify_paths
            .iter()
            .any(|path| path == "LEGACY_TRACKS_PATH"),
        "the deprecated /tracks path must never be called"
    );
    assert!(
        calls
            .spotify_grants
            .iter()
            .any(|grant| grant == "authorization_code"),
        "the link used the authorization code grant"
    );
}

/// Spotify app settings that do not read are never an empty app. Starting
/// an import answers the settings error, queues nothing and calls Spotify
/// for nothing. An import queued before they stopped reading waits for
/// them without spending its attempts, and finishes once they are saved.
#[tokio::test]
async fn unreadable_spotify_settings_refuse_new_imports_and_hold_queued_ones() {
    let (auth, admin_id, user_id) = seed_rig().await;
    let (api, accounts, _covers, recorder) = serve_spotify().await.expect("mock serves");
    let _musicbrainz = serve_musicbrainz(&auth).await;
    let dir = crate::common::ScratchDir::new("spotify-import-waits");
    // A secret that is not sealed: the section decodes but does not open,
    // and a save with a new secret mends it.
    let broken = unreadable_settings(
        &dir,
        "spotify_settings",
        json!({"client_id": "test-client", "client_secret": "not sealed"}),
    );
    let bundle = rig_with(
        &auth,
        &api.base_url,
        &accounts.base_url,
        None,
        None,
        Some(broken.clone()),
    );
    seed_spotify_app(bundle.deps.clone(), &admin_id).await;
    link_spotify(bundle.deps.clone(), &recorder, &user_id).await;

    // A new import, with the routes' settings unreadable, is refused.
    let before = recorder.snapshot();
    let refusing_dir = crate::common::ScratchDir::new("spotify-unreadable");
    let mut refusing = bundle.deps.clone();
    refusing.spotify_settings = Arc::new(ConfigSpotifySettings::new(unreadable_settings(
        &refusing_dir,
        "spotify_settings",
        json!({"enabled": "yes"}),
    )));
    let (status, body) = post_json(
        authed_app(refusing.clone(), &user_id, Role::User),
        "/api/v3/acquire/spotify/playlists/sp-playlist-1/import",
        json!({"name": "Neon Nights"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "new import: {body}");
    assert_eq!(body["error"]["code"], "INVALID_INPUT", "new import");
    let state = refusing
        .spotify_imports
        .state(&user_id, "sp-playlist-1")
        .await
        .expect("job reads");
    assert_eq!(state, None, "new import: nothing queued");
    let after = recorder.snapshot();
    assert_eq!(
        after.spotify_paths, before.spotify_paths,
        "new import: Spotify not called"
    );
    assert_eq!(
        after.spotify_grants, before.spotify_grants,
        "new import: no token asked"
    );

    // A queued import, with only the job's settings unreadable.
    let (status, _) = post_json(
        authed_app(bundle.deps.clone(), &user_id, Role::User),
        "/api/v3/acquire/spotify/playlists/sp-playlist-1/import",
        json!({"name": "Neon Nights"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "queued import");

    // The job is claimed and held while the settings do not read.
    let queue = JobQueue::new(auth.platform.db.clone(), auth.platform.clock.clone());
    let key = imports::jobs::import_job_key(&user_id, "sp-playlist-1");
    let (queue_ref, key_ref) = (&queue, key.as_str());
    let latest_in = move |wanted: State| async move {
        queue_ref
            .latest(imports::jobs::KIND, key_ref)
            .await
            .expect("job reads")
            .filter(|row| row.state == wanted)
    };
    after_commits(&bundle.db, "the import is claimed", || {
        latest_in(State::Running)
    })
    .await;
    let state = bundle
        .deps
        .spotify_imports
        .state(&user_id, "sp-playlist-1")
        .await
        .expect("job reads");
    assert_eq!(state, Some(ImportState::Running), "queued import is held");

    // A save wakes it: it goes back with its attempt returned, then runs.
    broken
        .save_secret(SpotifySection {
            client_id: "test-client".to_owned(),
            client_secret: Secret::new("test-secret".to_owned()),
            enabled: true,
            spotify_redirect_origin: String::new(),
        })
        .await
        .expect("settings save");
    // It goes back with its attempt returned. Due at once it may run
    // before the wait sees it queued, so either is the step after the hold.
    let after = after_commits(&bundle.db, "the job goes back", || async {
        queue_ref
            .latest(imports::jobs::KIND, key_ref)
            .await
            .expect("job reads")
            .filter(|row| matches!(row.state, State::Queued | State::Done))
    })
    .await;
    if after.state == State::Queued {
        assert_eq!(after.attempts, 0, "the wait spent no attempt");
        auth.clock().advance(10_000);
    }
    let done = poll_job_done(&bundle, &user_id, "sp-playlist-1").await;
    assert_eq!(done, ImportState::Done, "queued import finishes");
    let finished = queue_ref
        .latest(imports::jobs::KIND, key_ref)
        .await
        .expect("job reads")
        .expect("the job row");
    assert_eq!(finished.attempts, 1, "the wait spent no attempt");
}

/// A re-import that fails while its tracks are written leaves the playlist
/// as the last good import wrote it. The rows are replaced in one
/// transaction, so nothing of the failed write lands.
#[tokio::test]
async fn spotify_failed_reimport_keeps_the_old_tracks() {
    let (auth, admin_id, user_id) = seed_rig().await;
    let (api, accounts, covers, recorder) = serve_spotify().await.expect("mock serves");
    let _musicbrainz = serve_musicbrainz(&auth).await;
    let bundle = rig_for(
        &auth,
        &api.base_url,
        &accounts.base_url,
        Some(&covers.base_url),
    );
    seed_spotify_app(bundle.deps.clone(), &admin_id).await;
    link_spotify(bundle.deps.clone(), &recorder, &user_id).await;

    let (status, body) = post_json(
        authed_app(bundle.deps.clone(), &user_id, Role::User),
        "/api/v3/acquire/spotify/playlists/sp-playlist-1/import",
        json!({"name": "Neon Nights"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let playlist_id = body["playlist_id"]
        .as_str()
        .expect("playlist id")
        .to_owned();
    let done = poll_job_done(&bundle, &user_id, "sp-playlist-1").await;
    assert_eq!(done, ImportState::Done);
    let before = track_ids(&bundle.playlists, &user_id, &playlist_id).await;
    assert_eq!(before.len(), 2);

    // Fail the insert of the second track, after the first one is written.
    AcquireDb::new(auth.platform.db.clone(), auth.platform.clock.clone())
        .write("test.fail_second_track", |tx| {
            tx.execute(
                "CREATE TRIGGER fail_second_track BEFORE INSERT ON catalog_playlist_tracks \
                 WHEN NEW.track_name = 'Glass Tides' \
                 BEGIN SELECT RAISE(ABORT, 'injected'); END",
                [],
            )?;
            Ok(())
        })
        .await
        .expect("trigger installs");

    let (status, _) = post_json(
        authed_app(bundle.deps.clone(), &user_id, Role::User),
        "/api/v3/acquire/spotify/playlists/sp-playlist-1/import",
        json!({"name": "Neon Nights"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let done = poll_job_done(&bundle, &user_id, "sp-playlist-1").await;
    assert!(matches!(done, ImportState::Error { .. }), "{done:?}");
    assert_eq!(
        track_ids(&bundle.playlists, &user_id, &playlist_id).await,
        before
    );
}

/// A playlist entry whose track comes without its id is an answer the
/// import does not understand: the import fails and writes no rows, never
/// a playlist that quietly lost the track. A playlist Spotify refuses
/// (403), as it does one the user follows but has not joined, fails with
/// its own reason, not as Spotify out of reach.
#[tokio::test]
async fn spotify_track_without_id_fails_the_import() {
    let (auth, admin_id, user_id) = seed_rig().await;
    let (api, accounts, covers, recorder) = serve_spotify().await.expect("mock serves");
    let bundle = rig_for(
        &auth,
        &api.base_url,
        &accounts.base_url,
        Some(&covers.base_url),
    );
    seed_spotify_app(bundle.deps.clone(), &admin_id).await;
    link_spotify(bundle.deps.clone(), &recorder, &user_id).await;

    let (status, body) = post_json(
        authed_app(bundle.deps.clone(), &user_id, Role::User),
        &format!("/api/v3/acquire/spotify/playlists/{SPOTIFY_PLAYLIST_NO_TRACK_ID}/import"),
        json!({"name": "Nameless"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let playlist_id = body["playlist_id"]
        .as_str()
        .expect("playlist id")
        .to_owned();

    let done = poll_job_done(&bundle, &user_id, SPOTIFY_PLAYLIST_NO_TRACK_ID).await;
    assert!(matches!(done, ImportState::Error { .. }), "{done:?}");
    assert!(
        playlist_rows(&bundle.playlists, &user_id, &playlist_id)
            .await
            .is_empty()
    );

    let (status, _) = post_json(
        authed_app(bundle.deps.clone(), &user_id, Role::User),
        &format!("/api/v3/acquire/spotify/playlists/{SPOTIFY_PLAYLIST_NOT_JOINED}/import"),
        json!({"name": "Joined Later"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        poll_job_done(&bundle, &user_id, SPOTIFY_PLAYLIST_NOT_JOINED).await,
        ImportState::Error {
            reason: ImportFailureReason::Forbidden
        }
    );
}

/// A link made with the scopes asked for reads Liked Songs: the listing
/// counts them, and their import fills a "Liked Songs" playlist newest
/// first from both of Spotify's pages, keeping each song. A link made
/// before Liked Songs could be read is told to reconnect and its import is
/// refused, and the playlist import never takes Liked Songs' reserved ref.
#[tokio::test]
async fn spotify_liked_songs_import_needs_the_scope_and_reads_every_page() {
    let (auth, admin_id, user_id) = seed_rig().await;
    let (api, accounts, covers, recorder) = serve_spotify().await.expect("mock serves");
    let bundle = rig_for(
        &auth,
        &api.base_url,
        &accounts.base_url,
        Some(&covers.base_url),
    );
    seed_spotify_app(bundle.deps.clone(), &admin_id).await;
    link_spotify(bundle.deps.clone(), &recorder, &user_id).await;
    let app = || authed_app(bundle.deps.clone(), &user_id, Role::User);

    let (status, body) = get_json(app(), "/api/v3/acquire/spotify/link").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["linked"], true);
    assert_eq!(body["liked_songs"], "ready", "{body}");
    assert_eq!(body["followed_artists"], "ready", "{body}");
    let (status, body) = get_json(app(), "/api/v3/acquire/spotify/playlists").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["liked_songs"]["access"], "ready");
    assert_eq!(body["liked_songs"]["track_count"], SPOTIFY_LIKED_DEFAULT);

    let (status, body) = post_json(
        app(),
        "/api/v3/acquire/spotify/liked-songs/import",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let playlist_id = body["playlist_id"]
        .as_str()
        .expect("playlist id")
        .to_owned();
    assert_eq!(
        poll_job_done(&bundle, &user_id, "liked").await,
        ImportState::Done
    );
    let rows = playlist_rows(&bundle.playlists, &user_id, &playlist_id).await;
    assert_eq!(rows.len(), SPOTIFY_LIKED_DEFAULT, "both pages land");
    assert_eq!(rows[0].track_name, "Liked 0", "newest first");
    assert_eq!(
        bundle.db.one::<i64>(
            "SELECT COUNT(*) FROM catalog_playlist_source_songs WHERE playlist_id = ?1",
            [&playlist_id],
        ),
        i64::try_from(SPOTIFY_LIKED_DEFAULT).unwrap(),
    );
    assert_eq!(
        bundle.db.one::<String>(
            "SELECT name || '|' || source_ref FROM catalog_playlists WHERE id = ?1",
            [&playlist_id],
        ),
        "Liked Songs|spotify:liked"
    );
    let (status, body) = get_json(app(), "/api/v3/acquire/spotify/playlists").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["liked_songs"]["imported_playlist_id"], playlist_id);

    for reserved in ["liked", "albums", "artists"] {
        let (status, _) = post_json(
            app(),
            &format!("/api/v3/acquire/spotify/playlists/{reserved}/import"),
            json!({"name": "Sneaky"}),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "the reserved ref {reserved} is not a playlist"
        );
    }

    let mut old = linked(&bundle.spotify_links, &user_id).await;
    old.scopes = String::new();
    bundle
        .spotify_links
        .upsert(&user_id, &old)
        .await
        .expect("store writes");
    let (status, body) = get_json(app(), "/api/v3/acquire/spotify/link").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["liked_songs"], "needs_reconnect", "{body}");
    assert_eq!(body["followed_artists"], "needs_reconnect", "{body}");
    let (status, body) = post_json(
        app(),
        "/api/v3/acquire/spotify/liked-songs/import",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "SPOTIFY_RECONNECT_NEEDED");
}

/// Only a refresh token Spotify no longer honours (`invalid_grant`) reads
/// as no link. Spotify refusing the app itself (`invalid_client`, a wrong
/// app id or secret) reads as Spotify out of reach, so no user is told to
/// connect again.
#[tokio::test]
async fn only_a_refused_grant_reads_as_not_linked() {
    let (auth, admin_id, user_id) = seed_rig().await;
    let (api, accounts, covers, recorder) = serve_spotify().await.expect("mock serves");
    let bundle = rig_for(
        &auth,
        &api.base_url,
        &accounts.base_url,
        Some(&covers.base_url),
    );
    seed_spotify_app(bundle.deps.clone(), &admin_id).await;
    link_spotify(bundle.deps.clone(), &recorder, &user_id).await;
    let mut link = linked(&bundle.spotify_links, &user_id).await;
    link.expires_at_unix = 1;
    bundle
        .spotify_links
        .upsert(&user_id, &link)
        .await
        .expect("store writes");
    let listing = || {
        get_json(
            authed_app(bundle.deps.clone(), &user_id, Role::User),
            "/api/v3/acquire/spotify/playlists",
        )
    };

    for status in [400, 401] {
        recorder.refuse_refresh(status, "invalid_client");
        let (answer, body) = listing().await;
        assert_eq!(answer, StatusCode::BAD_GATEWAY, "{status}: {body}");
    }

    recorder.refuse_refresh(400, "invalid_grant");
    let (status, body) = listing().await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "IMPORT_NOT_CONFIGURED");
}
/// One user's stored link, which must exist.
async fn linked(links: &SqliteSpotifyLinks, user_id: &str) -> SpotifyConnection {
    links
        .get(user_id)
        .await
        .expect("store reads")
        .expect("link row")
}

/// The listing holds the playlists the user owns and the collaborative one
/// they joined, each once, across Spotify's two pages. A followed playlist
/// that is not collaborative stays out, including one whose owner is null.
#[tokio::test]
async fn spotify_listing_keeps_owned_and_collaborative_playlists_once() {
    let (auth, admin_id, user_id) = seed_rig().await;
    let (api, accounts, covers, recorder) = serve_spotify().await.expect("mock serves");
    let bundle = rig_for(
        &auth,
        &api.base_url,
        &accounts.base_url,
        Some(&covers.base_url),
    );
    seed_spotify_app(bundle.deps.clone(), &admin_id).await;
    link_spotify(bundle.deps.clone(), &recorder, &user_id).await;

    let (status, body) = get_json(
        authed_app(bundle.deps, &user_id, Role::User),
        "/api/v3/acquire/spotify/playlists",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "listing");
    let mut ids: Vec<&str> = body["playlists"]
        .as_array()
        .expect("a playlist list")
        .iter()
        .map(|playlist| playlist["id"].as_str().expect("an id"))
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, ["sp-joined", "sp-playlist-1", "sp-playlist-2"]);
}

/// A stored link's lifecycle: an expired token refreshes on the next call
/// instead of failing, then the account disconnects and its link goes.
#[tokio::test]
async fn spotify_link_refreshes_and_disconnects() {
    let (auth, admin_id, user_id) = seed_rig().await;
    let (api, accounts, covers, recorder) = serve_spotify().await.expect("mock serves");
    let bundle = rig_for(
        &auth,
        &api.base_url,
        &accounts.base_url,
        Some(&covers.base_url),
    );
    seed_spotify_app(bundle.deps.clone(), &admin_id).await;
    link_spotify(bundle.deps.clone(), &recorder, &user_id).await;

    // Age the link row into expiry; the next list must refresh, not 401.
    let mut link = linked(&bundle.spotify_links, &user_id).await;
    link.expires_at_unix = 1;
    link.access_token = "stale-token".to_owned();
    bundle
        .spotify_links
        .upsert(&user_id, &link)
        .await
        .expect("store writes");

    let (status, body) = get_json(
        authed_app(bundle.deps.clone(), &user_id, Role::User),
        "/api/v3/acquire/spotify/playlists",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "refresh");
    assert_eq!(
        body["playlists"].as_array().map(Vec::len),
        Some(3),
        "refresh"
    );
    let refreshed = linked(&bundle.spotify_links, &user_id).await;
    assert_eq!(refreshed.access_token, SPOTIFY_TOKEN, "refresh");
    let calls = recorder.snapshot();
    assert!(
        calls
            .spotify_grants
            .iter()
            .any(|grant| grant == "refresh_token"),
        "refresh: the refresh grant was used"
    );

    let response = authed_app(bundle.deps, &user_id, Role::User)
        .oneshot(
            Request::delete("/api/v3/me/connections/spotify")
                .body(Body::empty())
                .expect("request builds"),
        )
        .await
        .expect("router answers");
    assert_eq!(response.status(), StatusCode::NO_CONTENT, "disconnect");
    let gone = bundle
        .spotify_links
        .get(&user_id)
        .await
        .expect("store reads");
    assert!(gone.is_none(), "disconnect: the link is gone");
}

/// The SQLite stores keep single-use, expiring states with their redirect
/// URI; sealed links that a late token refresh cannot bring back; imported
/// playlists as real playlist rows, replaced wholesale on re-import and
/// linked to the library's copy of an album it owns.
#[tokio::test]
async fn spotify_sqlite_stores_persist_and_expire() {
    let db = droppedneedle_acquire::db::AcquireDb::scratch().expect("scratch db");
    db.add_user("u1", "Una", "user").await.expect("user row");

    let states = SqliteSpotifyStates::new(db.clone());
    let pending = PendingAuth {
        user_id: "u1".to_owned(),
        redirect_uri: "http://app.test/cb".to_owned(),
    };
    states
        .store_state("s1", &pending)
        .await
        .expect("store writes");
    assert_eq!(
        states.consume_state("s1").await.expect("store reads"),
        Some(pending.clone())
    );
    assert_eq!(states.consume_state("s1").await.expect("store reads"), None);
    db.write("test.expired_state", |tx| {
        tx.execute(
            "INSERT INTO spotify_auth_requests VALUES ('old', 'u1', 'http://app.test/cb', 1)",
            [],
        )?;
        Ok(())
    })
    .await
    .expect("seed writes");
    assert_eq!(
        states.consume_state("old").await.expect("store reads"),
        None
    );

    let crypto = Arc::new(
        droppedneedle_kernel::runtime_config::crypto::Crypto::from_key_bytes(&[7; 32])
            .expect("key"),
    );
    let links = SqliteSpotifyLinks::new(db.clone(), crypto);
    let link = SpotifyConnection {
        access_token: "ACCESS-SECRET".to_owned(),
        refresh_token: "REFRESH-SECRET".to_owned(),
        expires_at_unix: 1_900_000_000,
        username: "Una".to_owned(),
        spotify_user_id: "una-sp".to_owned(),
        scopes: droppedneedle_providers::spotify::SCOPES.to_owned(),
    };
    links.upsert("u1", &link).await.expect("store writes");
    assert_eq!(
        links.get("u1").await.expect("store reads"),
        Some(link.clone())
    );
    let stored: String = db.db().one(
        "SELECT connection_data FROM user_connections WHERE user_id = 'u1' AND service = 'spotify'",
        [],
    );
    assert!(!stored.contains("SECRET"), "link is sealed at rest");
    assert!(links.remove("u1").await.expect("store writes"));
    assert!(
        !links
            .update_tokens_if_present("u1", &link)
            .await
            .expect("store writes")
    );
    assert_eq!(links.get("u1").await.expect("store reads"), None);

    let collections = droppedneedle_catalog::collections::db::CollectionsDb::new(
        db.db().clone(),
        db.clock().clone(),
    );
    let bridge = CollectionsPlaylistBridge::new(
        droppedneedle_catalog::collections::store::PlaylistStore::new(collections),
        db.clone(),
    );
    let id = bridge
        .create("u1", "Neon", "spotify:p1")
        .await
        .expect("creates");
    assert_eq!(
        bridge
            .create("u1", "Neon", "spotify:p1")
            .await
            .expect("creates"),
        id
    );
    let track = ImportedTrack {
        track_name: "Midnight Drive".to_owned(),
        artist_name: "Aurora Current".to_owned(),
        album_name: "Neon Meridian".to_owned(),
        album_id: NEON_MERIDIAN_GROUP.to_owned(),
        source_type: String::new(),
        track_number: Some(1),
        disc_number: Some(1),
        duration: Some(183),
        cover_url: None,
        song_id: "sp-track-1".to_owned(),
        isrc: None,
        album: Default::default(),
        album_pick: None,
    };
    db.write("test.owned_album", |tx| {
        tx.execute_batch(&format!(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
             updated_at) VALUES ('art-n', 'Aurora Current', 'aurora current', 'group', 1, 1); \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) VALUES ('alb-n', 'r1', \
             'gn', 'Neon Meridian', 'neon meridian', 'art-n', 'automatic', 1, 1); \
             INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, decision_source, selected_at) VALUES ('alb-n', 'musicbrainz', \
             '{NEON_MERIDIAN_GROUP}', 'automatic', 1); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, disc_number, track_number, file_format, \
             availability, ingest_source, imported_at, membership_source) VALUES ('trk-n1', \
             'alb-n', 'r1', '/m/n1.flac', 'n1.flac', 'hn1', 1, 1, 'sn1', 'Midnight Drive', \
             'midnight drive', 'Neon Meridian', 'neon meridian', 1, 1, 'flac', 'indexed', \
             'scan', 1, 'automatic');"
        ))?;
        Ok(())
    })
    .await
    .expect("seed writes");
    for _ in 0..2 {
        bridge
            .replace_tracks("u1", &id, &[track.clone(), track.clone()])
            .await
            .expect("replaces");
    }
    let rows: i64 = db.db().one(
        "SELECT COUNT(*) FROM catalog_playlist_tracks WHERE playlist_id = ?1",
        rusqlite::params![&id],
    );
    assert_eq!(rows, 2);
    let linked: i64 = db.db().one(
        "SELECT COUNT(*) FROM catalog_playlist_tracks WHERE playlist_id = ?1 \
         AND library_file_id = 'trk-n1' AND source_type = 'local'",
        rusqlite::params![&id],
    );
    assert_eq!(linked, 2, "the import links rows on an owned album");
    assert_eq!(
        bridge.source_refs_for("u1").await.expect("reads"),
        vec![("spotify:p1".to_owned(), id)]
    );
}

// --- Readiness ---

/// Save an enabled slskd connection at `url`.
async fn save_slskd(auth: &AuthRig, url: &str) {
    auth.config
        .save_secret(SlskdConnection {
            enabled: true,
            url: url.to_owned(),
            api_key: MOCK_API_KEY.into(),
            ..SlskdConnection::default()
        })
        .await
        .expect("slskd connection saves");
}

/// A loopback address nothing listens on.
async fn closed_url() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

/// A download setup the readiness table covers.
#[derive(Debug, Clone, Copy)]
enum SourceSetup {
    Nothing,
    SlskdOnly,
    SabnzbdOnlyAndDown,
    PluginOnly,
}

/// An idle plugin host with one enabled download-client plugin, `toy`.
fn plugin_host_with_download_client(auth: &AuthRig, dir: &std::path::Path) -> Arc<PluginHost> {
    let plugin_dir = dir.join("plugins/toy");
    std::fs::create_dir_all(&plugin_dir).expect("plugin dir");
    std::fs::write(
        plugin_dir.join("plugin.toml"),
        "[plugin]\n\
         name = \"toy\"\n\
         version = \"1.0.0\"\n\
         api_version = 2\n\
         entrypoint = \"plugin:Toy\"\n\
         capabilities = [\"download_client\"]\n\
         [[capability]]\n\
         id = \"download_client\"\n\
         source = \"toy\"\n\
         display_name = \"Toy\"\n",
    )
    .expect("manifest");
    let platform = &auth.platform;
    let library = crate::common::library::library_core(
        platform,
        JobQueue::new(platform.db.clone(), platform.clock.clone()),
    );
    let host = PluginHost::new(
        dir.join("plugins"),
        platform.settings.clone(),
        Arc::new(crate::common::plugin_fakes::FakeLauncher::new()),
        droppedneedle_plugins::wiring::tick_store(platform),
        library,
    );
    host.load_all();
    host.update_settings("toy", true, std::collections::HashMap::new())
        .expect("plugin enabled");
    host
}

/// What each consumer of the readiness answers for one setup: the
/// readiness itself, Discover's download-client flag, and whether a manual search
/// starts. Requests and the download queue read the same answer as
/// search, through the worker's readiness.
async fn readiness_answers(setup: SourceSetup) -> Vec<bool> {
    use droppedneedle_acquire::downloads::worker::DownloadWorker;
    use droppedneedle_acquire::requests::quota::QuotaLedger;
    use droppedneedle_acquire::search_jobs::store::JobStore;
    use droppedneedle_acquire::search_jobs::{AlbumSearch, SearchJobError, SearchJobs};
    use droppedneedle_catalog::discover::content::IntegrationSettings;

    let (auth, _, user_id) = seed_rig().await;
    let scratch = crate::common::ScratchDir::new("readiness-table");
    let mut _servers = Vec::new();
    let plugins = match setup {
        SourceSetup::Nothing => None,
        SourceSetup::SlskdOnly => {
            let slskd = MockSlskd::start().await.expect("mock slskd starts");
            save_slskd(&auth, &slskd.base_url()).await;
            _servers.push(slskd);
            None
        }
        SourceSetup::SabnzbdOnlyAndDown => {
            auth.config
                .save_secret(DownloadClients {
                    sabnzbd: SabnzbdConnection {
                        enabled: true,
                        url: closed_url().await,
                        api_key: "sab-key".into(),
                        ..SabnzbdConnection::default()
                    },
                    ..DownloadClients::default()
                })
                .await
                .expect("sabnzbd connection saves");
            None
        }
        SourceSetup::PluginOnly => Some(plugin_host_with_download_client(&auth, &scratch)),
    };
    let rig = rig_with(
        &auth,
        "http://127.0.0.1:1",
        "http://127.0.0.1:1",
        None,
        plugins,
        None,
    );
    rig.refresh_probes().await;
    let readiness = SourceReadiness::new(rig.worker_settings.clone());

    let discover = IntegrationSettings::new(&auth.config, Arc::new(readiness.clone()))
        .status()
        .download_client;

    let platform = &auth.platform;
    let db = AcquireDb::new(platform.db.clone(), platform.clock.clone());
    let journal = Arc::new(Journal::new(db.clone(), quiet_ticks()));
    let targets = Arc::new(Targets::new(
        journal.clone(),
        Arc::new(FixedAlbums::default()),
        crate::common::bundles::offline_catalog(&platform.db, auth.deps.clone()),
    ));
    let (library, _) = crate::common::library::library_at(platform);
    let landing = Arc::new(droppedneedle_acquire::landing::LandingService::new(
        journal.clone(),
        Arc::new(
            droppedneedle_acquire::landing::library::LibraryLanding::new(
                &library,
                library.imports.releases.clone(),
            ),
        ),
        platform.settings.live(),
        scratch.join("held"),
        platform.settings.live(),
        platform.settings.live(),
    ));
    let worker = Arc::new(DownloadWorker::new(
        journal,
        rig.worker_settings.clone(),
        readiness.clone(),
        platform.events.clone(),
        Default::default(),
        droppedneedle_acquire::downloads::worker::WorkerPorts {
            landing,
            plugins: rig.plugins.clone(),
            targets: targets.clone(),
            probe_wake: Arc::new(tokio::sync::watch::Sender::new(0)),
        },
    ));
    let jobs = Arc::new(SearchJobs::new(
        JobStore::new(db.clone()),
        worker,
        targets,
        Arc::new(QuotaLedger::unlimited(db).expect("quota ledger")),
        platform.events.clone(),
    ));
    let principal = test_principal(&user_id, Role::User, "sess-1", SessionKind::Standard);
    let search = match jobs
        .start(
            &principal,
            AlbumSearch {
                artist_name: "Aurora Current".to_owned(),
                album_title: "Neon Meridian".to_owned(),
                year: None,
                release_group_mbid: None,
                release_mbid: None,
            },
        )
        .await
    {
        Ok(_) => true,
        Err(SearchJobError::Conflict(_)) => false,
        Err(other) => panic!("search start failed: {other:?}"),
    };

    vec![readiness.can_acquire(), discover, search]
}

/// Whether music can be acquired has one answer. A source counts once it
/// is turned on, whether or not it answers right now, and a plugin
/// download client counts like slskd and SABnzbd. Discover's "set up a download client" prompt and manual search agree
/// on every setup.
#[tokio::test]
async fn every_consumer_agrees_on_whether_music_can_be_acquired() {
    let table = [
        (SourceSetup::Nothing, false),
        (SourceSetup::SlskdOnly, true),
        (SourceSetup::SabnzbdOnlyAndDown, true),
        (SourceSetup::PluginOnly, true),
    ];
    for (setup, can_acquire) in table {
        let answers = readiness_answers(setup).await;
        assert_eq!(
            answers,
            vec![can_acquire; answers.len()],
            "{setup:?}: readiness, Discover and search"
        );
    }
}

/// Stored secrets never surface in Debug: connection keys, the Spotify
/// client secret, per-user tokens, and token grants all render redacted.
#[test]
fn import_secrets_never_logged() {
    let lidarr = LidarrConnectionSettings {
        url: "http://lidarr:8686".to_owned(),
        api_key: "LIDARR-SUPERSECRET".to_owned(),
    };
    let debug = format!("{lidarr:?}");
    assert!(!debug.contains("SUPERSECRET"), "{debug}");

    let spotify = SpotifySettings {
        client_id: "id".to_owned(),
        client_secret: "SPOTIFY-SUPERSECRET".to_owned(),
        enabled: true,
        spotify_redirect_origin: String::new(),
    };
    let debug = format!("{spotify:?}");
    assert!(!debug.contains("SUPERSECRET"), "{debug}");

    let connection = SpotifyConnection {
        access_token: "ACCESS-SUPERSECRET".to_owned(),
        refresh_token: "REFRESH-SUPERSECRET".to_owned(),
        expires_at_unix: 1,
        username: "u".to_owned(),
        spotify_user_id: "s".to_owned(),
        scopes: String::new(),
    };
    let debug = format!("{connection:?}");
    assert!(!debug.contains("SUPERSECRET"), "{debug}");

    let grant = TokenGrant {
        access_token: "ACCESS-SUPERSECRET".to_owned(),
        refresh_token: Some("REFRESH-SUPERSECRET".to_owned()),
        expires_in_secs: 3600,
        scope: None,
    };
    let debug = format!("{grant:?}");
    assert!(!debug.contains("SUPERSECRET"), "{debug}");
}

/// The Spotify playlist the import tests below pull.
const IMPORT_SPOTIFY_PLAYLIST: &str = "sp-playlist-1";

/// Link `user_id` to the mock Spotify with the app settings saved, without
/// going through the OAuth routes.
async fn link_user_for_import(auth: &AuthRig, user_id: &str) {
    ConfigSpotifySettings::new(auth.platform.settings.clone())
        .save(&SpotifySettings {
            client_id: "test-client".to_owned(),
            client_secret: "test-secret".to_owned(),
            enabled: true,
            spotify_redirect_origin: String::new(),
        })
        .await
        .expect("spotify app saves");
    let db = AcquireDb::new(auth.platform.db.clone(), auth.platform.clock.clone());
    SqliteSpotifyLinks::new(db, auth.platform.crypto.clone())
        .upsert(
            user_id,
            &SpotifyConnection {
                access_token: SPOTIFY_TOKEN.to_owned(),
                refresh_token: SPOTIFY_REFRESH.to_owned(),
                expires_at_unix: auth.clock().now_unix() + 3_600,
                username: "Mock Listener".to_owned(),
                spotify_user_id: SPOTIFY_USER_ID.to_owned(),
                scopes: SPOTIFY_SCOPES.to_owned(),
            },
        )
        .await
        .expect("link saves");
}

/// One import service over its own provider set, so a run that met a 429
/// does not leave the next run waiting out that rate row's rest.
fn spotify_import_service(
    auth: &AuthRig,
    api_base: &str,
    accounts_base: &str,
    cover_cdn: Option<&str>,
) -> Arc<SpotifyImportService> {
    let platform = &auth.platform;
    let db = AcquireDb::new(platform.db.clone(), platform.clock.clone());
    let playlists = PlaylistStore::new(CollectionsDb::new(
        platform.db.clone(),
        platform.clock.clone(),
    ));
    let providers = providers_at(platform, api_base, accounts_base, cover_cdn);
    let resolver = Arc::new(AlbumResolver::new(&providers, platform.settings.live()));
    let client = SpotifyClient::new(&providers);
    let queue = JobQueue::new(platform.db.clone(), platform.clock.clone());
    let syncs = droppedneedle_acquire::spotify_sync::store::SyncStore::new(
        platform.db.clone(),
        platform.clock.clone(),
        queue,
    );
    Arc::new(SpotifyImportService::new(
        client,
        Arc::new(ConfigSpotifySettings::new(platform.settings.clone())),
        Arc::new(SqliteSpotifyLinks::new(db.clone(), platform.crypto.clone())),
        Arc::new(CollectionsPlaylistBridge::new(playlists, db.clone())),
        resolver,
        syncs,
        SpotifyAlbumOverrides::new(db),
    ))
}

/// Gives each run of one import job a handler over a fresh provider set.
struct FreshImports {
    runs: Vec<Arc<SpotifyImportJobs>>,
    calls: std::sync::atomic::AtomicUsize,
}

impl JobHandler for FreshImports {
    fn run(&self, job: JobCtx) -> BoxFuture<'static, Outcome> {
        let at = self
            .calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            .min(self.runs.len().saturating_sub(1));
        Arc::clone(&self.runs[at]).run(job)
    }
}

/// Queue the import of [`IMPORT_SPOTIFY_PLAYLIST`] with `runs` handlers,
/// one per run, and start their runner.
async fn queue_fresh_import(
    auth: &AuthRig,
    user_id: &str,
    api_base: &str,
    accounts_base: &str,
    cover_cdn: Option<&str>,
    runs: usize,
) -> (JobQueue, SpotifyImports, PlaylistStore, String) {
    let playlists = PlaylistStore::new(CollectionsDb::new(
        auth.platform.db.clone(),
        auth.platform.clock.clone(),
    ));
    let first = spotify_import_service(auth, api_base, accounts_base, cover_cdn);
    let playlist_id = first
        .ensure_playlist_record(user_id, IMPORT_SPOTIFY_PLAYLIST, "Neon Nights")
        .await
        .expect("playlist record");
    let mut handlers = Vec::with_capacity(runs);
    for at in 0..runs {
        let service = if at == 0 {
            Arc::clone(&first)
        } else {
            spotify_import_service(auth, api_base, accounts_base, cover_cdn)
        };
        handlers.push(Arc::new(SpotifyImportJobs::new(
            service,
            saved_albums_filing(auth),
            Follows::new(
                AcquireDb::new(auth.platform.db.clone(), auth.platform.clock.clone()),
                auth.platform.events.clone(),
            ),
            auth.platform.events.clone(),
        )));
    }
    let queue = JobQueue::new(auth.platform.db.clone(), auth.platform.clock.clone());
    start_runners(
        &queue,
        &auth.platform.supervisor,
        Handlers::default().with(
            SPEC,
            Arc::new(FreshImports {
                runs: handlers,
                calls: std::sync::atomic::AtomicUsize::new(0),
            }),
        ),
    )
    .expect("import runner starts");
    let imports = SpotifyImports::new(auth.platform.db.clone(), queue.clone());
    imports
        .start(user_id, IMPORT_SPOTIFY_PLAYLIST, &playlist_id)
        .await
        .expect("import queues");
    (queue, imports, playlists, playlist_id)
}

/// A 429 on the playlist's songs leaves the job queued for the wait
/// Spotify named; once past it the same import finishes and writes its
/// rows.
#[tokio::test]
async fn spotify_import_job_retries_on_rate_limit_and_finishes() {
    let (auth, _admin_id, user_id) = seed_rig().await;
    let (api, accounts, covers, recorder) = serve_spotify().await.expect("mock serves");
    let _musicbrainz = serve_musicbrainz(&auth).await;
    link_user_for_import(&auth, &user_id).await;
    recorder.limit_playlist_items(1, 60);
    let (queue, imports, playlists, playlist_id) = queue_fresh_import(
        &auth,
        &user_id,
        &api.base_url,
        &accounts.base_url,
        Some(&covers.base_url),
        2,
    )
    .await;
    let key = import_job_key(&user_id, IMPORT_SPOTIFY_PLAYLIST);

    let queued = after_commits(&auth.platform.db, "the import is paced", || {
        let queue = queue.clone();
        let key = key.clone();
        async move {
            queue
                .latest(KIND, &key)
                .await
                .expect("job reads")
                .filter(|row| row.state == State::Queued && row.attempts == 1)
        }
    })
    .await;
    let now = auth.clock().now_ms();
    assert_eq!(
        queued.last_error.as_deref(),
        Some(RATE_LIMITED),
        "the job says Spotify limited it"
    );
    assert_eq!(
        queued.not_before_at,
        now + 60_000,
        "the job waits the retry-after Spotify named"
    );
    assert_eq!(
        imports
            .state(&user_id, IMPORT_SPOTIFY_PLAYLIST)
            .await
            .expect("state reads"),
        Some(ImportState::Running),
        "the import is still queued"
    );

    auth.clock().advance(60_001);
    queue.wake();
    let done = after_commits(&auth.platform.db, "the import finishes", || {
        let imports = imports.clone();
        let user_id = user_id.clone();
        async move {
            match imports
                .state(&user_id, IMPORT_SPOTIFY_PLAYLIST)
                .await
                .expect("state reads")
            {
                Some(ImportState::Running) | None => None,
                Some(done) => Some(done),
            }
        }
    })
    .await;
    assert_eq!(done, ImportState::Done);
    assert_eq!(
        playlist_rows(&playlists, &user_id, &playlist_id)
            .await
            .len(),
        2,
        "the retried import writes its songs"
    );
}

/// Three 429s in a row spend every attempt and leave the job failed as
/// rate limited, not as an unknown error.
#[tokio::test]
async fn spotify_import_job_exhausts_attempts_on_rate_limits() {
    let (auth, _admin_id, user_id) = seed_rig().await;
    let (api, accounts, covers, recorder) = serve_spotify().await.expect("mock serves");
    let _musicbrainz = serve_musicbrainz(&auth).await;
    link_user_for_import(&auth, &user_id).await;
    recorder.limit_playlist_items(3, 60);
    let (queue, imports, _playlists, _playlist_id) = queue_fresh_import(
        &auth,
        &user_id,
        &api.base_url,
        &accounts.base_url,
        Some(&covers.base_url),
        3,
    )
    .await;
    let key = import_job_key(&user_id, IMPORT_SPOTIFY_PLAYLIST);

    for attempt in 1..=3u32 {
        if attempt > 1 {
            auth.clock().advance(60_001);
            queue.wake();
        }
        let row = after_commits(&auth.platform.db, "the import spends its attempt", || {
            let queue = queue.clone();
            let key = key.clone();
            async move {
                queue
                    .latest(KIND, &key)
                    .await
                    .expect("job reads")
                    .filter(|row| {
                        (row.state == State::Queued && row.attempts == attempt)
                            || (row.state == State::Failed && row.attempts == attempt)
                    })
            }
        })
        .await;
        assert_eq!(
            row.last_error.as_deref(),
            Some(RATE_LIMITED),
            "attempt {attempt}"
        );
        if attempt < 3 {
            assert_eq!(row.state, State::Queued, "attempt {attempt}");
            assert_eq!(
                row.not_before_at,
                auth.clock().now_ms() + 60_000,
                "attempt {attempt} waits the retry-after"
            );
        } else {
            assert_eq!(row.state, State::Failed, "the last attempt fails");
        }
    }

    assert_eq!(
        imports
            .state(&user_id, IMPORT_SPOTIFY_PLAYLIST)
            .await
            .expect("state reads"),
        Some(ImportState::Error {
            reason: ImportFailureReason::RateLimited
        }),
        "exhausted rate limits read as rate limited"
    );
}

#[tokio::test]
async fn spotify_failed_maps_403_and_404_distinctly() {
    use axum::routing::get;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (auth, admin_id, user_id) = seed_rig().await;
    let (_default_api, accounts, covers, recorder) = serve_spotify().await.expect("mock serves");

    // Local loopback Spotify API returning 403 on call 0 and 404 on call 1,
    // each with an upstream body marker that must never leak.
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_handler = Arc::clone(&calls);
    let custom_api = Router::new()
        .route(
            "/me",
            get(|| async {
                axum::Json(json!({
                    "id": SPOTIFY_USER_ID,
                    "display_name": "Mock Listener",
                }))
            }),
        )
        .route(
            "/me/playlists",
            get(move || {
                let calls = Arc::clone(&calls_handler);
                async move {
                    match calls.fetch_add(1, Ordering::SeqCst) {
                        0 => (
                            StatusCode::FORBIDDEN,
                            r#"{"error":{"status":403,"message":"SECRET_UPSTREAM_403"}}"#,
                        ),
                        _ => (
                            StatusCode::NOT_FOUND,
                            r#"{"error":{"status":404,"message":"SECRET_UPSTREAM_404"}}"#,
                        ),
                    }
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api_base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, custom_api).await;
    });

    let bundle = rig_for(&auth, &api_base, &accounts.base_url, Some(&covers.base_url));
    seed_spotify_app(bundle.deps.clone(), &admin_id).await;
    link_spotify(bundle.deps.clone(), &recorder, &user_id).await;
    let app = || authed_app(bundle.deps.clone(), &user_id, Role::User);

    let (status_403, body_403) = get_json(app(), "/api/v3/acquire/spotify/playlists").await;
    assert_eq!(status_403, StatusCode::FORBIDDEN, "{body_403}");
    assert_eq!(body_403["error"]["code"], "FORBIDDEN", "{body_403}");
    assert!(
        !body_403.to_string().contains("SECRET_UPSTREAM_403"),
        "403 leaked upstream body: {body_403}"
    );

    let (status_404, body_404) = get_json(app(), "/api/v3/acquire/spotify/playlists").await;
    assert_eq!(status_404, StatusCode::NOT_FOUND, "{body_404}");
    assert_eq!(body_404["error"]["code"], "NOT_FOUND", "{body_404}");
    assert!(
        !body_404.to_string().contains("SECRET_UPSTREAM_404"),
        "404 leaked upstream body: {body_404}"
    );

    server.abort();
}
