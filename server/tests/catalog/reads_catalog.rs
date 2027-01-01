//! Artist and album pages and MusicBrainz-backed search, behind the real
//! session gate, against recorded provider payloads served from a
//! loopback fixture server (tests/fixtures/catalog). One test per page,
//! the MusicBrainz outage fallback, and a bad id refused.

use crate::common::Probe;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, Uri},
    middleware,
};
use droppedneedle_auth::LibrarySetting;
use droppedneedle_auth::session::middleware::require_session;
use droppedneedle_auth::session::store::SessionKind;
use droppedneedle_auth::users::models::LastFmConnection;
use droppedneedle_auth::users::roles::Role;
use droppedneedle_catalog::local::view::LibraryView;
use droppedneedle_catalog::metadata::{
    self, Catalog, CatalogDeps,
    library::LocalCatalog,
    upstream::{CatalogSettings, Upstream},
};
use droppedneedle_catalog::search::{self, SearchDeps, service::SearchService};
use droppedneedle_kernel::runtime_config::secret_sections::AdvancedSettings;
use droppedneedle_kernel::runtime_config::sections::UserPreferences;
use droppedneedle_providers::Providers;
use serde_json::{Value, json};
use std::path::Path;
use tower::ServiceExt as _;

use crate::common::TestApp;
use crate::common::auth::{AuthRig, test_principal, with_test_principal};
use crate::common::bundles::TestCatalogSettings;

const TOKEN: &str = "dn-catalog-test-token-000000000001";
/// The test user: the rig's id for `ada`.
const USER: &str = "user-ada";

/// [`USER`]'s own library, which sees the whole server.
fn user_view() -> LibraryView {
    LibraryView::of_app(USER, Role::User, LibrarySetting::WHOLE)
}

const ARTIST: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
const OK_COMPUTER: &str = "b1392450-e666-3926-a536-22c65f834433";
const KID_A: &str = "1c6d2e3b-0a5f-4d8e-9f3a-5d6e8b2c4a10";
const LIVE: &str = "2d7e3f4c-1b6a-4e9f-8a4b-6e7f9c3d5b21";
const RELEASE_CD: &str = "6b1c7d8a-5f0e-4cd3-8e8f-0c1d3a7b9f65";
const UNKNOWN_ALBUM: &str = "00000000-1111-4222-8333-444444444444";
const DUMMY_RELEASE: &str = "3c4d5e6f-7a8b-4c9d-8e0f-1a2b3c4d5e6f";
const DUMMY_GROUP: &str = "4d5e6f70-8b9c-4dae-9f10-2b3c4d5e6f70";
/// Ben Caplan & The Casual Smokers: credited on two releases, on no
/// release group.
const BAND: &str = "2fe9cf1f-8019-496e-870c-24f16d4d36c1";
/// The band's album, its release group credited to Ben Caplan alone.
const BAND_ALBUM: &str = "deb08635-0f11-4b87-b211-66479b61385f";
/// Portishead, as the recorded ListenBrainz and Last.fm answers name them.
const PORTISHEAD_ID: &str = "b7539c32-53e7-4908-bda3-81449c367da6";

fn fixture(name: &str) -> String {
    let path = format!(
        "{}/tests/fixtures/catalog/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("fixture {path}: {error}"))
}

fn upstream_fixture(key: &str) -> String {
    let all: Value = serde_json::from_str(&fixture("upstreams.json")).unwrap();
    all[key].to_string()
}

/// A recorded answer from `tests/fixtures/{provider}`.
fn recorded(provider: &str, name: &str) -> String {
    let path = format!(
        "{}/tests/fixtures/{provider}/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("fixture {path}: {error}"))
}

fn audiodb_fixture(name: &str) -> String {
    recorded("audiodb", name)
}

fn wikidata_fixture(name: &str) -> String {
    recorded("wikidata", name)
}

/// The Radiohead intro in the recorded Wikipedia answer (a placeholder for
/// the article's text).
const WIKIPEDIA_INTRO: &str = "Placeholder intro text for the Radiohead article.";
/// The 1280 px thumbnail in the recorded Commons answer for Radiohead's
/// picture.
const COMMONS_THUMB: &str = "https://thumb.wikimedia.org/wikipedia/commons/thumb/a/a1/RadioheadO2211125_composite.jpg/1280px-RadioheadO2211125_composite.jpg?utm_source=commons.wikimedia.org&utm_campaign=imageinfo&utm_content=thumbnail";
/// Radiohead's thumbnail in the recorded TheAudioDB answer.
const AUDIODB_THUMB: &str =
    "https://r2.theaudiodb.com/images/media/artist/thumb/35poth1668098458.jpg";

/// One canned upstream answer: a path, optionally one query parameter that
/// must be present (with a value containing the given text), and the
/// recorded body.
struct Route {
    path: String,
    param: Option<(&'static str, &'static str)>,
    status: u16,
    body: String,
}

/// Loopback server answering the recorded payloads and counting hits per
/// path, so tests can see what reached "the network".
#[derive(Clone)]
struct Fixtures {
    base: String,
    hits: Arc<Mutex<HashMap<String, usize>>>,
}

impl Fixtures {
    async fn start() -> Self {
        Self::start_with(routes()).await
    }

    async fn start_with(routes: Vec<Route>) -> Self {
        let routes = Arc::new(routes);
        let hits: Arc<Mutex<HashMap<String, usize>>> = Arc::default();
        let counter = hits.clone();
        let app = axum::Router::new().fallback(move |uri: Uri| {
            let routes = routes.clone();
            let counter = counter.clone();
            async move {
                let query = axum::extract::Query::<HashMap<String, String>>::try_from_uri(&uri)
                    .map(|query| query.0)
                    .unwrap_or_default();
                *counter
                    .lock()
                    .unwrap()
                    .entry(uri.path().to_owned())
                    .or_default() += 1;
                let found = routes.iter().find(|route| {
                    route.path == uri.path()
                        && route.param.is_none_or(|(key, wanted)| {
                            query.get(key).is_some_and(|value| value.contains(wanted))
                        })
                });
                // Anything else is a bare 404. It stands in for answers never
                // recorded, such as Special:EntityData for an unknown id,
                // which the client reads as absence without decoding.
                match found {
                    Some(route) => (
                        StatusCode::from_u16(route.status).unwrap(),
                        [("content-type", "application/json")],
                        route.body.clone(),
                    ),
                    None => (
                        StatusCode::NOT_FOUND,
                        [("content-type", "application/json")],
                        "{\"error\":\"Not Found\"}".to_owned(),
                    ),
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self { base, hits }
    }

    fn hits(&self, path: &str) -> usize {
        self.hits.lock().unwrap().get(path).copied().unwrap_or(0)
    }

    /// The providers with every catalog provider on this server.
    fn providers(&self, http: &droppedneedle_kernel::http_client::HttpClientFactory) -> Providers {
        Providers::unpaced_at(
            Arc::new(droppedneedle_providers::ReqwestWire::new(http)),
            droppedneedle_providers::ProviderEndpoints {
                listenbrainz: format!("{}/lb", self.base),
                listenbrainz_labs: format!("{}/labs", self.base),
                lastfm: format!("{}/lastfm/2.0/", self.base),
                audiodb: format!("{}/audiodb", self.base),
                wikidata: format!("{}/wikidata", self.base),
                wikipedia: format!("{}/wikipedia-{{lang}}", self.base),
                commons: format!("{}/commons", self.base),
                itunes: format!("{}/itunes/search", self.base),
                lrclib: format!("{}/lrclib", self.base),
                ..droppedneedle_providers::ProviderEndpoints::closed()
            },
        )
    }
}

fn routes() -> Vec<Route> {
    let route = |path: String, param, body: String| Route {
        path,
        param,
        status: 200,
        body,
    };
    vec![
        route(
            format!("/mb/ws/2/artist/{ARTIST}"),
            None,
            fixture("mb_artist.json"),
        ),
        route(
            "/mb/ws/2/release-group".to_owned(),
            Some(("artist", ARTIST)),
            fixture("mb_artist_release_groups.json"),
        ),
        route(
            "/mb/ws/2/release-group".to_owned(),
            Some(("artist", BAND)),
            json!({"release-group-count": 0, "release-group-offset": 0, "release-groups": []})
                .to_string(),
        ),
        // Only the band's releases: every other artist browses as missing.
        route(
            "/mb/ws/2/release".to_owned(),
            Some(("artist", BAND)),
            fixture("mb_artist_releases_band.json"),
        ),
        route(
            "/mb/ws/2/release-group".to_owned(),
            Some(("query", "")),
            fixture("mb_search_release_groups.json"),
        ),
        route(
            "/mb/ws/2/artist".to_owned(),
            Some(("query", "")),
            fixture("mb_search_artists.json"),
        ),
        route(
            format!("/mb/ws/2/release-group/{OK_COMPUTER}"),
            None,
            fixture("mb_release_group.json"),
        ),
        route(
            format!("/mb/ws/2/release/{RELEASE_CD}"),
            None,
            fixture("mb_release_cd.json"),
        ),
        route(
            "/audiodb/123/artist-mb.php".to_owned(),
            Some(("i", ARTIST)),
            audiodb_fixture("artist_mb_found.json"),
        ),
        route("/wikidata/w/api.php".to_owned(), Some(("ids", "Q44190")), {
            let mut entity: serde_json::Value =
                serde_json::from_str(&wikidata_fixture("entity_found.json")).unwrap();
            let claims: serde_json::Value =
                serde_json::from_str(&wikidata_fixture("claims_p18_found.json")).unwrap();
            entity["entities"]["Q44190"]["claims"] = claims["claims"].clone();
            entity.to_string()
        }),
        route(
            "/wikipedia-en/w/api.php".to_owned(),
            Some(("prop", "extracts")),
            wikidata_fixture("extract_found.json"),
        ),
        route(
            "/commons/w/api.php".to_owned(),
            Some(("prop", "imageinfo")),
            wikidata_fixture("commons_imageinfo_credit.json"),
        ),
        route(
            "/labs/similar-artists/json".to_owned(),
            Some(("artist_mbids", ARTIST)),
            upstream_fixture("labs_similar_artists"),
        ),
        route(
            "/lb/1/popularity/artist".to_owned(),
            None,
            upstream_fixture("lb_artist_popularity"),
        ),
        route(
            format!("/lb/1/popularity/top-release-groups-for-artist/{ARTIST}"),
            None,
            upstream_fixture("lb_top_release_groups"),
        ),
        // ListenBrainz popularity often answers empty; Last.fm fills in.
        route(
            format!("/lb/1/popularity/top-recordings-for-artist/{ARTIST}"),
            None,
            "[]".to_owned(),
        ),
        route(
            "/lastfm/2.0/".to_owned(),
            Some(("method", "artist.getTopTracks")),
            upstream_fixture("lastfm_artist_top_tracks"),
        ),
        route(
            "/lastfm/2.0/".to_owned(),
            Some(("method", "artist.getInfo")),
            upstream_fixture("lastfm_artist_info"),
        ),
        route(
            "/lastfm/2.0/".to_owned(),
            Some(("method", "artist.getSimilar")),
            json!({"similarartists": {"artist": [{
                "name": "Portishead",
                "mbid": PORTISHEAD_ID,
                "match": "1",
            }]}})
            .to_string(),
        ),
        route(
            "/lastfm/2.0/".to_owned(),
            Some(("mbid", ARTIST)),
            upstream_fixture("lastfm_artist_top_albums"),
        ),
        route(
            "/lastfm/2.0/".to_owned(),
            Some(("method", "artist.getTopAlbums")),
            upstream_fixture("lastfm_similar_artist_top_albums"),
        ),
        route(
            format!("/mb/ws/2/release/{DUMMY_RELEASE}"),
            None,
            upstream_fixture("mb_release_dummy"),
        ),
        route(
            "/itunes/search".to_owned(),
            Some(("term", "OK Computer")),
            upstream_fixture("itunes_search"),
        ),
    ]
}

/// Live settings for the tests: MusicBrainz as a mirror at `mb_url`,
/// ListenBrainz on, US store region, everything else at its defaults.
fn test_settings(mb_url: impl Into<String>) -> crate::common::bundles::TestCatalogSettings {
    crate::common::bundles::TestCatalogSettings::mirror(mb_url)
        .with_listenbrainz(true)
        .with_store_region(Some("US"))
}

/// The catalog over `upstream` and the migrated database in `dir`, with no
/// follow store and no plugins, its image warms queued on that database's
/// jobs table.
fn catalog_on(upstream: Upstream, dir: &crate::common::ScratchDir) -> Catalog {
    let db =
        droppedneedle_kernel::db::Db::open_for_tests(&dir.join("app.db")).expect("database opens");
    let sources = crate::common::bundles::quiet_page_sources(
        &db,
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    Catalog::new(upstream, LocalCatalog::new(db), sources)
}

/// The library: Radiohead with OK Computer (identified as the CD edition,
/// one indexed track), an unidentified bootleg, and an open request for
/// Kid A.
fn seed_library(app_db: &Path) {
    let statements = [
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
         VALUES ('artist-radiohead', 'Radiohead', 'radiohead', 'group', 0, 0)"
            .to_owned(),
        format!(
            "INSERT INTO local_artist_external_identities \
             (local_artist_id, provider, provider_artist_id, decision_source, selected_at) \
             VALUES ('artist-radiohead', 'musicbrainz', '{ARTIST}', 'manual', 0)"
        ),
        "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_name, album_artist_name_folded, album_artist_id, year, \
         grouping_source, created_at, updated_at) VALUES \
         ('album-okc', 'root-1', 'g-okc', 'OK Computer', 'ok computer', 'Radiohead', \
         'radiohead', 'artist-radiohead', 1997, 'manual', 0, 0), \
         ('album-bootleg', 'root-1', 'g-boot', 'OK Computer Live Bootleg', \
         'ok computer live bootleg', 'Radiohead', 'radiohead', 'artist-radiohead', 1998, \
         'manual', 1, 1)"
            .to_owned(),
        "INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) \
         VALUES ('album-okc', 0, 'artist-radiohead', 'primary'), \
         ('album-bootleg', 0, 'artist-radiohead', 'primary')"
            .to_owned(),
        format!(
            "INSERT INTO local_album_external_identities \
             (local_album_id, provider, release_group_mbid, release_mbid, decision_source, \
             selected_at) VALUES ('album-okc', 'musicbrainz', '{OK_COMPUTER}', '{RELEASE_CD}', \
             'automatic', 0)"
        ),
        "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
         path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
         artist_name, artist_name_folded, album_title, album_title_folded, disc_number, \
         track_number, duration_seconds, file_format, ingest_source, imported_at, \
         membership_source) VALUES ('track-airbag', 'album-okc', 'root-1', \
         '/music/airbag.flac', 'airbag.flac', 'hash-1', 1000, 0, 'stat-1', 'Airbag', 'airbag', \
         'Radiohead', 'radiohead', 'OK Computer', 'ok computer', 1, 1, 284.0, 'flac', 'scan', \
         0, 'manual'), ('track-bootleg', 'album-bootleg', 'root-1', '/music/bootleg.flac', \
         'bootleg.flac', 'hash-2', 1000, 0, 'stat-2', 'Lucky', 'lucky', 'Radiohead', \
         'radiohead', 'OK Computer Live Bootleg', 'ok computer live bootleg', 1, 1, 260.0, \
         'flac', 'scan', 0, 'manual')"
            .to_owned(),
        format!(
            "INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, artist_name, \
             album_title, requested_at, status, request_kind) VALUES \
             ('{KID_A}', '{KID_A}', 'Radiohead', 'Kid A', 1788220800000, 'pending', \
             'album')"
        ),
        // Radiohead also guests on someone else's album.
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
         VALUES ('artist-host', 'Host Band', 'host band', 'group', 0, 0)"
            .to_owned(),
        "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_name, album_artist_name_folded, album_artist_id, grouping_source, \
         created_at, updated_at) VALUES ('album-host', 'root-1', 'g-host', 'Guest Spot', \
         'guest spot', 'Host Band', 'host band', 'artist-host', 'manual', 0, 0)"
            .to_owned(),
        "INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) \
         VALUES ('album-host', 0, 'artist-host', 'primary')"
            .to_owned(),
        "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
         path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
         artist_name, artist_name_folded, album_title, album_title_folded, disc_number, \
         track_number, duration_seconds, file_format, ingest_source, imported_at, \
         membership_source) VALUES ('track-host', 'album-host', 'root-1', '/music/host.flac', \
         'host.flac', 'hash-host', 1000, 0, 'stat-host', 'Duet', 'duet', 'Host Band', \
         'host band', 'Guest Spot', 'guest spot', 1, 1, 200.0, 'flac', 'scan', 0, 'manual')"
            .to_owned(),
        "INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
         VALUES ('track-host', 0, 'artist-radiohead', 'guest')"
            .to_owned(),
    ];
    for statement in statements {
        app_db.exec(&statement, []);
    }
}

/// Link the test user's ListenBrainz account: ListenBrainz gives an
/// artist's popular songs and albums only to a linked account.
async fn link_listenbrainz(rig: &AuthRig) {
    crate::common::listening_store(&rig.platform)
        .save_listenbrainz(USER, "ada-lb", "ada-token")
        .await
        .expect("ListenBrainz link");
}

/// The catalog and search routes behind the session gate and request
/// scope, with MusicBrainz at `mb_url`. The test user has a Last.fm key
/// and a linked ListenBrainz account, and is signed in with [`TOKEN`]. Hold the rig and the app while the
/// router serves: the rig's database and the request wrapper go with them.
async fn app_with(fixtures: &Fixtures, mb_url: String) -> (axum::Router, (AuthRig, TestApp)) {
    app_seeded(fixtures, mb_url, &[]).await
}

/// As [`app_with`], with `extra` statements run after the shared seed.
async fn app_seeded(
    fixtures: &Fixtures,
    mb_url: String,
    extra: &[String],
) -> (axum::Router, (AuthRig, TestApp)) {
    app_seeded_with_settings(fixtures, test_settings(mb_url), extra).await
}

/// As [`app_seeded`], with the catalog settings the test needs.
async fn app_seeded_with_settings(
    fixtures: &Fixtures,
    settings: TestCatalogSettings,
    extra: &[String],
) -> (axum::Router, (AuthRig, TestApp)) {
    let (app_db, dir) = crate::common::migrated_file("reads-catalog");
    seed_library(&app_db);
    for statement in extra {
        app_db.exec(statement, []);
    }
    let rig = AuthRig::new("reads-catalog").await;
    rig.seed_user("ada", Role::User).await;
    link_listenbrainz(&rig).await;
    rig.sign_in(USER, TOKEN).await;
    let sealed = rig.deps.crypto.encrypt("test-lastfm-key").unwrap();
    rig.deps
        .lastfm
        .upsert(
            USER,
            LastFmConnection {
                configured: true,
                api_key_encrypted: Some(sealed),
                ..LastFmConnection::default()
            },
        )
        .await
        .unwrap();
    let http = droppedneedle_kernel::http_client::HttpClientFactory::new().unwrap();
    let upstream = Upstream::new(
        Arc::new(fixtures.providers(&http)),
        Arc::new(settings),
        crate::common::listening_store(&rig.platform),
    );
    let catalog = catalog_on(upstream, &dir);
    let search = SearchDeps::new(
        SearchService::new(
            droppedneedle_kernel::db::Db::open_for_tests(&app_db).unwrap(),
            catalog.clone(),
        ),
        Arc::new(droppedneedle_catalog::test_support::UnconfiguredEnrichment),
    );
    let scope = TestApp::start("reads-catalog").await;
    let app = scope
        .request_scope(
            metadata::routes()
                .with_state(CatalogDeps { catalog })
                .into_router()
                .merge(search::routes().with_state(search).into_router())
                .layer(middleware::from_fn_with_state(
                    rig.session_gate(),
                    require_session,
                )),
        )
        .fallback(droppedneedle::handlers::fallback_404);
    (app, (rig, scope))
}

async fn app(fixtures: &Fixtures) -> (axum::Router, (AuthRig, TestApp)) {
    app_with(fixtures, format!("{}/mb/ws/2", fixtures.base)).await
}

async fn call(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
) -> (StatusCode, Value) {
    let (status, _, body) = call_full(app, method, uri, token).await;
    (status, body)
}

/// As [`call`], with the response headers.
async fn call_full(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, headers, body)
}

async fn get(app: &axum::Router, uri: &str) -> Value {
    let (status, body) = call(app, Method::GET, uri, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    body
}

fn titles(items: &Value) -> Vec<&str> {
    items
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["title"].as_str().unwrap())
        .collect()
}

// Label names are display only. Catalogue pages keep exact release identities,
// co-labels and opaque pagination; only the held edition can be bulk-added.
#[tokio::test]
async fn labels_keep_identity_pages_cache_and_exact_holdings() {
    const LABEL: &str = "11111111-1111-4111-8111-111111111111";
    let mut listing: Value =
        serde_json::from_str(include_str!("../fixtures/catalog/mb_label_releases.json")).unwrap();
    listing["releases"][0]["id"] = json!(RELEASE_CD);
    let mut second = listing.clone();
    second["release-offset"] = json!(1);
    second["releases"][0]["id"] = json!("44444444-4444-4444-8444-444444444444");
    let fixtures = Fixtures::start_with(vec![
        Route {
            path: "/mb/ws/2/label".to_owned(),
            param: None,
            status: 200,
            body: include_str!("../fixtures/catalog/mb_label_search.json").to_owned(),
        },
        Route {
            path: format!("/mb/ws/2/label/{LABEL}"),
            param: None,
            status: 200,
            body: json!({"id": LABEL, "name": "Example Records"}).to_string(),
        },
        Route {
            path: "/mb/ws/2/release".to_owned(),
            param: Some(("offset", "0")),
            status: 200,
            body: listing.to_string(),
        },
        Route {
            path: "/mb/ws/2/release".to_owned(),
            param: Some(("offset", "1")),
            status: 200,
            body: second.to_string(),
        },
    ])
    .await;
    let (app, _auth) = app(&fixtures).await;
    let uri = "/api/v3/labels?q=Example&limit=100";
    let (found, _) = tokio::join!(get(&app, uri), get(&app, uri));
    assert_eq!(found["items"].as_array().unwrap().len(), 2);
    assert_ne!(found["items"][0]["id"], found["items"][1]["id"]);
    assert_eq!(found["items"][0]["name"], found["items"][1]["name"]);
    get(&app, uri).await;
    assert_eq!(
        fixtures.hits("/mb/ws/2/label"),
        1,
        "search reads the shared cache"
    );
    let identity = get(&app, &format!("/api/v3/labels/{LABEL}")).await;
    assert_eq!(identity["id"], LABEL);
    let uri = format!("/api/v3/labels/{LABEL}/releases?limit=1");
    let page = get(&app, &uri).await;
    assert_eq!(page["total"], 2);
    assert_eq!(page["items"][0]["local_album_id"], "album-okc");
    assert_eq!(page["items"][0]["place"], "yours");
    assert_eq!(page["items"][0]["labels"].as_array().unwrap().len(), 2);
    assert_eq!(page["items"][0]["labels"][0]["catalog_number"], "EX001");
    get(&app, &uri).await;
    assert_eq!(fixtures.hits("/mb/ws/2/release"), 1);
    let next = get(
        &app,
        &format!("{uri}&cursor={}", page["next_cursor"].as_str().unwrap()),
    )
    .await;
    assert_eq!(next["next_cursor"], Value::Null);
    assert_eq!(
        next["items"][0]["place"], "not_held",
        "another edition in the same group is not held"
    );
    assert_eq!(next["items"][0]["local_album_id"], Value::Null);
    for uri in [
        "/api/v3/labels?q=Example",
        "/api/v3/labels/11111111-1111-4111-8111-111111111111/releases",
    ] {
        assert_eq!(
            call(&app, Method::GET, uri, None).await.0,
            StatusCode::UNAUTHORIZED
        );
    }
    let before = fixtures.hits("/mb/ws/2/release");
    assert_eq!(
        call(
            &app,
            Method::GET,
            &format!("{uri}&cursor=invalid"),
            Some(TOKEN)
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(
            &app,
            Method::GET,
            "/api/v3/labels/not-an-id/releases",
            Some(TOKEN)
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        fixtures.hits("/mb/ws/2/release"),
        before,
        "bad inputs never dial out"
    );
}

#[tokio::test]
async fn artist_header_reads_musicbrainz_once_and_flags_the_library() {
    let fixtures = Fixtures::start().await;
    let (app, _auth) = app(&fixtures).await;

    let uri = format!("/api/v3/artists/{}", ARTIST.to_uppercase());
    let body = get(&app, &uri).await;
    assert_eq!(body["name"], "Radiohead");
    assert_eq!(body["musicbrainz_id"], ARTIST);
    assert_eq!(body["type"], "Group");
    assert_eq!(body["country"], "GB");
    assert_eq!(body["life_span"]["begin"], "1991");
    assert_eq!(
        body["tags"],
        json!(["rock", "alternative rock", "art rock"])
    );
    assert_eq!(body["aliases"], json!(["On a Friday"]));
    let labels: Vec<&str> = body["external_links"]
        .as_array()
        .unwrap()
        .iter()
        .map(|link| link["label"].as_str().unwrap())
        .collect();
    assert_eq!(labels, ["Official Website", "Instagram", "Bandcamp"]);
    assert_eq!(body["in_library"], true);
    assert_eq!(body["source"], "musicbrainz");
    assert!(body["service_status"].is_null());
    assert_eq!(titles(&body["albums"]), ["Kid A", "OK Computer"]);
    assert_eq!(titles(&body["eps"]), ["My Iron Lung"]);
    assert_eq!(titles(&body["singles"]), ["Creep"]);
    assert_eq!(body["albums"][1]["in_library"], true);
    assert_eq!(body["release_group_count"], 6);
    assert_eq!(body["appears_in_library"], true);
    assert_eq!(body["followed"], false);
    assert_eq!(body["auto_download_state"], "none");

    get(&app, &uri).await;
    assert_eq!(
        fixtures.hits(&format!("/mb/ws/2/artist/{ARTIST}")),
        1,
        "the second load is served from the cache"
    );

    let stores = get(&app, &format!("/api/v3/artists/{ARTIST}/purchase-options")).await;
    assert_eq!(
        stores,
        json!({
            "links": [
                {"store": "bandcamp", "label": "Bandcamp", "url": "https://radiohead.bandcamp.com/", "kind": "digital"},
                {"store": "other", "label": "store.radiohead.com", "url": "https://store.radiohead.com/", "kind": "physical"}
            ],
            "bandcamp_search_url": "https://bandcamp.com/search?q=Radiohead&item_type=b"
        })
    );

    // An id that is no MusicBrainz id is refused before MusicBrainz.
    let (status, body) = call(&app, Method::GET, "/api/v3/artists/radiohead", Some(TOKEN)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a bad id");
    assert_eq!(body["error"]["code"], "INVALID_INPUT", "a bad id");
    assert_eq!(
        fixtures.hits("/mb/ws/2/artist/radiohead"),
        0,
        "bad ids never reach MusicBrainz"
    );
}

/// The artist header's TheAudioDB images and fanart come from the fill,
/// kept under the key they were asked with. TheAudioDB's free key allows
/// one call every two seconds, so a cold header answers its biography and
/// portrait without asking it, and shows the images once the background
/// fill has stored them. Once the saved key changes, art kept under the
/// old key is not served, and the new key is asked.
#[tokio::test]
async fn audiodb_art_comes_from_the_fill_under_its_key() {
    let mut routes = routes();
    routes.push(Route {
        path: "/audiodb/premium-key/artist-mb.php".to_owned(),
        param: Some(("i", ARTIST)),
        status: 200,
        body: audiodb_fixture("artist_mb_not_found.json"),
    });
    let fixtures = Fixtures::start_with(routes).await;
    let (_db, dir) = crate::common::migrated_file("reads-catalog-header");
    let rig = AuthRig::new("reads-catalog-header").await;
    let http = droppedneedle_kernel::http_client::HttpClientFactory::new().unwrap();
    let settings =
        Arc::new(test_settings(format!("{}/mb/ws/2", fixtures.base)).with_dynamic_audiodb_key(""));
    let catalog = catalog_on(
        Upstream::new(
            Arc::new(fixtures.providers(&http)),
            settings.clone(),
            crate::common::listening_store(&rig.platform),
        ),
        &dir,
    );

    let cold = catalog.artist_extended(ARTIST).await.unwrap();
    assert_eq!(
        cold.description.as_deref(),
        Some(WIKIPEDIA_INTRO),
        "cold header"
    );
    assert_eq!(cold.image.as_deref(), Some(COMMONS_THUMB), "cold header");
    assert_eq!(cold.images, Default::default(), "cold header");
    assert_eq!(
        fixtures.hits("/audiodb/123/artist-mb.php"),
        0,
        "the header never dials out to TheAudioDB"
    );

    assert!(
        catalog.fill_artist_images(ARTIST).await,
        "the free key's fill stores them"
    );
    let warm = catalog.artist_extended(ARTIST).await.unwrap();
    assert_eq!(
        warm.images.thumb_url.as_deref(),
        Some(AUDIODB_THUMB),
        "after the fill"
    );
    assert_eq!(
        fixtures.hits("/audiodb/123/artist-mb.php"),
        1,
        "after the fill"
    );

    settings.set_audiodb_key("premium-key");
    catalog.fill_artist_images(ARTIST).await;
    let premium = catalog.artist_extended(ARTIST).await.unwrap();
    assert_eq!(
        fixtures.hits("/audiodb/premium-key/artist-mb.php"),
        1,
        "another key"
    );
    assert_eq!(premium.images.thumb_url, None, "another key");
}

#[tokio::test]
async fn discography_filters_flags_and_pages() {
    let fixtures = Fixtures::start().await;
    let (app, _auth) = app(&fixtures).await;

    let first = get(&app, &format!("/api/v3/artists/{ARTIST}/releases?limit=3")).await;
    assert_eq!(titles(&first["albums"]), ["Kid A", "OK Computer"]);
    assert_eq!(titles(&first["eps"]), ["My Iron Lung"]);
    assert!(first["singles"].as_array().unwrap().is_empty());
    assert_eq!(first["albums"][0]["requested"], true);
    assert_eq!(first["albums"][1]["in_library"], true);
    assert_eq!(first["albums"][1]["requested"], false);
    assert_eq!(first["returned_count"], 3);
    assert_eq!(first["next_offset"], 3);
    assert_eq!(first["has_more"], true);
    assert_eq!(
        first["source_total_count"], 4,
        "live and compilation groups are filtered"
    );
    assert_eq!(first["warming"], false);

    let rest = get(
        &app,
        &format!("/api/v3/artists/{ARTIST}/releases?offset=3&limit=3"),
    )
    .await;
    assert_eq!(titles(&rest["singles"]), ["Creep"]);
    assert_eq!(rest["has_more"], false);

    let more = get(
        &app,
        &format!("/api/v3/albums/{OK_COMPUTER}/more-by-artist?artist_id={ARTIST}&count=2"),
    )
    .await;
    assert_eq!(more["artist_name"], "Radiohead");
    assert_eq!(titles(&more["albums"]), ["Kid A", "My Iron Lung"]);
    assert_eq!(more["albums"][0]["requested"], true);
    assert_eq!(
        fixtures.hits("/mb/ws/2/release-group"),
        1,
        "one browse serves all three"
    );
}

/// The recorded release-group payload plus one `Broadcast` and one `Other`
/// group, both without a secondary type, so the primary-type preference
/// alone decides them.
fn release_groups_with_broadcast_and_other() -> Value {
    let mut payload: Value =
        serde_json::from_str(&fixture("mb_artist_release_groups.json")).unwrap();
    let groups = payload["release-groups"].as_array_mut().unwrap();
    for (id, title, primary, date) in [
        (
            "6b1c7d8a-0000-4000-8000-000000000001",
            "From the Basement",
            "Broadcast",
            "2003-06-09",
        ),
        (
            "6b1c7d8a-0000-4000-8000-000000000002",
            "Untitled Sessions",
            "Other",
            "2004-02-03",
        ),
    ] {
        groups.push(json!({
            "id": id,
            "title": title,
            "primary-type": primary,
            "secondary-types": [],
            "secondary-type-ids": [],
            "first-release-date": date,
            "disambiguation": "",
            "artist-credit": [{
                "name": "Radiohead",
                "joinphrase": "",
                "artist": {"id": ARTIST, "name": "Radiohead", "sort-name": "Radiohead"}
            }]
        }));
    }
    let count = groups.len();
    payload["release-group-count"] = json!(count);
    payload
}

/// The shared routes with the artist's release-group browse replaced by
/// `groups`.
fn routes_with_release_groups(groups: Value) -> Vec<Route> {
    let path = "/mb/ws/2/release-group".to_owned();
    let mut routes: Vec<Route> = routes()
        .into_iter()
        .filter(|route| !(route.path == path && route.param == Some(("artist", ARTIST))))
        .collect();
    routes.push(Route {
        path,
        param: Some(("artist", ARTIST)),
        status: 200,
        body: groups.to_string(),
    });
    routes
}

/// Broadcast and Other are selectable primary types with no section of
/// their own: once the preference filter keeps them, they render under
/// albums with their real MusicBrainz type.
#[tokio::test]
async fn discography_places_broadcast_and_other_in_albums() {
    let fixtures = Fixtures::start_with(routes_with_release_groups(
        release_groups_with_broadcast_and_other(),
    ))
    .await;
    let mut settings = test_settings(format!("{}/mb/ws/2", fixtures.base));
    settings.preferences = UserPreferences {
        primary_types: ["album", "ep", "single", "broadcast", "other"]
            .iter()
            .map(ToString::to_string)
            .collect(),
        secondary_types: vec!["studio".to_owned()],
    };
    let (app, _auth) = app_seeded_with_settings(&fixtures, settings, &[]).await;

    let body = get(&app, &format!("/api/v3/artists/{ARTIST}/releases?limit=10")).await;
    assert_eq!(
        titles(&body["albums"]),
        [
            "Untitled Sessions",
            "From the Basement",
            "Kid A",
            "OK Computer"
        ],
        "Broadcast and Other are album-like, newest first"
    );
    assert_eq!(body["albums"][0]["type"], "Other", "the real type is kept");
    assert_eq!(
        body["albums"][1]["type"], "Broadcast",
        "the real type is kept"
    );
    assert_eq!(titles(&body["eps"]), ["My Iron Lung"]);
    assert_eq!(titles(&body["singles"]), ["Creep"]);
    assert_eq!(body["source_total_count"], 6);
    assert_eq!(body["returned_count"], 6);
}

/// A popular song the library holds on the artist's own album points at
/// that copy, at its place there, so the row plays the file. A song of the
/// same title on another artist's album is not the user's copy of it.
#[tokio::test]
async fn a_popular_song_in_the_library_points_at_its_own_copy() {
    let top_recordings_path = format!("/lb/1/popularity/top-recordings-for-artist/{ARTIST}");
    let mut custom: Vec<Route> = routes()
        .into_iter()
        .filter(|r| r.path != top_recordings_path)
        .collect();
    custom.push(Route {
        path: top_recordings_path,
        param: None,
        status: 200,
        body: json!([
            {"recording_name": "Creep", "artist_name": "Radiohead", "total_listen_count": 9_182_736},
            {"recording_name": "No Surprises", "artist_name": "Radiohead", "total_listen_count": 5_000_000}
        ])
        .to_string(),
    });
    let fixtures = Fixtures::start_with(custom).await;
    let (app, _auth) = app_seeded(
        &fixtures,
        format!("{}/mb/ws/2", fixtures.base),
        &[
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             artist_name, artist_name_folded, album_title, album_title_folded, disc_number, \
             track_number, duration_seconds, file_format, ingest_source, imported_at, \
             membership_source) VALUES ('track-surprises', 'album-okc', 'root-1', \
             '/music/surprises.flac', 'surprises.flac', 'hash-3', 1000, 0, 'stat-3', \
             'No Surprises', 'no surprises', 'Radiohead', 'radiohead', 'OK Computer', \
             'ok computer', 1, 10, 229.0, 'flac', 'scan', 0, 'manual')"
                .to_owned(),
            "INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
             VALUES ('track-surprises', 0, 'artist-radiohead', 'primary')"
                .to_owned(),
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             artist_name, artist_name_folded, album_title, album_title_folded, disc_number, \
             track_number, duration_seconds, file_format, ingest_source, imported_at, \
             membership_source) VALUES ('track-host-creep', 'album-host', 'root-1', \
             '/music/host-creep.flac', 'host-creep.flac', 'hash-4', 1000, 0, 'stat-4', \
             'Creep', 'creep', 'Host Band', 'host band', 'Guest Spot', 'guest spot', 1, 2, \
             200.0, 'flac', 'scan', 0, 'manual')"
                .to_owned(),
            "INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
             VALUES ('track-host-creep', 0, 'artist-radiohead', 'guest')"
                .to_owned(),
            "INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, decision_source, selected_at) VALUES ('album-host', \
             'musicbrainz', 'f00d0000-0000-4000-8000-000000000001', 'manual', 0)"
                .to_owned(),
        ],
    )
    .await;

    let songs = get(&app, &format!("/api/v3/artists/{ARTIST}/top-songs")).await;
    assert_eq!(titles(&songs["songs"]), ["Creep", "No Surprises"]);
    assert_eq!(
        songs["songs"][0]["track_number"],
        Value::Null,
        "a cover on another artist's album is not the user's copy"
    );
    let held = &songs["songs"][1];
    assert_eq!(
        (
            &held["release_group_mbid"],
            &held["release_name"],
            &held["disc_number"],
            &held["track_number"]
        ),
        (
            &json!(OK_COMPUTER),
            &json!("OK Computer"),
            &json!(1),
            &json!(10)
        ),
        "the owned song points at its place on the user's album"
    );
}

#[tokio::test]
async fn owned_releases_list_every_held_group_whatever_its_type() {
    let fixtures = Fixtures::start().await;
    // The bootleg turns out to be the live album: a group the release-type
    // preferences keep out of the discography.
    let (app, _auth) = app_seeded(
        &fixtures,
        format!("{}/mb/ws/2", fixtures.base),
        &[format!(
            "INSERT INTO local_album_external_identities \
             (local_album_id, provider, release_group_mbid, decision_source, selected_at) \
             VALUES ('album-bootleg', 'musicbrainz', '{LIVE}', 'automatic', 0)"
        )],
    )
    .await;

    let releases = get(&app, &format!("/api/v3/artists/{ARTIST}/releases")).await;
    assert_eq!(titles(&releases["albums"]), ["Kid A", "OK Computer"]);

    let owned = get(&app, &format!("/api/v3/artists/{ARTIST}/owned-releases")).await;
    assert_eq!(
        owned["items"],
        json!([
            {
                "id": LIVE,
                "title": "I Might Be Wrong: Live Recordings",
                "primary_type": "Album",
                "secondary_types": ["Live"],
                "year": 2001,
                "place": "yours",
                "local_album_id": "album-bootleg"
            },
            {
                "id": OK_COMPUTER,
                "title": "OK Computer",
                "primary_type": "Album",
                "secondary_types": [],
                "year": 1997,
                "place": "yours",
                "local_album_id": "album-okc"
            }
        ]),
        "every held group, newest first, the filtered one included"
    );
    assert_eq!(owned["complete"], true);
    assert_eq!(
        fixtures.hits("/mb/ws/2/release-group"),
        1,
        "the discography browse serves both"
    );
}

/// An artist credited on releases but on no release group (a band whose
/// album MusicBrainz credits to its singer) lists the groups of its
/// releases, once each, named by their own credit, and the one the
/// library holds is owned.
#[tokio::test]
async fn an_artist_without_release_groups_lists_those_of_its_releases() {
    let fixtures = Fixtures::start().await;
    let (app, _auth) = app_seeded(
        &fixtures,
        format!("{}/mb/ws/2", fixtures.base),
        &[format!(
            "INSERT INTO local_album_external_identities \
             (local_album_id, provider, release_group_mbid, decision_source, selected_at) \
             VALUES ('album-bootleg', 'musicbrainz', '{BAND_ALBUM}', 'automatic', 0)"
        )],
    )
    .await;

    let releases = get(&app, &format!("/api/v3/artists/{BAND}/releases")).await;
    assert_eq!(
        titles(&releases["albums"]),
        ["In the Time of the Great Remembering"],
        "two releases, one group"
    );
    assert_eq!(releases["albums"][0]["id"], BAND_ALBUM);
    assert_eq!(releases["albums"][0]["in_library"], true);
    assert_eq!(releases["source_total_count"], 1);

    let owned = get(&app, &format!("/api/v3/artists/{BAND}/owned-releases")).await;
    assert_eq!(owned["items"][0]["id"], BAND_ALBUM, "{owned}");
    assert_eq!(owned["complete"], true);

    let more = get(
        &app,
        &format!("/api/v3/albums/{OK_COMPUTER}/more-by-artist?artist_id={BAND}&count=2"),
    )
    .await;
    assert_eq!(
        more["artist_name"], "Ben Caplan",
        "a group names the artist its own credit names, as a browsed group does"
    );
    assert_eq!(more["albums"][0]["artist_name"], "Ben Caplan", "{more}");
    assert_eq!(
        (
            fixtures.hits("/mb/ws/2/release-group"),
            fixtures.hits("/mb/ws/2/release")
        ),
        (1, 1),
        "one browse of each serves all three"
    );
}

#[tokio::test]
async fn artist_sections_use_listenbrainz_only() {
    let fixtures = Fixtures::start().await;
    let (app, (_rig, _scope)) = app(&fixtures).await;

    let similar = get(&app, &format!("/api/v3/artists/{ARTIST}/similar?count=5")).await;
    assert_eq!(similar["source"], "listenbrainz");
    assert_eq!(similar["configured"], true);
    let names: Vec<&str> = similar["similar_artists"]
        .as_array()
        .unwrap()
        .iter()
        .map(|artist| artist["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["Lana Del Rey", "Portishead"],
        "co-listening first, with fame divided out"
    );
    assert_eq!(similar["similar_artists"][1]["listen_count"], 7500);
    assert_eq!(similar["asked_source"], "listenbrainz");

    let albums = get(&app, &format!("/api/v3/artists/{ARTIST}/top-albums")).await;
    assert_eq!(titles(&albums["albums"]), ["OK Computer", "Kid A"]);
    assert_eq!(albums["albums"][0]["in_library"], true);
    assert_eq!(albums["albums"][1]["requested"], true);

    let songs = get(&app, &format!("/api/v3/artists/{ARTIST}/top-songs")).await;
    assert_eq!(
        songs["source"], "listenbrainz",
        "empty ListenBrainz stays on ListenBrainz without Last.fm fallback"
    );
    assert_eq!(songs["songs"], json!([]));
    assert_eq!(
        (&songs["asked_source"], &songs["unavailable_sources"]),
        (&json!("listenbrainz"), &json!([])),
    );

    let similar_albums = get(
        &app,
        &format!("/api/v3/albums/{OK_COMPUTER}/similar?artist_id={ARTIST}&count=2"),
    )
    .await;
    assert_eq!(similar_albums["source"], "listenbrainz", "{similar_albums}");

    // Last.fm read routes are removed (404).
    let artist_lastfm_req = Request::builder()
        .uri(format!(
            "/api/v3/artists/{ARTIST}/lastfm?artist_name=Radiohead"
        ))
        .header("authorization", format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let artist_lastfm_resp = app.clone().oneshot(artist_lastfm_req).await.unwrap();
    assert_eq!(artist_lastfm_resp.status(), StatusCode::NOT_FOUND);

    let album_lastfm_req = Request::builder()
        .uri(format!(
            "/api/v3/albums/{OK_COMPUTER}/lastfm?artist_name=Radiohead&album_name=OK%20Computer"
        ))
        .header("authorization", format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let album_lastfm_resp = app.clone().oneshot(album_lastfm_req).await.unwrap();
    assert_eq!(album_lastfm_resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn listenbrainz_top_albums_shares_cache_across_counts() {
    let fixtures = Fixtures::start().await;
    let (app, _rig) = app(&fixtures).await;

    let first = get(
        &app,
        &format!("/api/v3/artists/{ARTIST}/top-albums?count=1"),
    )
    .await;
    let second = get(
        &app,
        &format!("/api/v3/artists/{ARTIST}/top-albums?count=5"),
    )
    .await;
    assert_eq!(titles(&first["albums"]), ["OK Computer"]);
    assert_eq!(titles(&second["albums"]), ["OK Computer", "Kid A"]);
    assert_eq!(
        fixtures.hits(&format!(
            "/lb/1/popularity/top-release-groups-for-artist/{ARTIST}"
        )),
        1,
        "different count values must share one ListenBrainz top-release-groups cache entry"
    );
}

#[tokio::test]
async fn album_resolve_mbid_allows_signed_in_users_and_skips_editions() {
    let release_id = "9a8b7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d";
    let mut custom = routes();
    custom.push(Route {
        path: format!("/mb/ws/2/release/{release_id}"),
        param: None,
        status: 200,
        body: json!({
            "id": release_id,
            "title": "OK Computer",
            "status": "Official",
            "artist-credit": [{
                "name": "Radiohead",
                "artist": {"id": ARTIST, "name": "Radiohead"}
            }],
            "release-group": {
                "id": OK_COMPUTER,
                "title": "OK Computer",
                "primary-type": "Album",
                "secondary-types": []
            },
            "media": [{
                "position": 1,
                "format": "CD",
                "track-count": 2,
                "tracks": [
                    {"id": "a1b2c3d4-0001-4e5f-8a9b-0c1d2e3f4a5b", "title": "Airbag"},
                    {"id": "a1b2c3d4-0002-4e5f-8a9b-0c1d2e3f4a5b", "title": "Paranoid Android"}
                ]
            }]
        })
        .to_string(),
    });
    let fixtures = Fixtures::start_with(custom).await;
    let (app, _auth) = app(&fixtures).await;

    // Unauthenticated is refused.
    let (status, _) = call(
        &app,
        Method::GET,
        &format!("/api/v3/albums/resolve-mbid?input={OK_COMPUTER}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Any signed-in user resolves a release group without reading editions.
    let group = get(
        &app,
        &format!("/api/v3/albums/resolve-mbid?input={OK_COMPUTER}"),
    )
    .await;
    assert_eq!(group["release_group_mbid"], OK_COMPUTER);
    assert_eq!(group["title"], "OK Computer");
    assert_eq!(group["album_type"], "Album");
    assert_eq!(group["in_library"], true);
    assert_eq!(
        group["track_counts"],
        json!([]),
        "group paste skips edition lookup"
    );
    assert_eq!(group["formats"], json!([]));

    // A release URL resolves to its parent release group.
    let encoded = format!("https%3A%2F%2Fmusicbrainz.org%2Frelease%2F{release_id}");
    let release = get(
        &app,
        &format!("/api/v3/albums/resolve-mbid?input={encoded}"),
    )
    .await;
    assert_eq!(release["release_group_mbid"], OK_COMPUTER);
    assert_eq!(release["release_mbid"], release_id);
    assert_eq!(release["title"], "OK Computer");
    assert_eq!(release["matched_release_track_count"], 2);
    assert_eq!(release["formats"], json!(["CD"]));
    assert_eq!(
        release["track_counts"],
        json!([2]),
        "release paste skips edition lookup"
    );

    // Malformed input is a 400.
    let (status, _) = call(
        &app,
        Method::GET,
        "/api/v3/albums/resolve-mbid?input=not-an-mbid",
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn album_page_shows_the_owned_edition_and_where_to_buy() {
    let fixtures = Fixtures::start().await;
    let (app, _auth) = app(&fixtures).await;

    let album = get(&app, &format!("/api/v3/albums/{OK_COMPUTER}/basic")).await;
    let tracks = get(&app, &format!("/api/v3/albums/{OK_COMPUTER}/tracks")).await;
    assert_eq!(album["title"], "OK Computer");
    assert_eq!(album["artist_name"], "Radiohead");
    assert_eq!(album["artist_id"], ARTIST);
    assert_eq!(album["year"], 1997);
    assert_eq!(album["in_library"], true);
    assert_eq!(
        album["cover_url"],
        format!("/api/v3/covers/release-group/{OK_COMPUTER}?size=500")
    );
    assert_eq!(tracks["selected_release_mbid"], RELEASE_CD);
    assert_eq!(tracks["pick_basis"], "owned");
    assert_eq!(titles(&tracks["tracks"]), ["Airbag", "Paranoid Android"]);
    assert_eq!(tracks["tracks"][0]["length"], 284_000);
    assert_eq!(tracks["total_length"], 667_000);
    assert_eq!(tracks["label"], "Parlophone");
    assert_eq!(tracks["labels"][0]["name"], "Parlophone");
    assert!(
        tracks["labels"][0]["id"]
            .as_str()
            .is_some_and(|id| id.len() == 36)
    );
    let by_local = get(&app, "/api/v3/albums/album-okc/basic").await;
    assert_eq!(
        by_local["musicbrainz_id"], OK_COMPUTER,
        "library ids resolve"
    );
    let (status, _) = call(
        &app,
        Method::GET,
        "/api/v3/albums/album-bootleg/basic",
        Some(TOKEN),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "unidentified library album"
    );

    let editions = get(&app, &format!("/api/v3/albums/{OK_COMPUTER}/editions")).await;
    assert_eq!(editions["items"].as_array().unwrap().len(), 3);
    assert_eq!(editions["owned_release_mbid"], RELEASE_CD);
    assert_eq!(editions["selected_basis"], "owned");
    let owned: Vec<&Value> = editions["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["is_owned"] == true)
        .collect();
    assert_eq!(owned.len(), 1);
    assert_eq!(owned[0]["track_count"], 12);

    let stores = get(
        &app,
        &format!("/api/v3/albums/{OK_COMPUTER}/purchase-options"),
    )
    .await;
    assert_eq!(stores["physical"][0]["store"], "amazon");
    assert_eq!(
        stores["digital"],
        json!([{
            "store": "itunes",
            "label": "iTunes / Apple Music",
            "url": "https://music.apple.com/us/album/ok-computer/1097861387?uo=4",
            "kind": "digital"
        }]),
        "no download store on MusicBrainz, so iTunes fills in"
    );
    assert_eq!(
        stores["bandcamp_search_url"],
        "https://bandcamp.com/search?q=Radiohead+OK+Computer&item_type=a"
    );
}

#[tokio::test]
async fn musicbrainz_outage_falls_back_to_the_library() {
    let fixtures = Fixtures::start().await;
    // Nothing listens on the discard port: every MusicBrainz call fails.
    let (app, _auth) = app_seeded(
        &fixtures,
        "http://127.0.0.1:9/ws/2".to_owned(),
        &[
            "UPDATE local_albums SET year = 2017, original_release_date = '1997-06-16' \
           WHERE id = 'album-okc'"
                .to_owned(),
        ],
    )
    .await;

    let artist = get(&app, &format!("/api/v3/artists/{ARTIST}")).await;
    assert_eq!(artist["source"], "library");
    assert_eq!(artist["name"], "Radiohead");
    assert_eq!(artist["service_status"], json!({"musicbrainz": "error"}));
    assert_eq!(titles(&artist["albums"]), ["OK Computer"]);
    assert_eq!(artist["albums"][0]["year"], 1997);

    let releases = get(&app, &format!("/api/v3/artists/{ARTIST}/releases")).await;
    assert_eq!(releases["source"], "library");
    assert_eq!(titles(&releases["albums"]), ["OK Computer"]);

    let album = get(&app, &format!("/api/v3/albums/{OK_COMPUTER}/basic")).await;
    assert_eq!(album["source"], "library");
    assert_eq!(album["release_date"], "1997-06-16");
    assert_eq!(album["year"], 1997);
    let tracks = get(&app, &format!("/api/v3/albums/{OK_COMPUTER}/tracks")).await;
    assert_eq!(titles(&tracks["tracks"]), ["Airbag"]);

    let (status, headers, body) = call_full(
        &app,
        Method::GET,
        &format!("/api/v3/albums/{UNKNOWN_ALBUM}/basic"),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"]["code"], "PROVIDER_UNAVAILABLE");
    assert_eq!(body["error"]["details"]["provider"], "musicbrainz");
    assert_eq!(
        body["error"]["details"]["error_id"],
        headers["x-request-id"].to_str().unwrap()
    );

    let search = get(&app, "/api/v3/search?q=ok%20computer").await;
    assert_eq!(search["album_status"], "error");
    assert_eq!(
        titles(&search["albums"]),
        ["OK Computer", "OK Computer Live Bootleg"],
        "library hits still show"
    );
}

/// A library album id is shaped like a MusicBrainz id. An old id of a
/// merged album, an alias and a live copy's id each open the group the
/// album holding them now is identified as, without asking MusicBrainz;
/// an id the library does not hold is still asked there, and so is a
/// release group a v2 album carried as an alias.
#[tokio::test]
async fn an_old_or_local_album_id_opens_its_album_without_asking_musicbrainz() {
    const RETIRED: &str = "5e6f7081-9cad-4ebf-8a21-3c4d5e6f7081";
    const ALIAS: &str = "6f708192-adbe-4fc0-9b32-4d5e6f708192";
    const LIVE_COPY: &str = "708192a3-becf-40d1-8c43-5e6f708192a3";
    let fixtures = Fixtures::start().await;
    let extra = [
        format!(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_name, album_artist_name_folded, album_artist_id, year, \
             grouping_source, created_at, updated_at, retired_into_album_id) VALUES \
             ('{RETIRED}', 'root-1', 'g-old', 'OK Computer', 'ok computer', 'Radiohead', \
             'radiohead', 'artist-radiohead', 1997, 'manual', 2, 2, 'album-okc'), \
             ('{LIVE_COPY}', 'root-1', 'g-copy', 'OK Computer', 'ok computer', 'Radiohead', \
             'radiohead', 'artist-radiohead', 1997, 'manual', 3, 3, NULL)"
        ),
        format!(
            "INSERT INTO local_album_aliases (alias, local_album_id, kind, created_at) \
             VALUES ('{ALIAS}', 'album-okc', 'merged_album', 2), \
             ('{UNKNOWN_ALBUM}', 'album-okc', 'legacy_release_group', 2)"
        ),
        format!(
            "INSERT INTO local_album_external_identities \
             (local_album_id, provider, release_group_mbid, decision_source, selected_at) \
             VALUES ('{LIVE_COPY}', 'musicbrainz', '{OK_COMPUTER}', 'automatic', 3)"
        ),
    ];
    let (app, _auth) = app_seeded(&fixtures, format!("{}/mb/ws/2", fixtures.base), &extra).await;

    for id in [RETIRED, ALIAS, LIVE_COPY] {
        let album = get(&app, &format!("/api/v3/albums/{id}/basic")).await;
        assert_eq!(album["musicbrainz_id"], OK_COMPUTER, "{id}: {album}");
        assert_eq!(
            fixtures.hits(&format!("/mb/ws/2/release-group/{id}")),
            0,
            "{id} is never asked of MusicBrainz"
        );
    }
    let (status, _) = call(
        &app,
        Method::GET,
        &format!("/api/v3/albums/{UNKNOWN_ALBUM}/basic"),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        fixtures.hits(&format!("/mb/ws/2/release-group/{UNKNOWN_ALBUM}")),
        1,
        "a release group the library does not hold, or holds only as a v2 alias, is asked once"
    );
}

/// With MusicBrainz down, the artist's discography from the library lists
/// each group the library owns once, however many copies hold it, and never
/// the group of a guess its files contradict.
#[tokio::test]
async fn the_library_discography_lists_each_owned_group_once() {
    let fixtures = Fixtures::start().await;
    let extra = [
        "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_name, album_artist_name_folded, album_artist_id, year, \
         grouping_source, created_at, updated_at) VALUES \
         ('album-okc-mp3', 'root-1', 'g-okc-mp3', 'OK Computer', 'ok computer', 'Radiohead', \
         'radiohead', 'artist-radiohead', 1997, 'manual', 2, 2), \
         ('album-guess', 'root-1', 'g-guess', 'Kid A?', 'kid a?', 'Radiohead', \
         'radiohead', 'artist-radiohead', 2000, 'manual', 3, 3)"
            .to_owned(),
        format!(
            "INSERT INTO local_album_external_identities \
             (local_album_id, provider, release_group_mbid, decision_source, selected_at) VALUES \
             ('album-okc-mp3', 'musicbrainz', '{OK_COMPUTER}', 'automatic', 2), \
             ('album-guess', 'musicbrainz', '{KID_A}', 'automatic', 3)"
        ),
        "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         candidates_json, updated_at) VALUES \
         ('album-guess', 'unconfirmed', 'NAMED_GROUP_DIFFERS', '[]', 3)"
            .to_owned(),
        format!(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             artist_name, artist_name_folded, album_title, album_title_folded, disc_number, \
             track_number, duration_seconds, file_format, ingest_source, imported_at, \
             membership_source, embedded_release_group_mbid) VALUES \
             ('track-okc-mp3', 'album-okc-mp3', 'root-1', '/music/airbag.mp3', 'airbag.mp3', \
             'hash-mp3', 1000, 0, 'stat-mp3', 'Airbag', 'airbag', 'Radiohead', 'radiohead', \
             'OK Computer', 'ok computer', 1, 1, 284.0, 'mp3', 'scan', 0, 'manual', NULL), \
             ('track-guess', 'album-guess', 'root-1', '/music/guess.flac', 'guess.flac', \
             'hash-guess', 1000, 0, 'stat-guess', 'Idioteque', 'idioteque', 'Radiohead', \
             'radiohead', 'Kid A?', 'kid a?', 1, 1, 309.0, 'flac', 'scan', 0, 'manual', \
             '{LIVE}')"
        ),
    ];
    let (app, _auth) = app_seeded(&fixtures, "http://127.0.0.1:9/ws/2".to_owned(), &extra).await;

    let releases = get(&app, &format!("/api/v3/artists/{ARTIST}/releases")).await;
    assert_eq!(releases["source"], "library");
    let ids: Vec<&str> = releases["albums"]
        .as_array()
        .unwrap()
        .iter()
        .map(|album| album["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [OK_COMPUTER], "{releases}");
}

/// Search joins MusicBrainz with the library unless it is scoped to the
/// library. The library scope goes first: it answers from the library
/// alone, MusicBrainz is never asked, and only library rows come back.
#[tokio::test]
async fn search_joins_musicbrainz_unless_scoped_to_the_library() {
    let fixtures = Fixtures::start().await;
    let (app, _auth) = app(&fixtures).await;

    let body = get(&app, "/api/v3/search?q=ok%20computer&scope=library").await;
    assert_eq!(
        titles(&body["albums"]),
        ["OK Computer", "OK Computer Live Bootleg"],
        "library scope"
    );
    for row in body["albums"].as_array().unwrap() {
        assert!(row["id"].is_string(), "library rows only: {row}");
    }
    assert_eq!(fixtures.hits("/mb/ws/2/release-group"), 0, "library scope");
    assert_eq!(fixtures.hits("/mb/ws/2/artist"), 0, "library scope");

    let body = get(&app, "/api/v3/search?q=ok%20computer").await;
    assert_eq!(body["album_status"], "ok");
    assert_eq!(
        titles(&body["albums"]),
        [
            "OK Computer",
            "OK Computer Live Bootleg",
            "OK Computer OKNOTOK 1997 2017",
            "Kid A"
        ],
        "compilations shown, library-only rows kept, ranked by score"
    );
    assert_eq!(body["albums"][0]["id"], "album-okc");
    assert_eq!(body["albums"][0]["musicbrainz_id"], OK_COMPUTER);
    assert_eq!(body["albums"][0]["in_library"], true);
    assert_eq!(body["albums"][1]["musicbrainz_id"], Value::Null);
    assert!(body["albums"][3]["id"].is_null());
    assert_eq!(body["albums"][3]["requested"], true);
    assert_eq!(body["top_album"]["title"], "OK Computer");
    assert_eq!(
        titles(&body["artists"]),
        ["Radiohead", "Radiohead Tribute Band"]
    );
    assert_eq!(body["artists"][0]["in_library"], true);
    assert_eq!(body["artists"][1]["in_library"], false);
    assert_eq!(body["artists"][1]["disambiguation"], "Polish tribute act");

    let page = get(&app, "/api/v3/search/albums?q=ok%20computer&limit=2").await;
    assert_eq!(page["status"], "ok");
    // The library-only bootleg must show in "see all" too, not only in the overview.
    assert_eq!(
        titles(&page["results"]),
        [
            "OK Computer",
            "OK Computer Live Bootleg",
            "OK Computer OKNOTOK 1997 2017"
        ]
    );
    assert_eq!(page["results"][0]["id"], "album-okc");

    let suggest = get(&app, "/api/v3/search/suggest?q=ok%20computer&limit=3").await;
    let album = suggest["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "album")
        .unwrap();
    assert_eq!(album["title"], "OK Computer");
    assert_eq!(album["id"], "album-okc");
    assert_eq!(album["in_library"], true);
}

/// A portrait lookup that failed is not "no image": with TheAudioDB
/// holding no thumbnail and Commons down, the artist's image is asked
/// again after the short outage wait, never held blank for hours.
#[tokio::test]
async fn a_failed_portrait_lookup_keeps_the_short_outage_marker() {
    use droppedneedle_catalog::artwork::{
        ArtworkService, OUTAGE_TTL_SECS,
        cache::{ArtworkCache, KeyEntry},
        local::LocalArtwork,
    };
    use droppedneedle_catalog::metadata::precache::CatalogArtistImages;

    let mut routes = routes();
    for route in &mut routes {
        if route.path == "/audiodb/123/artist-mb.php" {
            route.body = audiodb_fixture("artist_mb_not_found.json");
        }
        if route.path == "/commons/w/api.php" {
            route.status = 503;
        }
    }
    let fixtures = Fixtures::start_with(routes).await;
    let (app_db, dir) = crate::common::migrated_file("reads-catalog-portrait");
    let rig = AuthRig::new("reads-catalog-portrait").await;
    let http = droppedneedle_kernel::http_client::HttpClientFactory::new().unwrap();
    let providers = Arc::new(fixtures.providers(&http));
    let catalog = catalog_on(
        Upstream::new(
            providers.clone(),
            Arc::new(test_settings(format!("{}/mb/ws/2", fixtures.base))),
            crate::common::listening_store(&rig.platform),
        ),
        &dir,
    );
    let config = crate::common::config_store(&dir.join("settings"));
    let artwork = ArtworkService::new(
        ArtworkCache::new(
            dir.join("covers"),
            1024 * 1024,
            std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
        ),
        LocalArtwork::new(
            droppedneedle_kernel::db::Db::open_for_tests(&app_db).unwrap(),
            droppedneedle_kernel::db::manual_covers::beside(&app_db),
        ),
        Arc::new(providers.coverart.clone()),
        config.live(),
        Arc::new(providers.images.clone()),
        Arc::new(CatalogArtistImages(catalog)),
    );

    let before = unix_now();
    assert!(
        !artwork.warm_artist_image(ARTIST).await,
        "no image to cache"
    );
    assert!(
        fixtures.hits("/commons/w/api.php") > 0,
        "the portrait was asked for"
    );
    let cache = ArtworkCache::new(
        dir.join("covers"),
        1024 * 1024,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    let Some(KeyEntry::Unreachable { until }) = cache.key(&format!("artist:{ARTIST}")).await else {
        panic!("the outage is remembered");
    };
    assert!(
        (before + OUTAGE_TTL_SECS..=unix_now() + OUTAGE_TTL_SECS).contains(&until),
        "remembered for the outage wait, until {until} (asked at {before})"
    );
}

/// A cold artist image waits its turn behind a busy MusicBrainz instead of
/// being turned down like a page: the image resolve asks at image
/// priority, so it finds the artist and its portrait rather than coming
/// back incomplete, which would hold the image blank for the outage wait.
/// TheAudioDB, with nothing cached, is left to the background fill.
#[tokio::test]
async fn a_cold_artist_image_waits_out_a_busy_musicbrainz() {
    use droppedneedle_catalog::artwork::ArtistImageSource as _;
    use droppedneedle_catalog::metadata::precache::CatalogArtistImages;
    use droppedneedle_providers::test_support::ScriptedWire;
    use droppedneedle_providers::{
        ProviderEndpoints, RequestPriority, audiodb, musicbrainz, wikidata,
    };
    use std::time::Duration;

    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{}/artist/{ARTIST}", musicbrainz::MB_API_BASE),
        200,
        &[],
        fixture("mb_artist.json"),
    );
    wire.answer(
        &format!("{}/123/artist-mb.php", audiodb::DEFAULT_BASE_URL),
        200,
        &[],
        audiodb_fixture("artist_mb_found.json"),
    );
    // No Wikidata item carries the MBID, so the portrait comes through
    // MusicBrainz's Wikidata link.
    wire.answer(
        &format!("{}/w/api.php", wikidata::WIKIDATA_BASE),
        200,
        &[],
        include_str!("../fixtures/wikidata/search_p434_no_hits.json"),
    );
    wire.answer(
        &format!("{}/w/api.php", wikidata::WIKIDATA_BASE),
        200,
        &[],
        {
            let claims: serde_json::Value =
                serde_json::from_str(&wikidata_fixture("claims_p18_found.json")).unwrap();
            json!({"entities": {"Q44190": {"id": "Q44190", "claims": claims["claims"]}}})
                .to_string()
        },
    );
    wire.answer(
        &format!("{}/w/api.php", wikidata::COMMONS_BASE),
        200,
        &[],
        wikidata_fixture("commons_imageinfo_credit.json"),
    );
    let providers = Arc::new(Providers::over_wire(
        wire.clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        ProviderEndpoints {
            musicbrainz: musicbrainz::MB_API_BASE.to_owned(),
            audiodb: audiodb::DEFAULT_BASE_URL.to_owned(),
            wikidata: wikidata::WIKIDATA_BASE.to_owned(),
            commons: wikidata::COMMONS_BASE.to_owned(),
            ..ProviderEndpoints::closed()
        },
    ));
    let dir = crate::common::ScratchDir::new("reads-catalog-busy-mb");
    crate::common::migrated_db(&dir.join("app.db"));
    let rig = AuthRig::new("reads-catalog-busy-mb").await;
    let catalog = catalog_on(
        Upstream::new(
            providers.clone(),
            Arc::new(test_settings(musicbrainz::MB_API_BASE)),
            crate::common::listening_store(&rig.platform),
        ),
        &dir,
    );

    // One request a second, resting two more: a page would wait three.
    tokio::time::pause();
    providers
        .limiter("musicbrainz")
        .unwrap()
        .cool_down(Duration::from_secs(2));
    let started = tokio::time::Instant::now();
    let candidates = CatalogArtistImages(catalog)
        .candidates(ARTIST, RequestPriority::ImageFetch)
        .await;
    assert!(!candidates.incomplete, "the resolve is settled");
    let urls: Vec<&str> = candidates
        .images
        .iter()
        .map(|image| image.url.as_str())
        .collect();
    assert_eq!(urls, [COMMONS_THUMB]);
    assert!(started.elapsed() >= Duration::from_secs(2), "it waited");
    assert!(
        wire.sent()
            .iter()
            .all(|sent| !sent.url.as_str().starts_with(audiodb::DEFAULT_BASE_URL)),
        "TheAudioDB is not asked while the page waits"
    );
}

/// A Commons portrait keeps its licence attribution: once the artist's
/// picture is resolved from Commons, the credit route answers the author
/// and licence its file page gives, the author's HTML reduced to plain
/// text, and a link to the file page.
#[tokio::test]
async fn a_commons_portrait_answers_its_credit_as_plain_text() {
    use droppedneedle_catalog::artwork::covers::{self, CoversState};
    use droppedneedle_catalog::artwork::{
        ArtworkService, cache::ArtworkCache, local::LocalArtwork,
    };
    use droppedneedle_catalog::metadata::precache::CatalogArtistImages;
    use droppedneedle_providers::test_support::ScriptedWire;
    use droppedneedle_providers::{ProviderEndpoints, wikidata};

    const PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    let wire = Arc::new(ScriptedWire::new());
    // One Wikidata item carries the MBID, and its only picture is on Commons.
    let wikidata_api = format!("{}/w/api.php", wikidata::WIKIDATA_BASE);
    wire.answer(
        &wikidata_api,
        200,
        &[],
        include_str!("../fixtures/wikidata/search_p434.json"),
    );
    wire.answer(&wikidata_api, 200, &[], {
        let claims: serde_json::Value =
            serde_json::from_str(include_str!("../fixtures/wikidata/claims_p18_found.json"))
                .unwrap();
        json!({"entities": {"Q11649": {"id": "Q11649", "claims": claims["claims"]}}}).to_string()
    });
    wire.answer(
        &format!("{}/w/api.php", wikidata::COMMONS_BASE),
        200,
        &[],
        include_str!("../fixtures/wikidata/commons_imageinfo_credit.json"),
    );
    wire.answer(
        "https://thumb.wikimedia.org/wikipedia/commons/thumb/a/a1/RadioheadO2211125_composite.jpg/1280px-RadioheadO2211125_composite.jpg",
        200,
        &[("content-type", "image/png")],
        PNG,
    );
    let providers = Arc::new(Providers::over_wire(
        wire.clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        ProviderEndpoints {
            wikidata: wikidata::WIKIDATA_BASE.to_owned(),
            commons: wikidata::COMMONS_BASE.to_owned(),
            ..ProviderEndpoints::closed()
        },
    ));
    let (app_db, dir) = crate::common::migrated_file("reads-catalog-credit");
    let rig = AuthRig::new("reads-catalog-credit").await;
    let catalog = catalog_on(
        Upstream::new(
            providers.clone(),
            Arc::new(test_settings("http://127.0.0.1:9")),
            crate::common::listening_store(&rig.platform),
        ),
        &dir,
    );
    let config = crate::common::config_store(&dir.join("settings"));
    let artwork = ArtworkService::new(
        ArtworkCache::new(
            dir.join("covers"),
            1024 * 1024,
            std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
        ),
        LocalArtwork::new(
            droppedneedle_kernel::db::Db::open_for_tests(&app_db).unwrap(),
            droppedneedle_kernel::db::manual_covers::beside(&app_db),
        ),
        Arc::new(providers.coverart.clone()),
        config.live(),
        Arc::new(providers.images.clone()),
        Arc::new(CatalogArtistImages(catalog)),
    );
    let app = with_test_principal(
        covers::routes()
            .with_state(CoversState::new(Arc::new(artwork)))
            .into_router(),
        test_principal("u-1", Role::User, "s-1", SessionKind::Standard),
    );
    let get = |uri: String| {
        let app = app.clone();
        async move {
            let response = app
                .oneshot(Request::get(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap();
            (status, body)
        }
    };

    let (status, image) = get(format!("/api/v3/covers/artist/{ARTIST}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&image[..], PNG);

    let (status, body) = get(format!("/api/v3/covers/artist/{ARTIST}/credit")).await;
    assert_eq!(status, StatusCode::OK);
    let credit: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        credit,
        json!({"credit": {
            "author": "Raph_PH",
            "licence": "CC BY 4.0",
            "licence_url": "https://creativecommons.org/licenses/by/4.0",
            "file_url": "https://commons.wikimedia.org/wiki/File:RadioheadO2211125_composite.jpg",
        }})
    );
}

/// A section built past a failed read is not cached as the answer: once
/// the service is back, the next read gets the whole one. Top songs lose
/// their album links while ListenBrainz fails, and similar albums lose an
/// artist while its MusicBrainz discography fails.
#[tokio::test]
async fn a_passing_failure_is_not_cached_as_a_short_section() {
    use droppedneedle_catalog::metadata::models::AlbumRef;
    use droppedneedle_kernel::runtime_config::sections::ListenSource;
    use droppedneedle_providers::executor::Method;
    use droppedneedle_providers::test_support::{Scripted, ScriptedWire};
    use droppedneedle_providers::{
        ProviderEndpoints, RequestPriority, TransportKind, listenbrainz,
    };

    const LANA: &str = "b7539c32-53e7-4908-bda3-81449c367da6";
    const PORTISHEAD: &str = "8f6bd1e4-fbe1-4f50-aa9b-94c450ec0f11";
    const CREEP: &str = "5e6f7a8b-1111-4c2d-8e3f-4a5b6c7d8e9f";
    const BORN_TO_DIE: &str = "5e6f7a8b-2222-4c2d-8e3f-4a5b6c7d8e9f";
    let lb = |path: &str| format!("{}/1/{path}", listenbrainz::DEFAULT_BASE_URL);
    let down = Scripted::Transport(TransportKind::Connect);
    let discography = |id: &str, name: &str, (artist, mbid): (&str, &str)| Scripted::Answer {
        status: 200,
        headers: Vec::new(),
        body: json!({"release-group-count": 1, "release-group-offset": 0,
            "release-groups": [{"id": id, "title": name, "primary-type": "Album",
                "first-release-date": "1994-08-22",
                "secondary-types": [], "artist-credit": [{"name": artist,
                    "joinphrase": "", "artist": {"id": mbid, "name": artist}}]}]})
        .to_string()
        .into_bytes(),
    };

    // Each failing read fails both of its attempts, then answers.
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &lb(&format!("popularity/top-recordings-for-artist/{ARTIST}")),
        200,
        &[],
        json!([{"recording_name": "Creep", "artist_name": "Radiohead",
                "total_listen_count": 90, "recording_mbid": CREEP}])
        .to_string(),
    );
    let recordings = lb("metadata/recording/");
    wire.on(Method::Post, &recordings, down.clone());
    wire.on(Method::Post, &recordings, down.clone());
    wire.on(
        Method::Post,
        &recordings,
        Scripted::Answer {
            status: 200,
            headers: Vec::new(),
            body: json!({CREEP: {"release": {"release_group_mbid": OK_COMPUTER}}})
                .to_string()
                .into_bytes(),
        },
    );
    wire.answer(
        &format!("{}/similar-artists/json", listenbrainz::LABS_BASE_URL),
        200,
        &[],
        upstream_fixture("labs_similar_artists"),
    );
    wire.on(
        Method::Post,
        &lb("popularity/artist"),
        Scripted::Answer {
            status: 200,
            headers: Vec::new(),
            body: upstream_fixture("lb_artist_popularity").into_bytes(),
        },
    );
    // One browse address serves both artists' discographies, in the order
    // they are read: Lana Del Rey's fails both attempts, Portishead's
    // answers, and the next read of Lana Del Rey's answers.
    let browse = "http://127.0.0.1:9/ws/2/release-group";
    let portishead = discography(DUMMY_GROUP, "Dummy", ("Portishead", PORTISHEAD));
    for answer in [
        down.clone(),
        down,
        portishead.clone(),
        discography(BORN_TO_DIE, "Born to Die", ("Lana Del Rey", LANA)),
        portishead,
    ] {
        wire.on(Method::Get, browse, answer);
    }
    wire.on(
        Method::Post,
        &lb("popularity/release-group"),
        Scripted::Answer {
            status: 200,
            headers: Vec::new(),
            body: b"[]".to_vec(),
        },
    );
    let providers = Arc::new(Providers::over_wire(
        wire,
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        ProviderEndpoints {
            listenbrainz: listenbrainz::DEFAULT_BASE_URL.to_owned(),
            listenbrainz_labs: listenbrainz::LABS_BASE_URL.to_owned(),
            ..ProviderEndpoints::closed()
        },
    ));
    // Puts are queued: a waited delete commits after every put before it,
    // so the second reads see whatever the first ones stored.
    let cache = providers.cache.clone();
    let dir = crate::common::ScratchDir::new("reads-catalog-passing");
    crate::common::migrated_db(&dir.join("app.db"));
    let rig = AuthRig::new("reads-catalog-passing").await;
    rig.seed_user("ada", Role::User).await;
    link_listenbrainz(&rig).await;
    let catalog = catalog_on(
        Upstream::new(
            providers,
            Arc::new(test_settings("http://127.0.0.1:9/ws/2")),
            crate::common::listening_store(&rig.platform),
        ),
        &dir,
    );
    tokio::time::pause();

    let songs = || {
        catalog.top_songs(
            USER,
            ARTIST,
            5,
            Some(ListenSource::Listenbrainz),
            RequestPriority::UserInitiated,
        )
    };
    let first = songs().await.unwrap();
    assert_eq!(first.songs[0].release_group_mbid, None, "the lookup failed");
    cache.forget(&[]).await;
    let second = songs().await.unwrap();
    assert_eq!(
        second.songs[0].release_group_mbid.as_deref(),
        Some(OK_COMPUTER),
        "the song links its album once ListenBrainz answers"
    );

    let ids = |albums: &[AlbumRef]| {
        albums
            .iter()
            .filter_map(|album| album.musicbrainz_id.clone())
            .collect::<Vec<_>>()
    };
    let first = catalog
        .similar_albums(&crate::common::whole_view(USER), OK_COMPUTER, ARTIST, 2)
        .await
        .unwrap();
    assert_eq!(ids(&first.albums), [DUMMY_GROUP], "one artist failed");
    cache.forget(&[]).await;
    let second = catalog
        .similar_albums(&crate::common::whole_view(USER), OK_COMPUTER, ARTIST, 2)
        .await
        .unwrap();
    assert_eq!(
        ids(&second.albums),
        [BORN_TO_DIE, DUMMY_GROUP],
        "both artists once MusicBrainz answers"
    );
    assert_eq!(
        second.albums[0].year,
        Some(1994),
        "a card carries the year MusicBrainz gave"
    );
}

/// "You Might Also Like" reads from ListenBrainz only; when ListenBrainz
/// reads are switched off it says it is not set up, even if the user has a
/// Last.fm key.
#[tokio::test]
async fn similar_albums_follow_the_persons_service() {
    use droppedneedle_kernel::runtime_config::sections::ListenSource;

    let fixtures = Fixtures::start().await;
    let (_app_db, dir) = crate::common::migrated_file("similar-albums-sources");
    let rig = AuthRig::new("similar-albums-sources").await;
    rig.seed_user("ada", Role::User).await;
    let sealed = rig.deps.crypto.encrypt("test-lastfm-key").unwrap();
    rig.deps
        .lastfm
        .upsert(
            USER,
            LastFmConnection {
                configured: true,
                api_key_encrypted: Some(sealed),
                ..LastFmConnection::default()
            },
        )
        .await
        .unwrap();
    let listening = crate::common::listening_store(&rig.platform);
    let http = droppedneedle_kernel::http_client::HttpClientFactory::new().unwrap();
    let mb_url = format!("{}/mb/ws/2", fixtures.base);
    let catalog = |settings: Arc<dyn CatalogSettings>| {
        catalog_on(
            Upstream::new(
                Arc::new(fixtures.providers(&http)),
                settings,
                listening.clone(),
            ),
            &dir,
        )
    };
    let on = catalog(Arc::new(test_settings(mb_url.clone())));
    let off = catalog(Arc::new(test_settings(mb_url).with_listenbrainz(false)));
    let labs = "/labs/similar-artists/json";

    let answered = on
        .similar_albums(&crate::common::whole_view(USER), OK_COMPUTER, ARTIST, 2)
        .await
        .unwrap();
    assert_eq!(
        (answered.source, answered.configured),
        (ListenSource::Listenbrainz, true)
    );
    assert_eq!(
        fixtures.hits(labs),
        1,
        "the similar artists are ListenBrainz's one answer"
    );

    let disabled = off
        .similar_albums(&crate::common::whole_view(USER), OK_COMPUTER, ARTIST, 2)
        .await
        .unwrap();
    assert_eq!(
        (disabled.source, disabled.configured, disabled.albums.len()),
        (ListenSource::Listenbrainz, false, 0),
        "ListenBrainz off: Last.fm never stands in"
    );
    assert_eq!(
        fixtures.hits(labs),
        1,
        "ListenBrainz is not asked while it is off"
    );
}

/// Provider answers outlive a restart: an album header read once from
/// MusicBrainz is answered from the cache file after the app restarts with
/// MusicBrainz gone.
#[tokio::test]
async fn provider_answers_survive_a_restart() {
    const JSON: [(&str, &str); 1] = [("content-type", "application/json")];
    let hits = Arc::new(Mutex::new(0_usize));
    let counter = hits.clone();
    let group_path = format!("/release-group/{OK_COMPUTER}");
    let stub = axum::Router::new().fallback(move |uri: Uri| {
        let counter = counter.clone();
        let found = uri.path().ends_with(&group_path);
        async move {
            if found {
                *counter.lock().unwrap() += 1;
                (StatusCode::OK, JSON, fixture("mb_release_group.json"))
            } else {
                (StatusCode::NOT_FOUND, JSON, "{}".to_owned())
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, stub).await.unwrap();
    });
    let app = TestApp::start_with(
        "provider-cache-restart",
        crate::common::outbound_at(&origin),
    )
    .await;
    let admin = app.login_admin().await;
    let auth = [("authorization", admin.as_str())];
    let basic = format!("/api/v3/albums/{OK_COMPUTER}/basic");

    let (status, body) = app.call("GET", &basic, &auth, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["title"], "OK Computer");
    assert_eq!(*hits.lock().unwrap(), 1);
    // The release group's own entry, not just any: the page stores others
    // too, and the cache file is written behind the answer.
    let cache_file = app
        .config
        .cache_dir
        .join(droppedneedle_kernel::db::cache::FILE_NAME);
    app.until("the release group is in the cache file", || async {
        let cache = rusqlite::Connection::open(&cache_file).ok()?;
        cache
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM provider_cache_entries \
                 WHERE kind = 'found' AND key LIKE '%:rg:' || ?1)",
                [OK_COMPUTER],
                |row| row.get::<_, bool>(0),
            )
            .ok()?
            .then_some(())
    })
    .await;

    // Background work may have asked for the group again before its entry
    // landed; from here on the network is gone.
    server.abort();
    let _ = server.await;
    let served = *hits.lock().unwrap();
    let app = app.restart().await;
    let (status, body) = app.call("GET", &basic, &auth, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["title"], "OK Computer");
    assert_eq!(
        *hits.lock().unwrap(),
        served,
        "answered from the cache file"
    );
    app.stop().await;
}

/// A popular song MusicBrainz cannot place is remembered for a day: the
/// artist page does not search for it again before then, and does after.
#[tokio::test]
async fn a_song_nothing_places_is_asked_again_after_a_day() {
    use droppedneedle_kernel::runtime_config::sections::ListenSource;
    use droppedneedle_kernel::test_support::ManualClock;
    use droppedneedle_providers::test_support::ScriptedWire;
    use droppedneedle_providers::{ProviderEndpoints, Source, listenbrainz};

    const HOUR: i64 = 3_600_000;
    let mb = "http://127.0.0.1:9/ws/2";
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!(
            "{}/1/popularity/top-recordings-for-artist/{ARTIST}",
            listenbrainz::DEFAULT_BASE_URL
        ),
        200,
        &[],
        json!([{"recording_name": "Creep", "artist_name": "Radiohead",
                "total_listen_count": 90}])
        .to_string(),
    );
    wire.answer(
        &format!("{mb}/recording"),
        200,
        &[],
        json!({"count": 0, "offset": 0, "recordings": []}).to_string(),
    );
    let clock = Arc::new(ManualClock::at(1_790_000_000_000));
    let providers = Arc::new(Providers::over_wire(
        wire.clone(),
        clock.clone(),
        ProviderEndpoints {
            listenbrainz: listenbrainz::DEFAULT_BASE_URL.to_owned(),
            ..ProviderEndpoints::closed()
        },
    ));
    let cache = providers.cache.clone();
    let dir = crate::common::ScratchDir::new("reads-catalog-song-miss");
    crate::common::migrated_db(&dir.join("app.db"));
    let rig = AuthRig::new("reads-catalog-song-miss").await;
    rig.seed_user("ada", Role::User).await;
    link_listenbrainz(&rig).await;
    let catalog = catalog_on(
        Upstream::new(
            providers,
            Arc::new(test_settings(mb)),
            crate::common::listening_store(&rig.platform),
        ),
        &dir,
    );
    let searches = || {
        wire.sent()
            .iter()
            .filter(|sent| sent.url.path().ends_with("/ws/2/recording"))
            .count()
    };
    let view = user_view();
    let page = || catalog.artist_page_top_songs(&view, ARTIST, 5, Some(ListenSource::Listenbrainz));

    let first = page().await.unwrap();
    assert_eq!(first.songs[0].release_group_mbid, None);
    tokio::time::timeout(crate::common::PATIENCE, catalog.drain_warming())
        .await
        .expect("first search warm finishes");
    assert_eq!(searches(), 1);
    assert!(
        cache
            .stats()
            .await
            .iter()
            .any(|stats| stats.source == Source::MusicBrainz && stats.rows > 0),
        "first search miss stored"
    );

    clock.advance(23 * HOUR);
    page().await.unwrap();
    tokio::time::timeout(crate::common::PATIENCE, catalog.drain_warming())
        .await
        .expect("no warm runs for fresh miss");
    assert_eq!(searches(), 1, "a stored miss holds for a day");

    clock.advance(2 * HOUR);
    page().await.unwrap();
    tokio::time::timeout(crate::common::PATIENCE, catalog.drain_warming())
        .await
        .expect("expired miss warm finishes");
    assert_eq!(searches(), 2, "a miss older than a day is asked again");
}

#[tokio::test]
async fn fill_artist_images_skips_mb_when_audiodb_off_or_name_fallback_off() {
    use droppedneedle_providers::test_support::ScriptedWire;
    use droppedneedle_providers::{ProviderEndpoints, audiodb};

    let mb = "http://127.0.0.1:9/ws/2";
    let wire = Arc::new(ScriptedWire::new());
    let audiodb_url = format!("{}/123/artist-mb.php", audiodb::DEFAULT_BASE_URL);
    wire.answer(
        &audiodb_url,
        200,
        &[],
        audiodb_fixture("artist_mb_found.json"),
    );
    let providers = Arc::new(Providers::over_wire(
        wire.clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        ProviderEndpoints {
            audiodb: audiodb::DEFAULT_BASE_URL.to_owned(),
            ..ProviderEndpoints::closed()
        },
    ));
    let dir = crate::common::ScratchDir::new("reads-catalog-audiodb-fill");
    crate::common::migrated_db(&dir.join("app.db"));
    let rig = AuthRig::new("reads-catalog-audiodb-fill").await;

    let off = catalog_on(
        Upstream::new(
            providers.clone(),
            Arc::new(test_settings(mb).with_advanced(AdvancedSettings {
                audiodb_enabled: false,
                audiodb_name_search_fallback: false,
                ..AdvancedSettings::default()
            })),
            crate::common::listening_store(&rig.platform),
        ),
        &dir,
    );
    assert!(!off.fill_artist_images(ARTIST).await);
    assert!(
        wire.sent().is_empty(),
        "audiodb_enabled = false must send 0 MB and 0 AudioDB calls"
    );

    let on_mbid_only = catalog_on(
        Upstream::new(
            providers,
            Arc::new(test_settings(mb).with_advanced(AdvancedSettings {
                audiodb_enabled: true,
                audiodb_name_search_fallback: false,
                ..AdvancedSettings::default()
            })),
            crate::common::listening_store(&rig.platform),
        ),
        &dir,
    );
    assert!(on_mbid_only.fill_artist_images(ARTIST).await);
    let sent = wire.sent();
    assert_eq!(sent.len(), 1, "only AudioDB artist-mb lookup should fire");
    assert!(
        sent[0].url.path().ends_with("/artist-mb.php"),
        "expected AudioDB artist-mb.php, got {}",
        sent[0].url
    );
}

#[tokio::test]
async fn owned_top_songs_skip_mb_and_keep_owned_track_numbers() {
    use droppedneedle_kernel::db::Lane;
    use droppedneedle_kernel::runtime_config::sections::ListenSource;
    use droppedneedle_providers::test_support::ScriptedWire;
    use droppedneedle_providers::{ProviderEndpoints, listenbrainz};

    const REC_OWNED: &str = "11111111-2222-4333-8444-555555555555";
    const REC_UNOWNED: &str = "22222222-3333-4444-8555-666666666666";
    const SHARED_REL: &str = "33333333-4444-4555-8666-777777777777";
    const LOCAL_RG: &str = "44444444-5555-4666-8777-888888888888";

    let mb = "http://127.0.0.1:9/ws/2";
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!(
            "{}/1/popularity/top-recordings-for-artist/{ARTIST}",
            listenbrainz::DEFAULT_BASE_URL
        ),
        200,
        &[],
        json!([
            {
                "recording_mbid": REC_OWNED,
                "recording_name": "Owned Song",
                "artist_name": "Radiohead",
                "release_mbid": SHARED_REL,
                "total_listen_count": 500
            },
            {
                "recording_mbid": REC_UNOWNED,
                "recording_name": "Unowned Song",
                "artist_name": "Radiohead",
                "release_mbid": SHARED_REL,
                "total_listen_count": 400
            }
        ])
        .to_string(),
    );
    // Shared release returns disc 1 track 9 for REC_OWNED and disc 1 track 3 for REC_UNOWNED.
    wire.answer(
        &format!("{mb}/release/{SHARED_REL}"),
        200,
        &[],
        json!({
            "id": SHARED_REL,
            "title": "Shared Release",
            "media": [{
                "position": 1,
                "tracks": [
                    {"id": "rt-1", "position": 9, "title": "Owned Song", "recording": {"id": REC_OWNED, "title": "Owned Song"}},
                    {"id": "rt-2", "position": 3, "title": "Unowned Song", "recording": {"id": REC_UNOWNED, "title": "Unowned Song"}}
                ]
            }]
        })
        .to_string(),
    );
    // Unowned song recording lookup returns an official studio album (no search needed!).
    wire.answer(
        &format!("{mb}/recording/{REC_UNOWNED}"),
        200,
        &[],
        json!({
            "id": REC_UNOWNED,
            "title": "Unowned Song",
            "releases": [{
                "id": SHARED_REL,
                "title": "Shared Release",
                "status": "Official",
                "date": "2000-01-01",
                "release-group": {"id": OK_COMPUTER, "primary-type": "Album", "secondary-types": []}
            }]
        })
        .to_string(),
    );

    let providers = Arc::new(Providers::over_wire(
        wire.clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        ProviderEndpoints {
            listenbrainz: listenbrainz::DEFAULT_BASE_URL.to_owned(),
            ..ProviderEndpoints::closed()
        },
    ));
    let dir = crate::common::ScratchDir::new("reads-catalog-owned-top-songs");
    let db_path = dir.join("app.db");
    crate::common::migrated_db(&db_path);
    let db = droppedneedle_kernel::db::Db::open_for_tests(&db_path).unwrap();
    db.write(Lane::Foreground, "seed owned track", move |tx| {
        tx.execute_batch(&format!(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
             VALUES ('a1', 'Radiohead', 'radiohead', 'group', 1, 1); \
             INSERT INTO local_artist_external_identities (local_artist_id, provider, provider_artist_id, decision_source, selected_at) \
             VALUES ('a1', 'musicbrainz', '{ARTIST}', 'manual', 1); \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_name, album_artist_name_folded, album_artist_id, grouping_source, created_at, updated_at, has_indexed_track) \
             VALUES ('al1', 'r1', 'g1', 'My Edition', 'my edition', 'Radiohead', 'radiohead', 'a1', 'automatic', 1, 1, 1); \
             INSERT INTO local_album_external_identities (local_album_id, provider, release_group_mbid, decision_source, selected_at) \
             VALUES ('al1', 'musicbrainz', '{LOCAL_RG}', 'manual', 1); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title, album_title_folded, disc_number, track_number, file_format, availability, ingest_source, imported_at, membership_source) \
             VALUES ('t1', 'al1', 'r1', '/music/owned.flac', 'owned.flac', 'h1', 1, 1, 's1', 'Owned Song', 'owned song', 'My Edition', 'my edition', 2, 5, 'flac', 'indexed', 'scan', 1, 'automatic'); \
             INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role, credited_name) \
             VALUES ('t1', 0, 'a1', 'main', 'Radiohead'); \
             INSERT INTO local_track_external_identities (local_track_id, provider, recording_mbid, decision_source, selected_at) \
             VALUES ('t1', 'musicbrainz', '{REC_OWNED}', 'manual', 1);"
        ))?;
        Ok::<_, droppedneedle_kernel::db::DbError>(())
    })
    .await
    .unwrap();

    let rig = AuthRig::new("reads-catalog-owned-top-songs").await;
    rig.seed_user("ada", Role::User).await;
    link_listenbrainz(&rig).await;
    let catalog = catalog_on(
        Upstream::new(
            providers.clone(),
            Arc::new(test_settings(mb)),
            crate::common::listening_store(&rig.platform),
        ),
        &dir,
    );

    // First call triggers background warming for the unowned song only.
    let first = catalog
        .artist_page_top_songs(&user_view(), ARTIST, 5, Some(ListenSource::Listenbrainz))
        .await
        .unwrap();
    assert_eq!(first.songs[0].disc_number, Some(2));
    assert_eq!(first.songs[0].track_number, Some(5));
    assert_eq!(first.songs[0].release_group_mbid.as_deref(), Some(LOCAL_RG));

    // Wait deterministically for background release & recording warming to commit.
    tokio::time::timeout(crate::common::PATIENCE, catalog.drain_warming())
        .await
        .expect("background warming finishes");
    let mb_rows = providers
        .cache
        .stats()
        .await
        .iter()
        .find(|stats| stats.source == droppedneedle_providers::Source::MusicBrainz)
        .map_or(0, |stats| stats.rows);
    assert!(mb_rows >= 2, "expected release and recording cache rows");

    // Second call reads the now-cached shared release: owned song must keep disc 2 track 5!
    let second = catalog
        .artist_page_top_songs(&user_view(), ARTIST, 5, Some(ListenSource::Listenbrainz))
        .await
        .unwrap();
    assert_eq!(
        second.songs[0].disc_number,
        Some(2),
        "owned song disc_number must not be clobbered by shared release"
    );
    assert_eq!(
        second.songs[0].track_number,
        Some(5),
        "owned song track_number must not be clobbered by shared release"
    );
    assert_eq!(second.songs[1].disc_number, Some(1));
    assert_eq!(second.songs[1].track_number, Some(3));
    assert_eq!(
        second.songs[1].release_group_mbid.as_deref(),
        Some(OK_COMPUTER)
    );

    let sent = wire.sent();
    assert!(
        !sent.iter().any(|s| s.url.path().ends_with(REC_OWNED)),
        "owned song must not trigger lookup_recording"
    );
    assert!(
        !sent
            .iter()
            .any(|s| s.url.path().ends_with("/ws/2/recording")),
        "unowned song with official album release must skip search_recordings_query: {sent:?}"
    );
}

#[tokio::test]
async fn warm_song_group_falls_back_to_search_for_compilation_only_recording() {
    use droppedneedle_kernel::runtime_config::sections::ListenSource;
    use droppedneedle_providers::test_support::ScriptedWire;
    use droppedneedle_providers::{ProviderEndpoints, listenbrainz};

    const REC_COMP: &str = "55555555-6666-4777-8888-999999999999";
    const COMP_RG: &str = "66666666-7777-4888-8999-aaaaaaaaaaaa";
    const COMP_REL: &str = "77777777-8888-4999-8aaa-bbbbbbbbbbbb";

    let mb = "http://127.0.0.1:9/ws/2";
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!(
            "{}/1/popularity/top-recordings-for-artist/{ARTIST}",
            listenbrainz::DEFAULT_BASE_URL
        ),
        200,
        &[],
        json!([{
            "recording_mbid": REC_COMP,
            "recording_name": "Karma Police",
            "artist_name": "Radiohead",
            "total_listen_count": 300
        }])
        .to_string(),
    );
    wire.answer(
        &format!("{mb}/recording/{REC_COMP}"),
        200,
        &[],
        json!({
            "id": REC_COMP,
            "title": "Karma Police",
            "releases": [{
                "id": COMP_REL,
                "title": "Greatest Hits",
                "status": "Official",
                "date": "2008-01-01",
                "release-group": {"id": COMP_RG, "primary-type": "Album", "secondary-types": ["Compilation"]}
            }]
        })
        .to_string(),
    );
    wire.answer(
        &format!("{mb}/recording"),
        200,
        &[],
        json!({
            "count": 1,
            "offset": 0,
            "recordings": [{
                "id": REC_COMP,
                "title": "Karma Police",
                "releases": [{
                    "id": RELEASE_CD,
                    "title": "OK Computer",
                    "status": "Official",
                    "date": "1997-06-16",
                    "release-group": {"id": OK_COMPUTER, "primary-type": "Album", "secondary-types": []}
                }]
            }]
        })
        .to_string(),
    );
    let providers = Arc::new(Providers::over_wire(
        wire.clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        ProviderEndpoints {
            listenbrainz: listenbrainz::DEFAULT_BASE_URL.to_owned(),
            ..ProviderEndpoints::closed()
        },
    ));
    let dir = crate::common::ScratchDir::new("reads-catalog-comp-fallback");
    crate::common::migrated_db(&dir.join("app.db"));
    let rig = AuthRig::new("reads-catalog-comp-fallback").await;
    rig.seed_user("ada", Role::User).await;
    link_listenbrainz(&rig).await;
    let catalog = catalog_on(
        Upstream::new(
            providers,
            Arc::new(test_settings(mb)),
            crate::common::listening_store(&rig.platform),
        ),
        &dir,
    );

    catalog
        .artist_page_top_songs(&user_view(), ARTIST, 5, Some(ListenSource::Listenbrainz))
        .await
        .unwrap();
    tokio::time::timeout(crate::common::PATIENCE, catalog.drain_warming())
        .await
        .expect("fallback search warm finishes");
    let sent = wire.sent();
    assert!(
        sent.iter().any(|s| s.url.path().ends_with(REC_COMP)),
        "lookup_recording must run first"
    );
    assert!(
        sent.iter()
            .any(|s| s.url.path().ends_with("/ws/2/recording")),
        "compilation-only lookup_recording must fall back to search_recordings_query"
    );
}

#[tokio::test]
async fn warm_releases_and_song_groups_meter_and_stop_at_daily_budget() {
    use droppedneedle_catalog::discover::facts::plan;
    use droppedneedle_kernel::db::Lane;
    use droppedneedle_kernel::runtime_config::sections::ListenSource;
    use droppedneedle_providers::test_support::ScriptedWire;
    use droppedneedle_providers::{ProviderEndpoints, listenbrainz};

    const ARTIST_1: &str = "11111111-1111-4111-8111-111111111111";
    const ARTIST_2: &str = "22222222-2222-4222-8222-222222222222";
    const ARTIST_3: &str = "33333333-3333-4333-8333-333333333333";
    const ARTIST_4: &str = "44444444-4444-4444-8444-444444444444";
    const ARTIST_5: &str = "55555555-5555-4555-8555-555555555555";

    const REL_1: &str = "a1111111-1111-4111-8111-111111111111";
    const REC_1: &str = "b1111111-1111-4111-8111-111111111111";
    const COMP_RG: &str = "c1111111-1111-4111-8111-111111111111";

    const REL_2A: &str = "a2222222-2222-4222-8222-222222222221";
    const REL_2B: &str = "a2222222-2222-4222-8222-222222222222";
    const REC_2A: &str = "b2222222-2222-4222-8222-222222222221";
    const REC_2B: &str = "b2222222-2222-4222-8222-222222222222";

    const REC_3A: &str = "b3333333-3333-4333-8333-333333333331";
    const REC_3B: &str = "b3333333-3333-4333-8333-333333333332";

    const REL_4: &str = "a4444444-4444-4444-8444-444444444444";
    const REC_4: &str = "b4444444-4444-4444-8444-444444444444";

    const REL_5: &str = "a5555555-5555-4555-8555-555555555555";
    const REC_5: &str = "b5555555-5555-4555-8555-555555555555";

    let mb = "http://127.0.0.1:9/musicbrainz/ws/2";
    let wire = Arc::new(ScriptedWire::new());
    let answer_top = |artist: &str, body: Value| {
        wire.answer(
            &format!(
                "{}/1/popularity/top-recordings-for-artist/{artist}",
                listenbrainz::DEFAULT_BASE_URL
            ),
            200,
            &[],
            body.to_string(),
        );
    };
    let answer_release = |rel: &str, rec: &str| {
        wire.answer(
            &format!("{mb}/release/{rel}"),
            200,
            &[],
            json!({
                "id": rel,
                "title": "Album",
                "media": [{
                    "position": 1,
                    "tracks": [{
                        "id": "rt-1",
                        "position": 1,
                        "title": "Track",
                        "recording": {"id": rec, "title": "Track"}
                    }]
                }]
            })
            .to_string(),
        );
    };
    let answer_comp_recording = |rec: &str, title: &str| {
        wire.answer(
            &format!("{mb}/recording/{rec}"),
            200,
            &[],
            json!({
                "id": rec,
                "title": title,
                "releases": [{
                    "id": REL_1,
                    "title": "Greatest Hits",
                    "status": "Official",
                    "date": "2008-01-01",
                    "release-group": {
                        "id": COMP_RG,
                        "primary-type": "Album",
                        "secondary-types": ["Compilation"]
                    }
                }]
            })
            .to_string(),
        );
    };

    // Artist 1: 1 uncached release + 1 compilation-only song (1 release + 1 recording + 1 search = 3 MB calls).
    answer_top(
        ARTIST_1,
        json!([{
            "recording_mbid": REC_1,
            "recording_name": "Karma Police",
            "artist_name": "Radiohead",
            "release_mbid": REL_1,
            "total_listen_count": 300
        }]),
    );
    answer_release(REL_1, REC_1);
    answer_comp_recording(REC_1, "Karma Police");
    wire.answer(
        &format!("{mb}/recording"),
        200,
        &[],
        json!({
            "count": 2,
            "offset": 0,
            "recordings": [
                {
                    "id": REC_1,
                    "title": "Karma Police",
                    "releases": [{
                        "id": RELEASE_CD,
                        "title": "OK Computer",
                        "status": "Official",
                        "date": "1997-06-16",
                        "release-group": {"id": OK_COMPUTER, "primary-type": "Album", "secondary-types": []}
                    }]
                },
                {
                    "id": REC_3A,
                    "title": "Mid Budget Song",
                    "releases": [{
                        "id": RELEASE_CD,
                        "title": "OK Computer",
                        "status": "Official",
                        "date": "1997-06-16",
                        "release-group": {"id": OK_COMPUTER, "primary-type": "Album", "secondary-types": []}
                    }]
                }
            ]
        })
        .to_string(),
    );

    // Artist 2: 2 uncached releases with recording groups already mapped in LB (so only warm_releases runs).
    answer_top(
        ARTIST_2,
        json!([
            {
                "recording_mbid": REC_2A,
                "recording_name": "Song 2A",
                "artist_name": "Artist 2",
                "release_mbid": REL_2A,
                "total_listen_count": 200
            },
            {
                "recording_mbid": REC_2B,
                "recording_name": "Song 2B",
                "artist_name": "Artist 2",
                "release_mbid": REL_2B,
                "total_listen_count": 100
            }
        ]),
    );
    wire.on(
        droppedneedle_providers::executor::Method::Post,
        &format!("{}/1/metadata/recording/", listenbrainz::DEFAULT_BASE_URL),
        droppedneedle_providers::test_support::Scripted::Answer {
            status: 200,
            headers: Vec::new(),
            body: json!({
                REC_2A: {"release": {"release_group_mbid": OK_COMPUTER}},
                REC_2B: {"release": {"release_group_mbid": KID_A}}
            })
            .to_string()
            .into_bytes(),
        },
    );
    answer_release(REL_2A, REC_2A);
    answer_release(REL_2B, REC_2B);

    // Artist 3: 2 unowned songs with no original_release_mbid (only warm_song_group runs).
    // REC_3A is compilation-only (wants 2 MB calls: lookup_recording + search_recordings_query).
    answer_top(
        ARTIST_3,
        json!([
            {
                "recording_mbid": REC_3A,
                "recording_name": "Mid Budget Song",
                "artist_name": "Artist 3",
                "total_listen_count": 200
            },
            {
                "recording_mbid": REC_3B,
                "recording_name": "Second Song",
                "artist_name": "Artist 3",
                "total_listen_count": 100
            }
        ]),
    );
    answer_comp_recording(REC_3A, "Mid Budget Song");
    answer_comp_recording(REC_3B, "Second Song");

    // Artist 4: needs both warm_releases and warm_song_group while budget == 0.
    answer_top(
        ARTIST_4,
        json!([{
            "recording_mbid": REC_4,
            "recording_name": "Zero Budget Song",
            "artist_name": "Artist 4",
            "release_mbid": REL_4,
            "total_listen_count": 100
        }]),
    );
    answer_release(REL_4, REC_4);
    answer_comp_recording(REC_4, "Zero Budget Song");

    // Artist 5: single cold page needing both warm_releases and warm_song_group at room == 1.
    answer_top(
        ARTIST_5,
        json!([{
            "recording_mbid": REC_5,
            "recording_name": "Combined Budget Song",
            "artist_name": "Artist 5",
            "release_mbid": REL_5,
            "total_listen_count": 100
        }]),
    );
    answer_release(REL_5, REC_5);
    answer_comp_recording(REC_5, "Combined Budget Song");

    let rig = AuthRig::new("reads-catalog-mb-budget").await;
    rig.seed_user("ada", Role::User).await;
    rig.sign_in(USER, TOKEN).await;
    link_listenbrainz(&rig).await;

    let providers = Arc::new(Providers::unpaced_on(
        wire.clone(),
        rig.platform.clock.clone(),
        ProviderEndpoints {
            musicbrainz: mb.to_owned(),
            listenbrainz: listenbrainz::DEFAULT_BASE_URL.to_owned(),
            ..ProviderEndpoints::closed()
        },
    ));
    let catalog = Catalog::new(
        Upstream::new(
            providers.clone(),
            Arc::new(
                crate::common::bundles::TestCatalogSettings::official().with_listenbrainz(true),
            ),
            crate::common::listening_store(&rig.platform),
        ),
        LocalCatalog::new(rig.platform.db.clone()),
        crate::common::bundles::quiet_page_sources(&rig.platform.db, rig.platform.clock.clone()),
    );

    let today = rig.platform.clock.now_ms().div_euclid(86_400_000);
    let ceiling = i64::try_from(plan::ceiling(1)).unwrap();
    let mb_reads = || {
        let db = rig.platform.db.clone();
        async move {
            db.read("test.mb_reads", move |conn| {
                conn.query_row(
                    "SELECT COALESCE(SUM(reads), 0) FROM catalog_background_read_days \
                     WHERE day = ?1 AND source = 'musicbrainz'",
                    [today],
                    |row| row.get::<_, i64>(0),
                )
                .map_err(droppedneedle_kernel::db::DbError::from)
            })
            .await
            .unwrap()
        }
    };
    let set_mb_reads = |reads: i64| {
        let db = rig.platform.db.clone();
        async move {
            db.write(Lane::Foreground, "test.set_mb_reads", move |tx| {
                tx.execute(
                    "INSERT INTO catalog_background_read_days (day, source, reads) \
                     VALUES (?1, 'musicbrainz', ?2) \
                     ON CONFLICT (day, source) DO UPDATE SET reads = excluded.reads",
                    rusqlite::params![today, reads],
                )?;
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            })
            .await
            .unwrap();
        }
    };
    let mb_calls = || {
        wire.sent()
            .into_iter()
            .filter(|s| s.url.path().starts_with("/musicbrainz/"))
            .count()
    };

    // 1) Budget available: 1 release + 1 recording lookup + 1 recording search = 3 calls counted.
    catalog
        .artist_page_top_songs(&user_view(), ARTIST_1, 5, Some(ListenSource::Listenbrainz))
        .await
        .unwrap();
    tokio::time::timeout(crate::common::PATIENCE, catalog.drain_warming())
        .await
        .expect("initial warm finishes");
    assert_eq!(mb_calls(), 3, "expected 1 release + 2 song_group MB calls");
    assert_eq!(
        mb_reads().await,
        3,
        "all 3 outbound MB calls must be metered"
    );

    // Repeat call hits cache: 0 new MB calls and 0 budget burned.
    let cached = catalog
        .artist_page_top_songs(&user_view(), ARTIST_1, 5, Some(ListenSource::Listenbrainz))
        .await
        .unwrap();
    assert_eq!(cached.songs[0].track_number, Some(1));
    assert_eq!(
        cached.songs[0].release_group_mbid.as_deref(),
        Some(OK_COMPUTER)
    );
    tokio::time::timeout(crate::common::PATIENCE, catalog.drain_warming())
        .await
        .expect("cache hit leaves no background warm running");
    assert_eq!(mb_calls(), 3, "cache hits must not dial MusicBrainz");
    assert_eq!(mb_reads().await, 3, "cache hits must not burn MB budget");

    // 2) room == 1 for warm_releases (2 uncached releases): sends exactly 1, stops at ceiling.
    set_mb_reads(ceiling - 1).await;
    let before = mb_calls();
    catalog
        .artist_page_top_songs(&user_view(), ARTIST_2, 5, Some(ListenSource::Listenbrainz))
        .await
        .unwrap();
    tokio::time::timeout(crate::common::PATIENCE, catalog.drain_warming())
        .await
        .expect("warm_releases finishes");
    assert_eq!(
        mb_calls() - before,
        1,
        "warm_releases with room == 1 must send only 1 release lookup"
    );
    assert_eq!(
        mb_reads().await,
        ceiling,
        "warm_releases must not overshoot ceiling"
    );

    // 3) room == 1 for warm_song_group (compilation-only song wanting 2 calls + second song):
    //    sends only 1 lookup_recording, skips search_recordings_query and second song, and
    //    never poisons the cache with a partial miss.
    set_mb_reads(ceiling - 1).await;
    let before = mb_calls();
    catalog
        .artist_page_top_songs(&user_view(), ARTIST_3, 5, Some(ListenSource::Listenbrainz))
        .await
        .unwrap();
    tokio::time::timeout(crate::common::PATIENCE, catalog.drain_warming())
        .await
        .expect("warm_song_group finishes");
    assert_eq!(
        mb_calls() - before,
        1,
        "warm_song_group with room == 1 must send only 1 MB call and stop before fallback search"
    );
    assert_eq!(
        mb_reads().await,
        ceiling,
        "warm_song_group must not overshoot ceiling"
    );
    // Verify no partial entry was cached while budget is still 0, then restore budget and
    // confirm a retry completes the fallback search and resolves OK_COMPUTER.
    let uncached = catalog
        .artist_page_top_songs(&user_view(), ARTIST_3, 5, Some(ListenSource::Listenbrainz))
        .await
        .unwrap();
    assert_eq!(
        uncached.songs[0].release_group_mbid, None,
        "mid-lookup budget exhaustion must not cache a partial compilation group"
    );
    set_mb_reads(0).await;
    catalog
        .artist_page_top_songs(&user_view(), ARTIST_3, 5, Some(ListenSource::Listenbrainz))
        .await
        .unwrap();
    tokio::time::timeout(crate::common::PATIENCE, catalog.drain_warming())
        .await
        .expect("retry warm finishes");
    let retry = catalog
        .artist_page_top_songs(&user_view(), ARTIST_3, 5, Some(ListenSource::Listenbrainz))
        .await
        .unwrap();
    assert!(retry.songs[1].release_group_mbid.is_some());
    assert!(mb_reads().await >= 4);
    assert_eq!(
        retry.songs[0].release_group_mbid.as_deref(),
        Some(OK_COMPUTER),
        "restoring budget must let the unpoisoned song_to_rg entry retry and resolve OK_COMPUTER"
    );

    // 4) Single cold artist page needing both warm_releases and warm_song_group at room == 1:
    //    both run sequentially in one warm task, so exactly 1 MB call goes out (no overshoot).
    set_mb_reads(ceiling - 1).await;
    let before = mb_calls();
    catalog
        .artist_page_top_songs(&user_view(), ARTIST_5, 5, Some(ListenSource::Listenbrainz))
        .await
        .unwrap();
    tokio::time::timeout(crate::common::PATIENCE, catalog.drain_warming())
        .await
        .expect("combined cold warm finishes");
    let check = catalog
        .artist_page_top_songs(&user_view(), ARTIST_5, 5, Some(ListenSource::Listenbrainz))
        .await
        .unwrap();
    assert_eq!(
        check.songs[0].track_number,
        Some(1),
        "combined cold page must warm its release track number"
    );
    assert_eq!(
        mb_calls() - before,
        1,
        "combined cold page with room == 1 must send only 1 MB call across releases and song groups"
    );
    assert_eq!(
        mb_reads().await,
        ceiling,
        "combined cold page must not overshoot ceiling"
    );

    // 5) Budget exhausted (room == 0): artist_page_top_songs still succeeds and sends 0 MB calls.
    let before = mb_calls();
    let page = catalog
        .artist_page_top_songs(&user_view(), ARTIST_4, 5, Some(ListenSource::Listenbrainz))
        .await
        .unwrap();
    assert_eq!(page.songs.len(), 1);
    tokio::time::timeout(crate::common::PATIENCE, catalog.drain_warming())
        .await
        .expect("exhausted budget leaves no warm running");
    assert_eq!(
        mb_calls() - before,
        0,
        "exhausted MB budget must skip both warm_releases and warm_song_group"
    );
    assert_eq!(mb_reads().await, ceiling);
}

#[tokio::test]
async fn precache_library_since_filters_by_watermark() {
    use droppedneedle_kernel::db::Lane;

    let dir = crate::common::ScratchDir::new("reads-catalog-precache-since");
    let db_path = dir.join("app.db");
    crate::common::migrated_db(&db_path);
    let db = droppedneedle_kernel::db::Db::open_for_tests(&db_path).unwrap();
    db.write(Lane::Foreground, "seed old and new albums", move |tx| {
        tx.execute_batch(&format!(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) VALUES \
               ('a-old', 'Old Band', 'old band', 'group', 1000, 1000), \
               ('a-new', 'New Band', 'new band', 'group', 5000, 5000); \
             INSERT INTO local_artist_external_identities (local_artist_id, provider, provider_artist_id, decision_source, selected_at) VALUES \
               ('a-old', 'musicbrainz', '{ARTIST}', 'manual', 1000), \
               ('a-new', 'musicbrainz', '{PORTISHEAD_ID}', 'manual', 5000); \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_name, album_artist_name_folded, album_artist_id, grouping_source, created_at, updated_at, has_indexed_track) VALUES \
               ('al-old', 'r1', 'g-old', 'Old Album', 'old album', 'Old Band', 'old band', 'a-old', 'automatic', 1000, 1000, 1), \
               ('al-new', 'r1', 'g-new', 'New Album', 'new album', 'New Band', 'new band', 'a-new', 'automatic', 5000, 5000, 1); \
             INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role, credited_name) VALUES \
               ('al-old', 0, 'a-old', 'main', 'Old Band'), \
               ('al-new', 0, 'a-new', 'main', 'New Band'); \
             INSERT INTO local_album_external_identities (local_album_id, provider, release_group_mbid, decision_source, selected_at) VALUES \
               ('al-old', 'musicbrainz', '{OK_COMPUTER}', 'manual', 1000), \
               ('al-new', 'musicbrainz', '{KID_A}', 'manual', 5000);"
        ))?;
        Ok::<_, droppedneedle_kernel::db::DbError>(())
    })
    .await
    .unwrap();

    let rig = AuthRig::new("reads-catalog-precache-since").await;
    let catalog = catalog_on(
        Upstream::new(
            Arc::new(Providers::closed()),
            Arc::new(test_settings("http://127.0.0.1:9/ws/2")),
            crate::common::listening_store(&rig.platform),
        ),
        &dir,
    );

    let full = catalog.precache_library().await.unwrap();
    assert_eq!(full.artists.len(), 2);
    assert_eq!(full.albums.len(), 2);

    let incremental = catalog.precache_library_since(3000).await.unwrap();
    assert_eq!(incremental.artists.len(), 1);
    assert_eq!(incremental.artists[0].mbid, PORTISHEAD_ID);
    assert_eq!(incremental.albums.len(), 1);
    assert_eq!(incremental.albums[0].release_group_mbid, KID_A);
}

#[tokio::test]
async fn background_artist_images_skips_live_audiodb_on_shared_key() {
    use droppedneedle_providers::test_support::ScriptedWire;
    use droppedneedle_providers::{
        ProviderEndpoints, RequestPriority, audiodb, musicbrainz, wikidata,
    };

    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{}/123/artist-mb.php", audiodb::DEFAULT_BASE_URL),
        200,
        &[],
        audiodb_fixture("artist_mb_found.json"),
    );
    wire.answer(
        &format!(
            "{}/custom-paid-key/artist-mb.php",
            audiodb::DEFAULT_BASE_URL
        ),
        200,
        &[],
        audiodb_fixture("artist_mb_found.json"),
    );
    wire.answer(
        &format!("{}/w/api.php", wikidata::WIKIDATA_BASE),
        200,
        &[],
        include_str!("../fixtures/wikidata/search_p434_no_hits.json"),
    );
    wire.answer(
        &format!("{}/artist/{ARTIST}", musicbrainz::MB_API_BASE),
        200,
        &[],
        fixture("mb_artist.json"),
    );
    wire.answer(
        &format!("{}/w/api.php", wikidata::WIKIDATA_BASE),
        200,
        &[],
        {
            let claims: serde_json::Value =
                serde_json::from_str(&wikidata_fixture("claims_p18_found.json")).unwrap();
            json!({"entities": {"Q44190": {"id": "Q44190", "claims": claims["claims"]}}})
                .to_string()
        },
    );
    wire.answer(
        &format!("{}/w/api.php", wikidata::COMMONS_BASE),
        200,
        &[],
        wikidata_fixture("commons_imageinfo_credit.json"),
    );
    let providers = Arc::new(Providers::over_wire(
        wire.clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        ProviderEndpoints {
            musicbrainz: musicbrainz::MB_API_BASE.to_owned(),
            audiodb: audiodb::DEFAULT_BASE_URL.to_owned(),
            wikidata: wikidata::WIKIDATA_BASE.to_owned(),
            commons: wikidata::COMMONS_BASE.to_owned(),
            ..ProviderEndpoints::closed()
        },
    ));
    let dir = crate::common::ScratchDir::new("reads-catalog-bg-audiodb-key");
    crate::common::migrated_db(&dir.join("app.db"));
    let rig = AuthRig::new("reads-catalog-bg-audiodb-key").await;
    let settings =
        Arc::new(test_settings(musicbrainz::MB_API_BASE).with_dynamic_audiodb_key("123"));
    let catalog = catalog_on(
        Upstream::new(
            providers,
            settings.clone(),
            crate::common::listening_store(&rig.platform),
        ),
        &dir,
    );

    let shared = catalog
        .artist_image_candidates(ARTIST, RequestPriority::BackgroundSync)
        .await;
    assert!(
        !shared.images.is_empty(),
        "still resolves Wikidata/Commons fallback"
    );
    let audiodb_hits_shared = wire
        .sent()
        .iter()
        .filter(|s| s.url.as_str().contains("theaudiodb.com"))
        .count();
    assert_eq!(
        audiodb_hits_shared, 0,
        "background warming must not dial AudioDB on the shared free key"
    );

    settings.set_audiodb_key("custom-paid-key");
    let custom = catalog
        .artist_image_candidates(ARTIST, RequestPriority::BackgroundSync)
        .await;
    assert!(!custom.images.is_empty());
    let audiodb_hits_custom = wire
        .sent()
        .iter()
        .filter(|s| s.url.as_str().contains("custom-paid-key"))
        .count();
    assert_eq!(
        audiodb_hits_custom, 1,
        "background warming dials AudioDB when a custom key is configured"
    );
}

/// `GET /api/v3/albums/{album_id}/about` returns Wikipedia summary, canonical
/// `source_url`, and merged case-insensitively deduplicated MB + LB tags with
/// zero Last.fm calls and zero TheAudioDB calls (both for Wikidata QID
/// sitelinks and for direct Wikipedia URLs).
#[tokio::test]
async fn album_about_returns_wikipedia_summary_and_merged_tags_without_lastfm_or_audiodb() {
    use droppedneedle_providers::test_support::ScriptedWire;
    use droppedneedle_providers::{
        ProviderEndpoints, RequestPriority, audiodb, lastfm, listenbrainz, musicbrainz, wikidata,
    };

    let wire = Arc::new(ScriptedWire::new());
    // Album 1: Wikidata relation only -> resolves sitelink -> Wikipedia extract + canonical URL.
    let rg_wikidata = json!({
        "id": OK_COMPUTER,
        "title": "OK Computer",
        "first-release-date": "1997-05-21",
        "primary-type": "Album",
        "artist-credit": [{"name": "Radiohead", "joinphrase": "", "artist": {"id": ARTIST, "name": "Radiohead"}}],
        "releases": [],
        "tags": [
            {"name": "Alternative Rock", "count": 20},
            {"name": "art rock", "count": 15},
            {"name": "alternative rock", "count": 5},
            {"name": "90s", "count": 8}
        ],
        "relations": [
            {"type": "wikidata", "type-id": "rel-wd", "url": {"resource": "https://www.wikidata.org/wiki/Q207807"}}
        ]
    })
    .to_string();
    wire.answer(
        &format!("{}/release-group/{OK_COMPUTER}", musicbrainz::MB_API_BASE),
        200,
        &[],
        rg_wikidata,
    );
    wire.answer(
        &format!("{}/w/api.php", wikidata::WIKIDATA_BASE),
        200,
        &[],
        json!({
            "entities": {
                "Q207807": {
                    "id": "Q207807",
                    "sitelinks": {
                        "enwiki": { "title": "OK Computer" }
                    },
                    "claims": {}
                }
            }
        })
        .to_string(),
    );
    wire.answer(
        "https://en.wikipedia.org/w/api.php",
        200,
        &[],
        json!({
            "query": {
                "pages": {
                    "123": {
                        "pageid": 123,
                        "title": "OK Computer",
                        "extract": "OK Computer is the third studio album by the English rock band Radiohead."
                    }
                }
            }
        })
        .to_string(),
    );
    wire.answer(
        &format!(
            "{}/1/metadata/release_group/",
            listenbrainz::DEFAULT_BASE_URL
        ),
        200,
        &[],
        json!({
            OK_COMPUTER: {
                "tag": {
                    "artist": [],
                    "release_group": [
                        {"tag": "alternative rock", "count": 40, "genre_mbid": "g-alt"},
                        {"tag": "electronic", "count": 12, "genre_mbid": "g-elec"},
                        {"tag": "british", "count": 9, "genre_mbid": null}
                    ]
                }
            }
        })
        .to_string(),
    );

    // Album 2: direct Wikipedia URL relation.
    let rg_direct = json!({
        "id": KID_A,
        "title": "Kid A",
        "first-release-date": "2000-10-02",
        "primary-type": "Album",
        "artist-credit": [{"name": "Radiohead", "joinphrase": "", "artist": {"id": ARTIST, "name": "Radiohead"}}],
        "releases": [],
        "tags": [{"name": "electronic", "count": 30}],
        "relations": [
            {"type": "wikipedia", "type-id": "rel-wp", "url": {"resource": "https://en.wikipedia.org/wiki/Kid_A"}}
        ]
    })
    .to_string();
    wire.answer(
        &format!("{}/release-group/{KID_A}", musicbrainz::MB_API_BASE),
        200,
        &[],
        rg_direct,
    );
    wire.answer(
        "https://en.wikipedia.org/w/api.php",
        200,
        &[],
        json!({
            "query": {
                "pages": {
                    "456": {
                        "pageid": 456,
                        "title": "Kid A",
                        "extract": "Kid A is the fourth studio album by the English rock band Radiohead."
                    }
                }
            }
        })
        .to_string(),
    );
    wire.answer(
        &format!(
            "{}/1/metadata/release_group/",
            listenbrainz::DEFAULT_BASE_URL
        ),
        200,
        &[],
        "{}",
    );

    let providers = Arc::new(Providers::unpaced_at(
        wire.clone(),
        ProviderEndpoints {
            musicbrainz: musicbrainz::MB_API_BASE.to_owned(),
            listenbrainz: listenbrainz::DEFAULT_BASE_URL.to_owned(),
            wikidata: wikidata::WIKIDATA_BASE.to_owned(),
            wikipedia: wikidata::WIKIPEDIA_PATTERN.to_owned(),
            audiodb: audiodb::DEFAULT_BASE_URL.to_owned(),
            lastfm: lastfm::DEFAULT_BASE_URL.to_owned(),
            ..ProviderEndpoints::closed()
        },
    ));
    let dir = crate::common::ScratchDir::new("reads-catalog-album-about");
    crate::common::migrated_db(&dir.join("app.db"));
    let rig = AuthRig::new("reads-catalog-album-about").await;
    rig.seed_user("ada", Role::User).await;
    rig.sign_in(USER, TOKEN).await;
    let catalog = catalog_on(
        Upstream::new(
            providers,
            Arc::new(test_settings(musicbrainz::MB_API_BASE)),
            crate::common::listening_store(&rig.platform),
        ),
        &dir,
    );
    let app = with_test_principal(
        metadata::routes()
            .with_state(CatalogDeps { catalog })
            .into_router(),
        test_principal(USER, Role::User, "sess-about", SessionKind::Standard),
    );

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/v3/albums/{OK_COMPUTER}/about"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["summary"],
        "OK Computer is the third studio album by the English rock band Radiohead."
    );
    assert_eq!(
        body["source_url"],
        "https://en.wikipedia.org/wiki/OK_Computer"
    );
    let tags: Vec<&str> = body["tags"]
        .as_array()
        .expect("tags array")
        .iter()
        .map(|v| v.as_str().expect("tag string"))
        .collect();
    assert_eq!(
        tags,
        vec![
            "alternative rock",
            "electronic",
            "art rock",
            "90s",
            "british"
        ]
    );

    let (status2, body2) = call(
        &app,
        Method::GET,
        &format!("/api/v3/albums/{KID_A}/about"),
        None,
    )
    .await;
    assert_eq!(status2, StatusCode::OK, "{body2}");
    assert_eq!(
        body2["summary"],
        "Kid A is the fourth studio album by the English rock band Radiohead."
    );
    assert_eq!(body2["source_url"], "https://en.wikipedia.org/wiki/Kid_A");
    assert_eq!(body2["tags"], json!(["electronic"]));

    let sent = wire.sent();
    assert!(
        sent.iter().all(|req| !req.url.as_str().contains("lastfm")
            && !req.url.as_str().contains("audioscrobbler")),
        "album about must make zero Last.fm calls"
    );
    assert!(
        sent.iter()
            .all(|req| !req.url.as_str().contains("theaudiodb.com")),
        "album about must make zero AudioDB calls"
    );
    let _ = RequestPriority::UserInitiated;
}

/// `GET /api/v3/albums/{album_id}/about` returns empty fields gracefully when
/// MusicBrainz has no `url-rels` or tags, and omits `source_url` whenever
/// Wikipedia returns no summary.
#[tokio::test]
async fn album_about_returns_empty_when_musicbrainz_has_no_wiki_or_tags() {
    use droppedneedle_providers::test_support::ScriptedWire;
    use droppedneedle_providers::{ProviderEndpoints, listenbrainz, musicbrainz, wikidata};

    let wire = Arc::new(ScriptedWire::new());
    let rg_bare = json!({
        "id": LIVE,
        "title": "Bare Album",
        "primary-type": "Album",
        "artist-credit": [{"name": "Radiohead", "joinphrase": "", "artist": {"id": ARTIST, "name": "Radiohead"}}],
        "releases": [],
        "tags": [],
        "relations": []
    })
    .to_string();
    wire.answer(
        &format!("{}/release-group/{LIVE}", musicbrainz::MB_API_BASE),
        200,
        &[],
        rg_bare,
    );
    wire.answer(
        &format!(
            "{}/1/metadata/release_group/",
            listenbrainz::DEFAULT_BASE_URL
        ),
        200,
        &[],
        "{}",
    );
    // Album with a wiki link whose Wikipedia page is missing -> source_url must be None.
    let rg_missing_wiki = json!({
        "id": DUMMY_GROUP,
        "title": "Missing Wiki",
        "primary-type": "Album",
        "artist-credit": [{"name": "Radiohead", "joinphrase": "", "artist": {"id": ARTIST, "name": "Radiohead"}}],
        "releases": [],
        "tags": [],
        "relations": [
            {"type": "wikipedia", "type-id": "rel-wp", "url": {"resource": "https://en.wikipedia.org/wiki/Nonexistent_Album"}}
        ]
    })
    .to_string();
    wire.answer(
        &format!("{}/release-group/{DUMMY_GROUP}", musicbrainz::MB_API_BASE),
        200,
        &[],
        rg_missing_wiki,
    );
    wire.answer(
        "https://en.wikipedia.org/w/api.php",
        200,
        &[],
        json!({"query": {"pages": {"-1": {"missing": ""}}}}).to_string(),
    );

    let providers = Arc::new(Providers::unpaced_at(
        wire.clone(),
        ProviderEndpoints {
            musicbrainz: musicbrainz::MB_API_BASE.to_owned(),
            listenbrainz: listenbrainz::DEFAULT_BASE_URL.to_owned(),
            wikidata: wikidata::WIKIDATA_BASE.to_owned(),
            wikipedia: wikidata::WIKIPEDIA_PATTERN.to_owned(),
            ..ProviderEndpoints::closed()
        },
    ));
    let dir = crate::common::ScratchDir::new("reads-catalog-album-about-empty");
    crate::common::migrated_db(&dir.join("app.db"));
    let rig = AuthRig::new("reads-catalog-album-about-empty").await;
    let catalog = catalog_on(
        Upstream::new(
            providers,
            Arc::new(test_settings(musicbrainz::MB_API_BASE)),
            crate::common::listening_store(&rig.platform),
        ),
        &dir,
    );

    let bare = catalog.album_about(LIVE).await.expect("bare album about");
    assert_eq!(bare.summary, None);
    assert_eq!(bare.source_url, None);
    assert!(bare.tags.is_empty());

    let missing_wiki = catalog
        .album_about(DUMMY_GROUP)
        .await
        .expect("missing wiki about");
    assert_eq!(missing_wiki.summary, None);
    assert_eq!(
        missing_wiki.source_url, None,
        "source_url must be None when summary is None"
    );
}

/// Artist `TopAlbums` with NO ListenBrainz token and NO Last.fm key:
/// - ranks normal artists via anonymous `POST /1/popularity/release-group`,
/// - ranks prolific artists (>100 release groups) from page 0 without caching
///   the partial page permanently,
/// - falls back to unfiltered release groups for compilation/soundtrack-only
///   artists whose discography `gate::may_offer` empties.
#[tokio::test]
async fn keyless_top_albums_ranks_via_anonymous_popularity_with_prolific_and_compilation_fallbacks()
{
    use droppedneedle_kernel::runtime_config::sections::ListenSource;
    use droppedneedle_providers::executor::Method as ProviderMethod;
    use droppedneedle_providers::test_support::{Scripted, ScriptedWire};
    use droppedneedle_providers::{ProviderEndpoints, RequestPriority, listenbrainz, musicbrainz};

    let normal_artist = ARTIST;
    let prolific_artist = "11111111-2222-4333-8444-555555555555";
    let comp_artist = "66666666-7777-4888-8999-aaaaaaaaaaaa";
    let rg_a = "aaaaaaaa-0000-4000-8000-000000000001";
    let rg_b = "aaaaaaaa-0000-4000-8000-000000000002";
    let rg_p1 = "bbbbbbbb-0000-4000-8000-000000000001";
    let rg_p2 = "bbbbbbbb-0000-4000-8000-000000000002";
    let rg_c1 = "cccccccc-0000-4000-8000-000000000001";
    let rg_c2 = "cccccccc-0000-4000-8000-000000000002";

    let mb_url = musicbrainz::MB_API_BASE.to_owned();
    let lb_pop_url = format!(
        "{}/1/popularity/release-group",
        listenbrainz::DEFAULT_BASE_URL
    );

    // 1. Normal keyless artist: ranked by anonymous popularity counts.
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{mb_url}/release-group"),
        200,
        &[],
        json!({
            "release-group-count": 2,
            "release-groups": [
                {
                    "id": rg_a,
                    "title": "Less Popular",
                    "primary-type": "Album",
                    "secondary-types": [],
                    "first-release-date": "2020-01-01",
                    "artist-credit": [{"name": "Radiohead", "artist": {"id": normal_artist, "name": "Radiohead"}}]
                },
                {
                    "id": rg_b,
                    "title": "Most Popular",
                    "primary-type": "Album",
                    "secondary-types": [],
                    "first-release-date": "1997-05-21",
                    "artist-credit": [{"name": "Radiohead", "artist": {"id": normal_artist, "name": "Radiohead"}}]
                }
            ]
        })
        .to_string(),
    );
    wire.on(
        ProviderMethod::Post,
        &lb_pop_url,
        Scripted::Answer {
            status: 200,
            headers: Vec::new(),
            body: json!([
                {"release_group_mbid": rg_a, "total_listen_count": 100, "total_user_count": 20},
                {"release_group_mbid": rg_b, "total_listen_count": 9000, "total_user_count": 500}
            ])
            .to_string()
            .into_bytes(),
        },
    );
    let dir = crate::common::ScratchDir::new("reads-catalog-keyless-albums-normal");
    crate::common::migrated_db(&dir.join("app.db"));
    let rig = AuthRig::new("reads-catalog-keyless-albums-normal").await;
    let catalog = catalog_on(
        Upstream::new(
            Arc::new(Providers::unpaced_at(
                wire.clone(),
                ProviderEndpoints {
                    musicbrainz: mb_url.clone(),
                    listenbrainz: listenbrainz::DEFAULT_BASE_URL.to_owned(),
                    ..ProviderEndpoints::closed()
                },
            )),
            Arc::new(test_settings(mb_url.clone())),
            crate::common::listening_store(&rig.platform),
        ),
        &dir,
    );

    let normal = catalog
        .top_albums(
            &crate::common::whole_view("unlinked-user"),
            normal_artist,
            5,
            Some(ListenSource::Listenbrainz),
            RequestPriority::UserInitiated,
        )
        .await
        .expect("normal keyless top albums");
    assert_eq!(normal.source, ListenSource::Listenbrainz);
    assert!(normal.needs_account.is_empty(), "{normal:?}");
    let normal_titles: Vec<&str> = normal.albums.iter().map(|a| a.title.as_str()).collect();
    assert_eq!(normal_titles, ["Most Popular", "Less Popular"]);
    assert!(
        wire.sent()
            .iter()
            .filter(|s| s.url.as_str().contains("popularity/release-group"))
            .all(|s| s
                .headers
                .iter()
                .all(|(k, _)| !k.eq_ignore_ascii_case("authorization"))),
        "keyless top albums must send no Authorization header"
    );

    // 2. Prolific artist (>100 release groups): returns ranked page-0 albums and
    // does NOT cache the partial page permanently under the section cache key.
    let wire_p = Arc::new(ScriptedWire::new());
    wire_p.answer(
        &format!("{mb_url}/release-group"),
        200,
        &[],
        json!({
            "release-group-count": 150,
            "release-groups": [
                {
                    "id": rg_p1,
                    "title": "Page Zero Older",
                    "primary-type": "Album",
                    "secondary-types": [],
                    "first-release-date": "1970-01-01",
                    "artist-credit": [{"name": "Prolific", "artist": {"id": prolific_artist, "name": "Prolific"}}]
                },
                {
                    "id": rg_p2,
                    "title": "Page Zero Hit",
                    "primary-type": "Album",
                    "secondary-types": [],
                    "first-release-date": "1975-01-01",
                    "artist-credit": [{"name": "Prolific", "artist": {"id": prolific_artist, "name": "Prolific"}}]
                }
            ]
        })
        .to_string(),
    );
    wire_p.on(
        ProviderMethod::Post,
        &lb_pop_url,
        Scripted::Answer {
            status: 200,
            headers: Vec::new(),
            body: json!([
                {"release_group_mbid": rg_p1, "total_listen_count": 50, "total_user_count": 10},
                {"release_group_mbid": rg_p2, "total_listen_count": 5000, "total_user_count": 300}
            ])
            .to_string()
            .into_bytes(),
        },
    );
    let providers_p = Arc::new(Providers::unpaced_at(
        wire_p.clone(),
        ProviderEndpoints {
            musicbrainz: mb_url.clone(),
            listenbrainz: listenbrainz::DEFAULT_BASE_URL.to_owned(),
            ..ProviderEndpoints::closed()
        },
    ));
    let dir_p = crate::common::ScratchDir::new("reads-catalog-keyless-albums-prolific");
    crate::common::migrated_db(&dir_p.join("app.db"));
    let rig_p = AuthRig::new("reads-catalog-keyless-albums-prolific").await;
    let upstream_p = Upstream::new(
        providers_p.clone(),
        Arc::new(test_settings(mb_url.clone())),
        crate::common::listening_store(&rig_p.platform),
    );
    let (_, mb_ns) = upstream_p.musicbrainz(RequestPriority::UserInitiated);
    let catalog_p = catalog_on(upstream_p, &dir_p);

    let prolific = catalog_p
        .top_albums(
            &crate::common::whole_view("unlinked-user"),
            prolific_artist,
            5,
            Some(ListenSource::Listenbrainz),
            RequestPriority::UserInitiated,
        )
        .await
        .expect("prolific keyless top albums");
    assert!(prolific.needs_account.is_empty());
    let prolific_titles: Vec<&str> = prolific.albums.iter().map(|a| a.title.as_str()).collect();
    assert_eq!(prolific_titles, ["Page Zero Hit", "Page Zero Older"]);
    // Partial page-0 result must NOT be stored under either the linked or
    // keyless section cache key.
    let linked_key = droppedneedle_providers::CacheKey::new(
        droppedneedle_providers::Source::ListenBrainz,
        &["top_album_refs", prolific_artist],
    );
    let keyless_key = droppedneedle_providers::CacheKey::new(
        droppedneedle_providers::Source::ListenBrainz,
        &[&mb_ns, "keyless_top_album_refs", prolific_artist],
    );
    assert!(
        !providers_p.cache.fresh(&linked_key).await,
        "prolific page-0 fallback must never write the linked section key"
    );
    assert!(
        !providers_p.cache.fresh(&keyless_key).await,
        "prolific page-0 fallback must return Partial and never cache permanently"
    );

    // 3. Compilation/soundtrack-only artist: gate::may_offer filters all out, so
    // keyless fallback ranks unfiltered release groups instead of returning empty.
    let wire_c = Arc::new(ScriptedWire::new());
    wire_c.answer(
        &format!("{mb_url}/release-group"),
        200,
        &[],
        json!({
            "release-group-count": 2,
            "release-groups": [
                {
                    "id": rg_c1,
                    "title": "Film Score Vol 1",
                    "primary-type": "Album",
                    "secondary-types": ["Soundtrack"],
                    "first-release-date": "2018-01-01",
                    "artist-credit": [{"name": "Composer", "artist": {"id": comp_artist, "name": "Composer"}}]
                },
                {
                    "id": rg_c2,
                    "title": "Greatest Hits Live",
                    "primary-type": "Album",
                    "secondary-types": ["Compilation", "Live"],
                    "first-release-date": "2015-01-01",
                    "artist-credit": [{"name": "Composer", "artist": {"id": comp_artist, "name": "Composer"}}]
                }
            ]
        })
        .to_string(),
    );
    wire_c.on(
        ProviderMethod::Post,
        &lb_pop_url,
        Scripted::Answer {
            status: 200,
            headers: Vec::new(),
            body: json!([
                {"release_group_mbid": rg_c1, "total_listen_count": 300, "total_user_count": 40},
                {"release_group_mbid": rg_c2, "total_listen_count": 1200, "total_user_count": 200}
            ])
            .to_string()
            .into_bytes(),
        },
    );
    let dir_c = crate::common::ScratchDir::new("reads-catalog-keyless-albums-comp");
    crate::common::migrated_db(&dir_c.join("app.db"));
    let rig_c = AuthRig::new("reads-catalog-keyless-albums-comp").await;
    let catalog_c = catalog_on(
        Upstream::new(
            Arc::new(Providers::unpaced_at(
                wire_c.clone(),
                ProviderEndpoints {
                    musicbrainz: mb_url.clone(),
                    listenbrainz: listenbrainz::DEFAULT_BASE_URL.to_owned(),
                    ..ProviderEndpoints::closed()
                },
            )),
            Arc::new(test_settings(mb_url)),
            crate::common::listening_store(&rig_c.platform),
        ),
        &dir_c,
    );

    let comp = catalog_c
        .top_albums(
            &crate::common::whole_view("unlinked-user"),
            comp_artist,
            5,
            Some(ListenSource::Listenbrainz),
            RequestPriority::UserInitiated,
        )
        .await
        .expect("compilation-only keyless top albums");
    assert!(comp.needs_account.is_empty());
    let comp_titles: Vec<&str> = comp.albums.iter().map(|a| a.title.as_str()).collect();
    assert_eq!(comp_titles, ["Greatest Hits Live", "Film Score Vol 1"]);
}

/// Artist `TopSongs` with NO ListenBrainz token and NO Last.fm key:
/// - prefers the exact Apple Music artist ID from MusicBrainz links (0 Wikidata calls)
///   -> `GET /lookup?id={id}&entity=song`,
/// - otherwise resolves Wikidata `P2850` -> `GET /lookup?id={id}&entity=song`,
///   reusing the cached Wikidata entry across counts,
/// - falls back to strict exact-name iTunes search when no Apple Music ID exists
///   (filtering out substring artists like `"Slowdive"` for `"Low"`),
/// - reports `needs_account` only when iTunes also returns 0 tracks.
#[tokio::test]
async fn keyless_top_songs_uses_apple_music_id_and_falls_back_to_strict_search() {
    use droppedneedle_kernel::runtime_config::sections::ListenSource;
    use droppedneedle_providers::test_support::ScriptedWire;
    use droppedneedle_providers::{
        ProviderEndpoints, RequestPriority, itunes, listenbrainz, musicbrainz, wikidata,
    };

    let wd_artist = "11111111-2222-4333-8444-555555555555";
    let low_artist = "22222222-3333-4444-8555-666666666666";
    let empty_artist = "77777777-8888-4999-8aaa-bbbbbbbbbbbb";
    let wire = Arc::new(ScriptedWire::new());
    let itunes_lookup = "https://itunes.apple.com/lookup";

    // 1. Radiohead: MusicBrainz artist carries an Apple Music link (id 657515)
    // directly, so 0 Wikidata calls are made.
    wire.answer(
        &format!("{}/artist/{ARTIST}", musicbrainz::MB_API_BASE),
        200,
        &[],
        json!({
            "id": ARTIST,
            "name": "Radiohead",
            "relations": [
                {"type": "streaming music", "type-id": "rel-am", "url": {"resource": "https://music.apple.com/us/artist/radiohead/657515"}},
                {"type": "wikidata", "type-id": "rel-wd", "url": {"resource": "https://www.wikidata.org/wiki/Q44190"}}
            ]
        })
        .to_string(),
    );
    wire.answer(
        itunes_lookup,
        200,
        &[],
        recorded("itunes", "lookup_artist_radiohead.json"),
    );

    // 2. Wikidata-only artist: no Apple Music link in MusicBrainz -> P2850 = "112018".
    wire.answer(
        &format!("{}/artist/{wd_artist}", musicbrainz::MB_API_BASE),
        200,
        &[],
        json!({
            "id": wd_artist,
            "name": "Nirvana",
            "relations": [
                {"type": "wikidata", "type-id": "rel-wd", "url": {"resource": "https://www.wikidata.org/wiki/Q11649"}}
            ]
        })
        .to_string(),
    );
    wire.answer(
        &format!("{}/w/api.php", wikidata::WIKIDATA_BASE),
        200,
        &[],
        json!({
            "entities": {
                "Q11649": {
                    "id": "Q11649",
                    "claims": {
                        "P2850": [{
                            "mainsnak": {
                                "datavalue": { "type": "string", "value": "112018" }
                            }
                        }]
                    }
                }
            }
        })
        .to_string(),
    );
    wire.answer(
        itunes_lookup,
        200,
        &[],
        json!({
            "resultCount": 2,
            "results": [
                {"wrapperType": "artist", "artistId": 112_018, "artistName": "Nirvana"},
                {
                    "wrapperType": "track",
                    "trackId": 1_440_783_625,
                    "trackName": "Smells Like Teen Spirit",
                    "artistName": "Nirvana",
                    "collectionName": "Nevermind",
                    "trackTimeMillis": 301_920
                }
            ]
        })
        .to_string(),
    );
    wire.answer(
        itunes_lookup,
        200,
        &[],
        json!({
            "resultCount": 2,
            "results": [
                {"wrapperType": "artist", "artistId": 112_018, "artistName": "Nirvana"},
                {
                    "wrapperType": "track",
                    "trackId": 1_440_783_625,
                    "trackName": "Smells Like Teen Spirit",
                    "artistName": "Nirvana",
                    "collectionName": "Nevermind",
                    "trackTimeMillis": 301_920
                }
            ]
        })
        .to_string(),
    );

    // 3. "Low": no Apple Music or Wikidata link -> falls back to strict iTunes search,
    // filtering out "Slowdive" and keeping "Low".
    wire.answer(
        &format!("{}/artist/{low_artist}", musicbrainz::MB_API_BASE),
        200,
        &[],
        json!({
            "id": low_artist,
            "name": "Low",
            "relations": []
        })
        .to_string(),
    );
    wire.answer(
        itunes::SEARCH_URL,
        200,
        &[],
        json!({
            "resultCount": 2,
            "results": [
                {
                    "wrapperType": "track",
                    "trackId": 10,
                    "trackName": "Alison",
                    "trackTimeMillis": 231_000,
                    "artistName": "Slowdive",
                    "collectionName": "Souvlaki"
                },
                {
                    "wrapperType": "track",
                    "trackId": 11,
                    "trackName": "Lullaby",
                    "trackTimeMillis": 586_000,
                    "artistName": "Low",
                    "collectionName": "I Could Live in Hope"
                }
            ]
        })
        .to_string(),
    );

    // 4. Unknown to iTunes: returns empty -> needs_account includes Listenbrainz.
    wire.answer(
        &format!("{}/artist/{empty_artist}", musicbrainz::MB_API_BASE),
        200,
        &[],
        json!({
            "id": empty_artist,
            "name": "Obscure Local Duo",
            "relations": []
        })
        .to_string(),
    );
    wire.answer(
        itunes::SEARCH_URL,
        200,
        &[],
        json!({"resultCount": 0, "results": []}).to_string(),
    );

    let dir = crate::common::ScratchDir::new("reads-catalog-keyless-songs");
    crate::common::migrated_db(&dir.join("app.db"));
    let rig = AuthRig::new("reads-catalog-keyless-songs").await;
    let catalog = catalog_on(
        Upstream::new(
            Arc::new(Providers::unpaced_at(
                wire.clone(),
                ProviderEndpoints {
                    musicbrainz: musicbrainz::MB_API_BASE.to_owned(),
                    listenbrainz: listenbrainz::DEFAULT_BASE_URL.to_owned(),
                    wikidata: wikidata::WIKIDATA_BASE.to_owned(),
                    itunes: itunes::SEARCH_URL.to_owned(),
                    ..ProviderEndpoints::closed()
                },
            )),
            Arc::new(test_settings(musicbrainz::MB_API_BASE)),
            crate::common::listening_store(&rig.platform),
        ),
        &dir,
    );

    // Case 1: Apple Music link straight from MusicBrainz -> 0 Wikidata calls.
    let by_mb_link = catalog
        .top_songs(
            "unlinked-user",
            ARTIST,
            3,
            Some(ListenSource::Listenbrainz),
            RequestPriority::UserInitiated,
        )
        .await
        .expect("keyless top songs by mb link");
    assert!(by_mb_link.needs_account.is_empty(), "{by_mb_link:?}");
    let titles: Vec<&str> = by_mb_link.songs.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(titles, ["Creep", "Karma Police", "High and Dry"]);
    assert_eq!(
        by_mb_link.songs[0].release_name.as_deref(),
        Some("Pablo Honey")
    );
    assert!(by_mb_link.songs.iter().all(|s| s.listen_count.is_none()));
    assert_eq!(
        wire.sent()
            .iter()
            .filter(|s| s.url.as_str().starts_with(wikidata::WIKIDATA_BASE))
            .count(),
        0,
        "MusicBrainz Apple Music link must avoid Wikidata"
    );
    assert!(
        wire.sent()
            .iter()
            .any(|s| s.url.path() == "/lookup" && s.query("id").as_deref() == Some("657515"))
    );

    // Case 2: Wikidata P2850 fallback and caching across counts.
    let by_wd = catalog
        .top_songs(
            "unlinked-user",
            wd_artist,
            3,
            Some(ListenSource::Listenbrainz),
            RequestPriority::UserInitiated,
        )
        .await
        .expect("keyless top songs by wikidata P2850");
    assert!(by_wd.needs_account.is_empty(), "{by_wd:?}");
    assert_eq!(by_wd.songs[0].title, "Smells Like Teen Spirit");
    assert_eq!(by_wd.songs[0].release_name.as_deref(), Some("Nevermind"));
    let _by_wd_2 = catalog
        .top_songs(
            "unlinked-user",
            wd_artist,
            2,
            Some(ListenSource::Listenbrainz),
            RequestPriority::UserInitiated,
        )
        .await
        .expect("second count");
    let wikidata_hits = wire
        .sent()
        .iter()
        .filter(|s| s.url.as_str().starts_with(wikidata::WIKIDATA_BASE))
        .count();
    assert_eq!(
        wikidata_hits, 1,
        "Wikidata P2850 lookup must be cached across counts"
    );

    // Case 3: no ID -> strict search filters out "Slowdive".
    let strict = catalog
        .top_songs(
            "unlinked-user",
            low_artist,
            5,
            Some(ListenSource::Listenbrainz),
            RequestPriority::UserInitiated,
        )
        .await
        .expect("keyless top songs strict fallback");
    assert!(strict.needs_account.is_empty(), "{strict:?}");
    assert_eq!(strict.songs.len(), 1);
    assert_eq!(strict.songs[0].title, "Lullaby");
    assert_eq!(strict.songs[0].artist_name, "Low");
    assert_eq!(
        strict.songs[0].release_name.as_deref(),
        Some("I Could Live in Hope")
    );
    assert_eq!(strict.songs[0].listen_count, None);

    // Case 4: iTunes also empty -> needs_account marks Listenbrainz.
    let empty = catalog
        .top_songs(
            "unlinked-user",
            empty_artist,
            5,
            Some(ListenSource::Listenbrainz),
            RequestPriority::UserInitiated,
        )
        .await
        .expect("keyless top songs empty");
    assert!(empty.songs.is_empty());
    assert_eq!(empty.needs_account, vec![ListenSource::Listenbrainz]);
}

/// Keyless `TopAlbums` background precache must never poison the cache:
/// - uncounted `KeptFacts` rows under `BackgroundSync` are held (not cached for
///   14 days as date-ordered), so a user visit still ranks by popularity;
/// - compilation-only `Kept::Nothing` under `BackgroundSync` is held (not
///   cached as `Missing` for 24h), so a user visit still runs the unfiltered
///   compilation fallback.
#[tokio::test]
async fn keyless_top_albums_background_precache_does_not_poison_user_visits() {
    use droppedneedle_catalog::discover::listening::shared;
    use droppedneedle_kernel::runtime_config::sections::ListenSource;
    use droppedneedle_providers::executor::Method as ProviderMethod;
    use droppedneedle_providers::test_support::{Scripted, ScriptedWire};
    use droppedneedle_providers::{ProviderEndpoints, RequestPriority, listenbrainz, musicbrainz};

    let uncounted_artist = "33333333-4444-4555-8666-777777777777";
    let comp_artist = "88888888-9999-4aaa-8bbb-cccccccccccc";
    let rg_newer = "dddddddd-0000-4000-8000-000000000001";
    let rg_popular = "dddddddd-0000-4000-8000-000000000002";
    let rg_soundtrack = "eeeeeeee-0000-4000-8000-000000000001";
    let mb_url = musicbrainz::MB_API_BASE.to_owned();
    let lb_pop_url = format!(
        "{}/1/popularity/release-group",
        listenbrainz::DEFAULT_BASE_URL
    );

    let wire = Arc::new(ScriptedWire::new());
    // First release-group browse (uncounted_artist): two studio albums.
    wire.answer(
        &format!("{mb_url}/release-group"),
        200,
        &[],
        json!({
            "release-group-count": 2,
            "release-groups": [
                {
                    "id": rg_newer,
                    "title": "Newer Unpopular",
                    "primary-type": "Album",
                    "secondary-types": [],
                    "first-release-date": "2024-01-01",
                    "artist-credit": [{"name": "Artist", "artist": {"id": uncounted_artist, "name": "Artist"}}]
                },
                {
                    "id": rg_popular,
                    "title": "Older Hit",
                    "primary-type": "Album",
                    "secondary-types": [],
                    "first-release-date": "1995-01-01",
                    "artist-credit": [{"name": "Artist", "artist": {"id": uncounted_artist, "name": "Artist"}}]
                }
            ]
        })
        .to_string(),
    );
    // Second release-group browse (comp_artist): soundtrack only.
    wire.answer(
        &format!("{mb_url}/release-group"),
        200,
        &[],
        json!({
            "release-group-count": 1,
            "release-groups": [
                {
                    "id": rg_soundtrack,
                    "title": "Original Soundtrack",
                    "primary-type": "Album",
                    "secondary-types": ["Soundtrack"],
                    "first-release-date": "2019-01-01",
                    "artist-credit": [{"name": "Composer", "artist": {"id": comp_artist, "name": "Composer"}}]
                }
            ]
        })
        .to_string(),
    );
    // First LB popularity POST returns 400 (non-retried error) so KeptFacts
    // keeps the album list WITHOUT counts; subsequent POSTs return 200 with
    // popularity counts.
    wire.on(
        ProviderMethod::Post,
        &lb_pop_url,
        Scripted::Answer {
            status: 400,
            headers: Vec::new(),
            body: b"{}".to_vec(),
        },
    );
    wire.on(
        ProviderMethod::Post,
        &lb_pop_url,
        Scripted::Answer {
            status: 200,
            headers: Vec::new(),
            body: json!([
                {"release_group_mbid": rg_newer, "total_listen_count": 50, "total_user_count": 10},
                {"release_group_mbid": rg_popular, "total_listen_count": 8000, "total_user_count": 600},
                {"release_group_mbid": rg_soundtrack, "total_listen_count": 4000, "total_user_count": 300}
            ])
            .to_string()
            .into_bytes(),
        },
    );

    let providers = Arc::new(Providers::unpaced_at(
        wire.clone(),
        ProviderEndpoints {
            musicbrainz: mb_url.clone(),
            listenbrainz: listenbrainz::DEFAULT_BASE_URL.to_owned(),
            ..ProviderEndpoints::closed()
        },
    ));
    let rig = AuthRig::new("reads-catalog-keyless-bg-no-poison").await;
    let catalog = Catalog::new(
        Upstream::new(
            providers.clone(),
            Arc::new(test_settings(mb_url)),
            crate::common::listening_store(&rig.platform),
        ),
        LocalCatalog::new(rig.platform.db.clone()),
        crate::common::bundles::quiet_page_sources(&rig.platform.db, rig.platform.clock.clone()),
    );

    // Case A: populate KeptFacts album list while popularity counts fail once,
    // leaving FactKind::Albums Kept::Found and FactKind::AlbumCounts missing.
    let seeded = shared::artist_albums(
        &catalog,
        &providers.listenbrainz,
        uncounted_artist,
        5,
        RequestPriority::UserInitiated,
    )
    .await
    .expect("seed uncounted album list");
    assert_eq!(seeded.expect("list").len(), 2);

    let bg = catalog
        .top_albums(
            &crate::common::whole_view("unlinked-user"),
            uncounted_artist,
            5,
            Some(ListenSource::Listenbrainz),
            RequestPriority::BackgroundSync,
        )
        .await
        .expect("bg uncounted top albums");
    let bg_titles: Vec<&str> = bg.albums.iter().map(|a| a.title.as_str()).collect();
    assert_eq!(bg_titles, ["Newer Unpopular", "Older Hit"]);

    let user = catalog
        .top_albums(
            &crate::common::whole_view("unlinked-user"),
            uncounted_artist,
            5,
            Some(ListenSource::Listenbrainz),
            RequestPriority::UserInitiated,
        )
        .await
        .expect("user ranked top albums");
    let user_titles: Vec<&str> = user.albums.iter().map(|a| a.title.as_str()).collect();
    assert_eq!(
        user_titles,
        ["Older Hit", "Newer Unpopular"],
        "background uncounted read must not poison cache for user visits"
    );

    // Case B: populate KeptFacts for compilation-only artist (gate::may_offer
    // empties it -> Kept::Nothing).
    let seeded_comp = shared::artist_albums(
        &catalog,
        &providers.listenbrainz,
        comp_artist,
        5,
        RequestPriority::UserInitiated,
    )
    .await
    .expect("seed compilation-only album list");
    assert!(seeded_comp.expect("empty list").is_empty());

    let bg_comp = catalog
        .top_albums(
            &crate::common::whole_view("unlinked-user"),
            comp_artist,
            5,
            Some(ListenSource::Listenbrainz),
            RequestPriority::BackgroundSync,
        )
        .await
        .expect("bg compilation top albums");
    assert!(bg_comp.albums.is_empty());

    let user_comp = catalog
        .top_albums(
            &crate::common::whole_view("unlinked-user"),
            comp_artist,
            5,
            Some(ListenSource::Listenbrainz),
            RequestPriority::UserInitiated,
        )
        .await
        .expect("user compilation fallback top albums");
    let comp_titles: Vec<&str> = user_comp.albums.iter().map(|a| a.title.as_str()).collect();
    assert_eq!(
        comp_titles,
        ["Original Soundtrack"],
        "background empty read must not negative-cache compilation-only artist"
    );
}

/// `album_about` validates Wikipedia hosts strictly:
/// - untrusted host (`https://evil.example/wiki/...`) is never queried or
///   returned as `source_url`;
/// - `http://en.wikipedia.org/wiki/...` is upgraded to canonical `https://`;
/// - non-English `https://fr.wikipedia.org/wiki/...` with a `wikidata_id`
///   falls back to resolving the English Wikipedia sitelink from Wikidata.
#[tokio::test]
async fn album_about_validates_wikipedia_host_upgrades_http_and_falls_back_from_non_english() {
    use droppedneedle_providers::test_support::ScriptedWire;
    use droppedneedle_providers::{ProviderEndpoints, listenbrainz, musicbrainz, wikidata};

    let rg_evil = "f1111111-1111-4111-8111-111111111111";
    let rg_http = "f2222222-2222-4222-8222-222222222222";
    let rg_french = "f3333333-3333-4333-8333-333333333333";

    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{}/release-group/{rg_evil}", musicbrainz::MB_API_BASE),
        200,
        &[],
        json!({
            "id": rg_evil,
            "title": "Evil Link",
            "primary-type": "Album",
            "artist-credit": [{"name": "Radiohead", "joinphrase": "", "artist": {"id": ARTIST, "name": "Radiohead"}}],
            "releases": [],
            "tags": [],
            "relations": [
                {"type": "wikipedia", "type-id": "rel-wp", "url": {"resource": "https://evil.example/wiki/OK_Computer"}}
            ]
        })
        .to_string(),
    );
    wire.answer(
        &format!("{}/release-group/{rg_http}", musicbrainz::MB_API_BASE),
        200,
        &[],
        json!({
            "id": rg_http,
            "title": "Kid A",
            "primary-type": "Album",
            "artist-credit": [{"name": "Radiohead", "joinphrase": "", "artist": {"id": ARTIST, "name": "Radiohead"}}],
            "releases": [],
            "tags": [],
            "relations": [
                {"type": "wikipedia", "type-id": "rel-wp", "url": {"resource": "http://en.wikipedia.org/wiki/Kid_A"}}
            ]
        })
        .to_string(),
    );
    wire.answer(
        &format!("{}/release-group/{rg_french}", musicbrainz::MB_API_BASE),
        200,
        &[],
        json!({
            "id": rg_french,
            "title": "OK Computer",
            "primary-type": "Album",
            "artist-credit": [{"name": "Radiohead", "joinphrase": "", "artist": {"id": ARTIST, "name": "Radiohead"}}],
            "releases": [],
            "tags": [],
            "relations": [
                {"type": "wikipedia", "type-id": "rel-wp", "url": {"resource": "https://fr.wikipedia.org/wiki/OK_Computer"}},
                {"type": "wikidata", "type-id": "rel-wd", "url": {"resource": "https://www.wikidata.org/wiki/Q207807"}}
            ]
        })
        .to_string(),
    );
    wire.answer(
        &format!("{}/w/api.php", wikidata::WIKIDATA_BASE),
        200,
        &[],
        json!({
            "entities": {
                "Q207807": {
                    "id": "Q207807",
                    "sitelinks": {
                        "enwiki": { "title": "OK Computer" }
                    },
                    "claims": {}
                }
            }
        })
        .to_string(),
    );
    wire.answer(
        "https://en.wikipedia.org/w/api.php",
        200,
        &[],
        json!({
            "query": {
                "pages": {
                    "456": {
                        "pageid": 456,
                        "title": "Kid A",
                        "extract": "Kid A summary."
                    }
                }
            }
        })
        .to_string(),
    );
    wire.answer(
        "https://en.wikipedia.org/w/api.php",
        200,
        &[],
        json!({
            "query": {
                "pages": {
                    "123": {
                        "pageid": 123,
                        "title": "OK Computer",
                        "extract": "OK Computer summary."
                    }
                }
            }
        })
        .to_string(),
    );
    wire.answer(
        &format!(
            "{}/1/metadata/release_group/",
            listenbrainz::DEFAULT_BASE_URL
        ),
        200,
        &[],
        "{}",
    );

    let dir = crate::common::ScratchDir::new("reads-catalog-album-about-host");
    crate::common::migrated_db(&dir.join("app.db"));
    let rig = AuthRig::new("reads-catalog-album-about-host").await;
    let catalog = catalog_on(
        Upstream::new(
            Arc::new(Providers::unpaced_at(
                wire.clone(),
                ProviderEndpoints {
                    musicbrainz: musicbrainz::MB_API_BASE.to_owned(),
                    listenbrainz: listenbrainz::DEFAULT_BASE_URL.to_owned(),
                    wikidata: wikidata::WIKIDATA_BASE.to_owned(),
                    wikipedia: wikidata::WIKIPEDIA_PATTERN.to_owned(),
                    ..ProviderEndpoints::closed()
                },
            )),
            Arc::new(test_settings(musicbrainz::MB_API_BASE)),
            crate::common::listening_store(&rig.platform),
        ),
        &dir,
    );

    // 1. Untrusted host rejected cleanly without querying Wikipedia.
    let evil = catalog.album_about(rg_evil).await.expect("evil host");
    assert_eq!(evil.summary, None);
    assert_eq!(evil.source_url, None);
    assert_eq!(
        wire.sent()
            .iter()
            .filter(|s| s.url.as_str().contains("wikipedia.org"))
            .count(),
        0,
        "untrusted host must never trigger Wikipedia extract fetch"
    );

    // 2. http://en.wikipedia.org upgraded to canonical https://en.wikipedia.org.
    let http_album = catalog.album_about(rg_http).await.expect("http wiki");
    assert_eq!(http_album.summary.as_deref(), Some("Kid A summary."));
    assert_eq!(
        http_album.source_url.as_deref(),
        Some("https://en.wikipedia.org/wiki/Kid_A")
    );

    // 3. Non-English fr.wikipedia.org falls back to Wikidata enwiki sitelink.
    let french = catalog.album_about(rg_french).await.expect("french wiki");
    assert_eq!(french.summary.as_deref(), Some("OK Computer summary."));
    assert_eq!(
        french.source_url.as_deref(),
        Some("https://en.wikipedia.org/wiki/OK_Computer")
    );
}

/// Now, by the system clock the cache under test runs on.
fn unix_now() -> u64 {
    use droppedneedle_kernel::clock::Clock as _;
    u64::try_from(droppedneedle_kernel::clock::SystemClock.now_unix()).unwrap_or(0)
}

/// A co-album-artist linked to a MusicBrainz ID owns the joint album in the
/// MusicBrainz artist page's local fallback (`LOCAL_ARTIST_ALBUMS`), sees its
/// tracks marked `own_album = true` (`ARTIST_SONGS`), and is not flagged as
/// appearing on someone else's album (`ARTIST_APPEARS = false`).
#[tokio::test]
async fn co_album_artist_owns_joint_album_on_catalog_artist_page() {
    const CO_MBID: &str = "c0c0c0c0-1111-4000-8000-000000000001";
    const LEGACY_MBID: &str = "c0c0c0c0-1111-4000-8000-000000000002";
    const LEGACY_RG: &str = "c0c0c0c0-2222-4000-8000-000000000003";

    let fixtures = Fixtures::start().await;
    let extra = [
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
         VALUES ('artist-co', 'Co Composer', 'co composer', 'person', 0, 0), \
                ('artist-legacy', 'Legacy Leader', 'legacy leader', 'person', 0, 0)"
            .to_owned(),
        format!(
            "INSERT INTO local_artist_external_identities \
             (local_artist_id, provider, provider_artist_id, decision_source, selected_at) VALUES \
             ('artist-co', 'musicbrainz', '{CO_MBID}', 'manual', 0), \
             ('artist-legacy', 'musicbrainz', '{LEGACY_MBID}', 'manual', 0)"
        ),
        // Position-1 co-album-artist on album-okc, also credited on track-airbag.
        "INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) \
         VALUES ('album-okc', 1, 'artist-co', 'main')"
            .to_owned(),
        "INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
         VALUES ('track-airbag', 1, 'artist-co', 'main')"
            .to_owned(),
        // Legacy album with album_artist_id set and NO local_album_artists row.
        "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_name, album_artist_name_folded, album_artist_id, year, \
         grouping_source, created_at, updated_at) VALUES \
         ('album-legacy', 'root-1', 'g-legacy', 'Legacy Solo', 'legacy solo', 'Legacy Leader', \
          'legacy leader', 'artist-legacy', 2000, 'manual', 0, 0)"
            .to_owned(),
        format!(
            "INSERT INTO local_album_external_identities \
             (local_album_id, provider, release_group_mbid, decision_source, selected_at) \
             VALUES ('album-legacy', 'musicbrainz', '{LEGACY_RG}', 'manual', 0)"
        ),
        "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
         path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
         artist_name, artist_name_folded, album_title, album_title_folded, disc_number, \
         track_number, duration_seconds, file_format, ingest_source, imported_at, \
         membership_source) VALUES \
         ('track-legacy', 'album-legacy', 'root-1', '/music/legacy.flac', 'legacy.flac', \
          'hash-legacy', 1000, 0, 'stat-legacy', 'Legacy Song', 'legacy song', 'Legacy Leader', \
          'legacy leader', 'Legacy Solo', 'legacy solo', 1, 1, 200.0, 'flac', 'scan', 0, 'manual')"
            .to_owned(),
        "INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
         VALUES ('track-legacy', 0, 'artist-legacy', 'main')"
            .to_owned(),
    ];

    // 1) Local fallback on MusicBrainz outage lists OK Computer for the co-album-artist.
    let (app, _auth) = app_seeded(&fixtures, "http://127.0.0.1:9/ws/2".to_owned(), &extra).await;
    let artist = get(&app, &format!("/api/v3/artists/{CO_MBID}")).await;
    assert_eq!(artist["source"], "library", "{artist}");
    assert_eq!(artist["name"], "Co Composer", "{artist}");
    assert_eq!(
        titles(&artist["albums"]),
        ["OK Computer"],
        "co-album-artist fallback must list owned joint album"
    );

    let releases = get(&app, &format!("/api/v3/artists/{CO_MBID}/releases")).await;
    assert_eq!(releases["source"], "library", "{releases}");
    assert_eq!(titles(&releases["albums"]), ["OK Computer"]);

    // 2) Directly verify LOCAL_ARTIST_ALBUMS, ARTIST_SONGS (own_album), ARTIST_APPEARS
    // and the owned artists against the same seeded schema.
    let (app_db, _dir) = crate::common::migrated_file("reads-catalog-co-artist");
    seed_library(&app_db);
    for statement in &extra {
        app_db.exec(statement, []);
    }
    let local = LocalCatalog::new(droppedneedle_kernel::db::Db::open_for_tests(&app_db).unwrap());

    let albums = local.artist_albums(CO_MBID).await.expect("artist_albums");
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0].release_group_mbid, OK_COMPUTER);

    let songs = local
        .artist_songs(&LibraryView::everything(), CO_MBID)
        .await
        .expect("artist_songs");
    assert_eq!(songs.len(), 1);
    assert_eq!(songs[0].title, "Airbag");
    assert!(
        songs[0].own_album,
        "track on a joint album owned by co-album-artist must have own_album = true"
    );

    assert!(
        !local.artist_appears(CO_MBID).await.expect("artist_appears"),
        "co-album-artist must not be flagged as appearing on own joint album"
    );
    assert!(
        !local
            .artist_appears(LEGACY_MBID)
            .await
            .expect("legacy artist_appears"),
        "primary album artist on a legacy row without local_album_artists must not count as appearing"
    );
    let owned = local
        .artist_places(
            &crate::common::whole_view(USER),
            &[CO_MBID.to_owned(), LEGACY_MBID.to_owned()],
        )
        .await
        .expect("artist_places");
    assert!(owned.contains_key(CO_MBID));
    assert!(owned.contains_key(LEGACY_MBID));
}

#[tokio::test]
async fn warming_artist_polls_reuse_page_zero_across_walk_and_failure_cooldown() {
    use droppedneedle_kernel::test_support::ManualClock;
    use droppedneedle_providers::executor::{Prepared, Wire, WireAnswer, WireError};
    use droppedneedle_providers::{ProviderEndpoints, Source};
    use std::sync::atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering};
    use tokio::sync::Notify;

    const LARGE_ARTIST: &str = "11111111-2222-4333-8444-555555555555";
    const COOLDOWN_MS: i64 = 30_000;
    const FRESH_MS: i64 = 3 * 24 * 3_600 * 1_000;

    fn page_json(total: usize, offset: usize, count: usize) -> Vec<u8> {
        let groups: Vec<Value> = (offset..offset + count)
            .map(|idx| {
                json!({
                    "id": format!("00000000-0000-4000-8000-{idx:012x}"),
                    "title": format!("Album {idx:03}"),
                    "primary-type": "Album",
                    "secondary-types": [],
                    "first-release-date": "2020-01-01",
                    "artist-credit": [{
                        "name": "Prolific",
                        "joinphrase": "",
                        "artist": {
                            "id": LARGE_ARTIST,
                            "name": "Prolific",
                            "sort-name": "Prolific"
                        }
                    }]
                })
            })
            .collect();
        serde_json::to_vec(&json!({
            "release-group-count": total,
            "release-group-offset": offset,
            "release-groups": groups,
        }))
        .unwrap()
    }

    struct DiscographyWire {
        page0_calls: AtomicUsize,
        page1_calls: AtomicUsize,
        page1_entered: Notify,
        page1_release: Notify,
        hold_page1: AtomicBool,
        page1_status: AtomicU16,
        page0_body: Mutex<Vec<u8>>,
        page1_body: Mutex<Vec<u8>>,
    }

    impl DiscographyWire {
        fn new(page0_body: Vec<u8>, page1_body: Vec<u8>) -> Self {
            Self {
                page0_calls: AtomicUsize::new(0),
                page1_calls: AtomicUsize::new(0),
                page1_entered: Notify::new(),
                page1_release: Notify::new(),
                hold_page1: AtomicBool::new(true),
                page1_status: AtomicU16::new(400),
                page0_body: Mutex::new(page0_body),
                page1_body: Mutex::new(page1_body),
            }
        }

        fn page0_calls(&self) -> usize {
            self.page0_calls.load(Ordering::SeqCst)
        }

        fn page1_calls(&self) -> usize {
            self.page1_calls.load(Ordering::SeqCst)
        }
    }

    impl Wire for DiscographyWire {
        fn send<'a>(
            &'a self,
            prepared: Prepared<'a>,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<WireAnswer, WireError>> + Send + 'a>,
        > {
            Box::pin(async move {
                let offset = prepared
                    .url
                    .query_pairs()
                    .find(|(key, _)| key == "offset")
                    .map(|(_, value)| value.into_owned())
                    .unwrap_or_default();
                let headers = vec![("content-type".to_owned(), "application/json".to_owned())];
                if offset == "0" {
                    self.page0_calls.fetch_add(1, Ordering::SeqCst);
                    return Ok(WireAnswer {
                        status: 200,
                        headers,
                        body: self.page0_body.lock().unwrap().clone(),
                        peer_public: None,
                    });
                }
                self.page1_calls.fetch_add(1, Ordering::SeqCst);
                if self.hold_page1.load(Ordering::SeqCst) {
                    self.page1_entered.notify_one();
                    self.page1_release.notified().await;
                }
                let status = self.page1_status.load(Ordering::SeqCst);
                let body = if status == 200 {
                    self.page1_body.lock().unwrap().clone()
                } else {
                    br#"{"error":"bad request"}"#.to_vec()
                };
                Ok(WireAnswer {
                    status,
                    headers,
                    body,
                    peer_public: None,
                })
            })
        }
    }

    let mb = "http://127.0.0.1:9/ws/2";
    let wire = Arc::new(DiscographyWire::new(
        page_json(105, 0, 100),
        page_json(105, 100, 5),
    ));
    let clock = Arc::new(ManualClock::at(1_790_000_000_000));
    let providers = Arc::new(Providers::unpaced_on(
        wire.clone(),
        clock.clone(),
        ProviderEndpoints::closed(),
    ));
    let dir = crate::common::ScratchDir::new("reads-catalog-warming-page0");
    crate::common::migrated_db(&dir.join("app.db"));
    let rig = AuthRig::new("reads-catalog-warming-page0").await;
    rig.seed_user("ada", Role::User).await;
    let catalog = catalog_on(
        Upstream::new(
            providers.clone(),
            Arc::new(test_settings(mb)),
            crate::common::listening_store(&rig.platform),
        ),
        &dir,
    );
    let view = user_view();
    let mb_rows = || {
        let cache = providers.cache.clone();
        async move {
            cache.forget(&[]).await;
            cache
                .stats()
                .await
                .into_iter()
                .find(|stats| stats.source == Source::MusicBrainz)
                .map_or(0, |stats| stats.rows)
        }
    };

    // 1. Active walk lasting longer than 30 s reuses page 0 in memory without
    //    re-dialing MusicBrainz or persisting a partial row.
    let first = catalog
        .artist_releases(&view, LARGE_ARTIST, 0, 200)
        .await
        .expect("initial warming poll");
    assert!(first.warming);
    assert_eq!(first.source_total_count, None);
    assert_eq!(first.albums.len(), 100);
    assert_eq!(wire.page0_calls(), 1);

    wire.page1_entered.notified().await;
    assert_eq!(wire.page1_calls(), 1);

    clock.advance(45_000);
    for _ in 0..2 {
        let poll = catalog
            .artist_releases(&view, LARGE_ARTIST, 0, 200)
            .await
            .expect("poll during active walk");
        assert!(poll.warming);
        assert_eq!(poll.source_total_count, None);
        assert_eq!(poll.albums.len(), 100);
    }
    assert_eq!(
        wire.page0_calls(),
        1,
        "warming polls must reuse page 0 while the walker is running"
    );
    assert_eq!(wire.page1_calls(), 1);
    assert_eq!(mb_rows().await, 0, "partial page 0 must never be persisted");

    // 2. Walker failure (HTTP 400) enters a 30 s cooldown that keeps serving
    //    page 0 from memory without re-dialing MusicBrainz.
    wire.page1_release.notify_one();
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }

    let during_cooldown = catalog
        .artist_releases(&view, LARGE_ARTIST, 0, 200)
        .await
        .expect("poll right after walker failure");
    assert!(during_cooldown.warming);
    assert_eq!(during_cooldown.albums.len(), 100);
    assert_eq!(wire.page0_calls(), 1);
    assert_eq!(wire.page1_calls(), 1);

    clock.advance(COOLDOWN_MS - 1);
    let late_cooldown = catalog
        .artist_releases(&view, LARGE_ARTIST, 0, 200)
        .await
        .expect("poll just before cooldown expiry");
    assert!(late_cooldown.warming);
    assert_eq!(late_cooldown.albums.len(), 100);
    assert_eq!(
        wire.page0_calls(),
        1,
        "failure cooldown must suppress page 0 refetches for 30 s"
    );
    assert_eq!(wire.page1_calls(), 1);
    assert_eq!(mb_rows().await, 0);

    // 3. After cooldown expiry, retry walks to completion and hands off the
    //    complete discography immediately with zero extra calls.
    wire.page1_status.store(200, Ordering::SeqCst);
    wire.hold_page1.store(true, Ordering::SeqCst);
    clock.advance(1);

    let retry = catalog
        .artist_releases(&view, LARGE_ARTIST, 0, 200)
        .await
        .expect("retry after cooldown expiry");
    assert!(retry.warming);
    assert_eq!(retry.albums.len(), 100);
    assert_eq!(wire.page0_calls(), 2);

    wire.page1_entered.notified().await;
    assert_eq!(wire.page1_calls(), 2);

    wire.page1_release.notify_one();
    let mut done = catalog
        .artist_releases(&view, LARGE_ARTIST, 0, 200)
        .await
        .expect("completion poll");
    for _ in 0..64 {
        if !done.warming {
            break;
        }
        tokio::task::yield_now().await;
        done = catalog
            .artist_releases(&view, LARGE_ARTIST, 0, 200)
            .await
            .expect("completion poll");
    }
    assert!(!done.warming);
    assert_eq!(done.source_total_count, Some(105));
    assert_eq!(done.albums.len(), 105);
    assert_eq!(wire.page0_calls(), 2);
    assert_eq!(wire.page1_calls(), 2);
    assert_eq!(mb_rows().await, 1);

    // 4. Stale complete cache rows stay served over partial page 0 while a
    //    refresh walk runs, and polls during the refresh reuse warming page 0.
    *wire.page0_body.lock().unwrap() = page_json(106, 0, 100);
    *wire.page1_body.lock().unwrap() = page_json(106, 100, 6);
    wire.hold_page1.store(true, Ordering::SeqCst);
    wire.page1_status.store(200, Ordering::SeqCst);
    clock.advance(FRESH_MS + 1);

    let stale = catalog
        .artist_releases(&view, LARGE_ARTIST, 0, 200)
        .await
        .expect("stale refresh start");
    assert!(
        !stale.warming,
        "stale complete row must beat partial page 0"
    );
    assert_eq!(stale.source_total_count, Some(105));
    assert_eq!(stale.albums.len(), 105);
    assert_eq!(wire.page0_calls(), 3);

    wire.page1_entered.notified().await;
    assert_eq!(wire.page1_calls(), 3);

    let stale_poll = catalog
        .artist_releases(&view, LARGE_ARTIST, 0, 200)
        .await
        .expect("stale poll while warming");
    assert!(!stale_poll.warming, "stale complete row must stay served");
    assert_eq!(stale_poll.source_total_count, Some(105));
    assert_eq!(stale_poll.albums.len(), 105);
    assert_eq!(
        wire.page0_calls(),
        3,
        "stale refresh polls must reuse warming page 0"
    );
    assert_eq!(wire.page1_calls(), 3);

    wire.page1_release.notify_one();
    let mut refreshed = catalog
        .artist_releases(&view, LARGE_ARTIST, 0, 200)
        .await
        .expect("refreshed poll");
    for _ in 0..64 {
        if refreshed.albums.len() == 106 {
            break;
        }
        tokio::task::yield_now().await;
        refreshed = catalog
            .artist_releases(&view, LARGE_ARTIST, 0, 200)
            .await
            .expect("refreshed poll");
    }
    assert!(!refreshed.warming);
    assert_eq!(refreshed.source_total_count, Some(106));
    assert_eq!(refreshed.albums.len(), 106);
    assert_eq!(wire.page0_calls(), 3);
    assert_eq!(wire.page1_calls(), 3);
}

#[tokio::test]
async fn top_songs_and_keyless_itunes_share_count_free_cache() {
    use droppedneedle_kernel::runtime_config::sections::ListenSource;
    use droppedneedle_providers::test_support::ScriptedWire;
    use droppedneedle_providers::{
        ProviderEndpoints, RequestPriority, itunes, listenbrainz, musicbrainz,
    };

    let wire = Arc::new(ScriptedWire::new());
    let recordings: Vec<Value> = (1..=12)
        .map(|i| {
            let rec = format!("11111111-1111-4111-8111-{i:012}");
            json!({
                "recording_mbid": rec,
                "recording_name": format!("Song {i}"),
                "artist_name": "Radiohead",
                "total_listen_count": 1000 - i
            })
        })
        .collect();
    let lb_top = format!(
        "{}/1/popularity/top-recordings-for-artist/{ARTIST}",
        listenbrainz::DEFAULT_BASE_URL
    );
    wire.answer(&lb_top, 200, &[], Value::Array(recordings).to_string());
    let mut rec_meta = serde_json::Map::new();
    for i in 1..=12 {
        let rec = format!("11111111-1111-4111-8111-{i:012}");
        rec_meta.insert(
            rec,
            json!({
                "recording": {"name": format!("Song {i}")},
                "release": {"release_group_mbid": OK_COMPUTER, "name": "OK Computer"}
            }),
        );
    }
    let lb_meta = format!("{}/1/metadata/recording/", listenbrainz::DEFAULT_BASE_URL);
    wire.on(
        droppedneedle_providers::executor::Method::Post,
        &lb_meta,
        droppedneedle_providers::test_support::Scripted::Answer {
            status: 200,
            headers: Vec::new(),
            body: Value::Object(rec_meta).to_string().into_bytes(),
        },
    );

    let itunes_artist = "22222222-2222-4222-8222-222222222222";
    wire.answer(
        &format!("{}/artist/{itunes_artist}", musicbrainz::MB_API_BASE),
        200,
        &[],
        json!({
            "id": itunes_artist,
            "name": "Keyless Band",
            "relations": [
                {"type": "purchase for download", "type-id": "rel-1", "url": {"resource": "https://music.apple.com/us/artist/keyless-band/99999"}}
            ]
        })
        .to_string(),
    );
    let mut itunes_results =
        vec![json!({"wrapperType": "artist", "artistId": 99999, "artistName": "Keyless Band"})];
    for i in 1..=15 {
        itunes_results.push(json!({
            "wrapperType": "track",
            "trackId": 1000 + i,
            "trackName": format!("Hit {i}"),
            "artistName": "Keyless Band",
            "collectionName": "Greatest Hits",
            "trackTimeMillis": 200_000
        }));
    }
    let itunes_lookup = "https://itunes.apple.com/lookup";
    wire.answer(
        itunes_lookup,
        200,
        &[],
        json!({"resultCount": itunes_results.len(), "results": itunes_results}).to_string(),
    );

    let providers = Arc::new(Providers::unpaced_at(
        wire.clone(),
        ProviderEndpoints {
            musicbrainz: musicbrainz::MB_API_BASE.to_owned(),
            listenbrainz: listenbrainz::DEFAULT_BASE_URL.to_owned(),
            itunes: itunes::SEARCH_URL.to_owned(),
            ..ProviderEndpoints::closed()
        },
    ));
    let dir = crate::common::ScratchDir::new("count-free-top-songs");
    crate::common::migrated_db(&dir.join("app.db"));
    let rig = AuthRig::new("count-free-top-songs").await;
    rig.seed_user("ada", Role::User).await;
    let listening = crate::common::listening_store(&rig.platform);
    listening
        .save_listenbrainz(USER, "ada-lb", "ada-token")
        .await
        .unwrap();
    let catalog = catalog_on(
        Upstream::new(
            providers,
            Arc::new(test_settings(musicbrainz::MB_API_BASE)),
            listening,
        ),
        &dir,
    );

    // 1. Linked ListenBrainz Section::TopSongs: count=5 then count=10 shares one cache entry.
    let five = catalog
        .top_songs(
            USER,
            ARTIST,
            5,
            Some(ListenSource::Listenbrainz),
            RequestPriority::UserInitiated,
        )
        .await
        .unwrap();
    assert_eq!(five.songs.len(), 5);
    let ten = catalog
        .top_songs(
            USER,
            ARTIST,
            10,
            Some(ListenSource::Listenbrainz),
            RequestPriority::UserInitiated,
        )
        .await
        .unwrap();
    assert_eq!(ten.songs.len(), 10);
    let lb_meta_calls = wire
        .sent()
        .iter()
        .filter(|r| r.url.path() == "/1/metadata/recording/")
        .count();
    assert_eq!(
        lb_meta_calls, 1,
        "Section::TopSongs count=5 then count=10 must reuse one count-free cache entry"
    );

    // 2. Unlinked user keyless iTunes top songs: count=5 then count=10 makes 1 iTunes call.
    let five_it = catalog
        .top_songs(
            "unlinked-user",
            itunes_artist,
            5,
            Some(ListenSource::Listenbrainz),
            RequestPriority::UserInitiated,
        )
        .await
        .unwrap();
    assert_eq!(five_it.songs.len(), 5);
    let ten_it = catalog
        .top_songs(
            "unlinked-user",
            itunes_artist,
            10,
            Some(ListenSource::Listenbrainz),
            RequestPriority::UserInitiated,
        )
        .await
        .unwrap();
    assert_eq!(ten_it.songs.len(), 10);
    let itunes_calls = wire
        .sent()
        .iter()
        .filter(|r| r.url.path() == "/lookup")
        .count();
    assert_eq!(
        itunes_calls, 1,
        "keyless iTunes top songs count=5 then count=10 must make 1 upstream call"
    );
}

#[tokio::test]
async fn audiodb_precache_skips_albums_with_local_or_caa_art() {
    use droppedneedle_catalog::artwork::{
        ArtworkService, cache::ArtworkCache, local::LocalArtwork,
    };
    use droppedneedle_catalog::metadata::precache::{CatalogArtistImages, CatalogPrecache};
    use droppedneedle_kernel::db::Lane;
    use droppedneedle_kernel::jobs::cache_sync::CacheSyncStatus;
    use droppedneedle_kernel::jobs::precache::{PrecacheWork, Progress};
    use droppedneedle_kernel::jobs::precache_phases::LibraryPrecache;
    use droppedneedle_kernel::runtime_config::secret::Secret;
    use droppedneedle_kernel::runtime_config::secret_sections::AdvancedSettings;
    use droppedneedle_providers::test_support::ScriptedWire;
    use droppedneedle_providers::{ProviderEndpoints, audiodb, musicbrainz};

    const RG_LOCAL: &str = "aaaaaaaa-1111-4111-8111-111111111111";
    const RG_CAA: &str = "bbbbbbbb-2222-4222-8222-222222222222";
    const RG_NEEDED: &str = "cccccccc-3333-4333-8333-333333333333";

    let rig = AuthRig::new("audiodb-skip-covered").await;
    rig.config
        .save_secret(AdvancedSettings {
            audiodb_enabled: true,
            audiodb_api_key: Secret::from("custom-paid-key".to_owned()),
            ..AdvancedSettings::default()
        })
        .await
        .unwrap();

    // Seed three identified library albums: one with local art, one with cached CAA cover, one bare.
    rig.platform
        .db
        .write(Lane::Foreground, "seed precache albums", |tx| {
            tx.execute_batch(&format!(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
                 VALUES ('art-1', 'Band', 'band', 'group', 1, 1);
                 INSERT INTO local_artist_external_identities (local_artist_id, provider, provider_artist_id, decision_source, selected_at)
                 VALUES ('art-1', 'musicbrainz', '{ARTIST}', 'manual', 1);
                 INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_name, album_artist_name_folded, album_artist_id, grouping_source, created_at, updated_at, has_indexed_track)
                 VALUES
                   ('alb-local', 'r1', 'g-local', 'Local Cover', 'local cover', 'Band', 'band', 'art-1', 'automatic', 1, 1, 1),
                   ('alb-caa', 'r1', 'g-caa', 'CAA Cover', 'caa cover', 'Band', 'band', 'art-1', 'automatic', 1, 1, 1),
                   ('alb-needed', 'r1', 'g-needed', 'Needs AudioDB', 'needs audiodb', 'Band', 'band', 'art-1', 'automatic', 1, 1, 1);
                 INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role, credited_name)
                 VALUES
                   ('alb-local', 0, 'art-1', 'main', 'Band'),
                   ('alb-caa', 0, 'art-1', 'main', 'Band'),
                   ('alb-needed', 0, 'art-1', 'main', 'Band');
                 INSERT INTO local_album_external_identities (local_album_id, provider, release_group_mbid, decision_source, selected_at)
                 VALUES
                   ('alb-local', 'musicbrainz', '{RG_LOCAL}', 'manual', 1),
                   ('alb-caa', 'musicbrainz', '{RG_CAA}', 'manual', 1),
                   ('alb-needed', 'musicbrainz', '{RG_NEEDED}', 'manual', 1);
                 INSERT INTO local_album_artwork (local_album_id, source, source_locator, content_hash, version, updated_at)
                 VALUES ('alb-local', 'folder', '/music/cover.jpg', 'abc123', 1, 1);"
            ))?;
            Ok::<_, droppedneedle_kernel::db::DbError>(())
        })
        .await
        .unwrap();

    let wire = Arc::new(ScriptedWire::new());
    for (rg, title) in [
        (RG_LOCAL, "Local Cover"),
        (RG_CAA, "CAA Cover"),
        (RG_NEEDED, "Needs AudioDB"),
    ] {
        wire.answer(
            &format!("{}/release-group/{rg}", musicbrainz::MB_API_BASE),
            200,
            &[],
            json!({
                "id": rg,
                "title": title,
                "artist-credit": [{"name": "Band", "joinphrase": "", "artist": {"id": ARTIST, "name": "Band"}}]
            })
            .to_string(),
        );
    }
    wire.answer(
        &format!("{}/artist/{ARTIST}", musicbrainz::MB_API_BASE),
        200,
        &[],
        json!({"id": ARTIST, "name": "Band"}).to_string(),
    );
    wire.answer(
        &format!("{}/release-group", musicbrainz::MB_API_BASE),
        200,
        &[],
        json!({"release-group-count": 0, "release-group-offset": 0, "release-groups": []})
            .to_string(),
    );
    wire.answer(
        &format!("{}/release", musicbrainz::MB_API_BASE),
        200,
        &[],
        json!({"release-count": 0, "release-offset": 0, "releases": []}).to_string(),
    );
    // AudioDB album-mb endpoint returns null album for any queried album.
    wire.answer(
        &format!("{}/custom-paid-key/album-mb.php", audiodb::DEFAULT_BASE_URL),
        200,
        &[],
        r#"{"album":null}"#,
    );
    wire.answer(
        &format!(
            "{}/custom-paid-key/artist-mb.php",
            audiodb::DEFAULT_BASE_URL
        ),
        200,
        &[],
        r#"{"artists":null}"#,
    );

    let providers = Arc::new(Providers::unpaced_at(
        wire.clone(),
        ProviderEndpoints {
            musicbrainz: musicbrainz::MB_API_BASE.to_owned(),
            audiodb: audiodb::DEFAULT_BASE_URL.to_owned(),
            ..ProviderEndpoints::closed()
        },
    ));
    let dir = crate::common::ScratchDir::new("audiodb-skip-covers");
    let upstream = Upstream::new(
        providers.clone(),
        Arc::new(
            test_settings(musicbrainz::MB_API_BASE).with_dynamic_audiodb_key("custom-paid-key"),
        ),
        crate::common::listening_store(&rig.platform),
    );
    let (_, mb_ns) = upstream.musicbrainz(droppedneedle_providers::RequestPriority::BackgroundSync);
    let catalog = Catalog::new(
        upstream,
        LocalCatalog::new(rig.platform.db.clone()),
        crate::common::bundles::quiet_page_sources(&rig.platform.db, rig.platform.clock.clone()),
    );
    // Pre-populate MB artist/album pages so Phase 1 & 2 skip already-cached
    // pages and Phase 4 exercises `uncached_audiodb_albums` directly.
    for (rg, title) in [
        (RG_LOCAL, "Local Cover"),
        (RG_CAA, "CAA Cover"),
        (RG_NEEDED, "Needs AudioDB"),
    ] {
        let group: droppedneedle_providers::musicbrainz::MbReleaseGroup = serde_json::from_value(
            json!({
                "id": rg,
                "title": title,
                "artist-credit": [{"name": "Band", "joinphrase": "", "artist": {"id": ARTIST, "name": "Band"}}]
            }),
        )
        .unwrap();
        providers.cache.keep(
            &droppedneedle_providers::musicbrainz::cache::release_group_key(&mb_ns, rg),
            droppedneedle_providers::Policy::MUSICBRAINZ_ENTITY,
            &droppedneedle_providers::Fetched::Found(
                droppedneedle_providers::musicbrainz::cache::CachedLookup {
                    entity: group,
                    redirects: Vec::new(),
                },
            ),
        );
    }
    let artist_wire: droppedneedle_providers::musicbrainz::MbArtist =
        serde_json::from_value(json!({"id": ARTIST, "name": "Band"})).unwrap();
    providers.cache.keep(
        &droppedneedle_providers::musicbrainz::cache::artist_key(&mb_ns, ARTIST),
        droppedneedle_providers::Policy::MUSICBRAINZ_ENTITY,
        &droppedneedle_providers::Fetched::Found(
            droppedneedle_providers::musicbrainz::cache::CachedLookup {
                entity: artist_wire,
                redirects: Vec::new(),
            },
        ),
    );
    providers.cache.keep(
        &droppedneedle_providers::musicbrainz::cache::artist_release_groups_key(&mb_ns, ARTIST),
        droppedneedle_providers::Policy::DISCOGRAPHY,
        &droppedneedle_providers::Fetched::Found(
            droppedneedle_providers::musicbrainz::cache::CachedArtistReleaseGroups {
                items: Vec::new(),
                complete: true,
                total: 0,
                artist_name: Some("Band".to_owned()),
                release_fallback_checked: true,
            },
        ),
    );
    let _ = providers
        .cache
        .fresh(&droppedneedle_providers::musicbrainz::cache::artist_key(
            &mb_ns, ARTIST,
        ))
        .await;

    let art_cache = ArtworkCache::new(
        dir.join("covers"),
        8 * 1024 * 1024,
        rig.platform.clock.clone(),
    );
    // Pre-populate CAA cover for RG_CAA and settle artist/albums so only AudioDB album work runs.
    art_cache
        .put(
            Some(&format!("caa:release-group:{RG_CAA}:500")),
            b"caa-img".to_vec(),
            "image/jpeg",
        )
        .await;
    art_cache
        .put_miss(&format!("caa:release-group:{RG_LOCAL}:500"), 3600)
        .await;
    art_cache
        .put_miss(&format!("caa:release-group:{RG_NEEDED}:500"), 3600)
        .await;
    art_cache.put_miss(&format!("artist:{ARTIST}"), 3600).await;

    let artwork = ArtworkService::new(
        art_cache,
        LocalArtwork::new(
            rig.platform.db.clone(),
            rig.platform.config.manual_covers_dir(),
        ),
        Arc::new(providers.coverart.clone()),
        rig.config.live(),
        Arc::new(providers.images.clone()),
        Arc::new(CatalogArtistImages(catalog.clone())),
    );
    let sources = Arc::new(CatalogPrecache::new(catalog, artwork, rig.config.live()));
    let status = CacheSyncStatus::new(rig.platform.events.clone(), rig.platform.clock.clone());
    let work = LibraryPrecache::new(sources, status, None);
    work.run(Progress::new("start")).await.unwrap();

    let audiodb_album_mbids: Vec<String> = wire
        .sent()
        .iter()
        .filter(|r| r.url.path().ends_with("/album-mb.php"))
        .filter_map(|r| r.query("i"))
        .collect();
    assert_eq!(
        audiodb_album_mbids,
        vec![RG_NEEDED.to_owned()],
        "AudioDB precache must skip albums with local art or cached CAA covers"
    );
}

#[tokio::test]
async fn follow_poll_incomplete_artist_rgs_does_not_stick_walking() {
    use droppedneedle_catalog::discover::listening::shared;
    use droppedneedle_catalog::metadata::{
        Catalog, library::LocalCatalog, upstream::LiveCatalogSettings, upstream::Upstream,
    };
    use droppedneedle_kernel::runtime_config::sections::{MbSourceMode, MusicBrainzSettings};
    use droppedneedle_media::playback::listening::ListeningStore;
    use droppedneedle_providers::listenbrainz::DEFAULT_BASE_URL as LB_BASE;
    use droppedneedle_providers::musicbrainz::cache::{
        CachedArtistReleaseGroups, CachedReleaseGroupItem, artist_release_groups_key,
    };
    use droppedneedle_providers::test_support::{Scripted, ScriptedWire};
    use droppedneedle_providers::{Fetched, Policy, ProviderEndpoints, Providers, RequestPriority};

    const ARTIST: &str = "11111111-1111-4111-8111-111111111112";
    const RG: &str = "22222222-2222-4222-8222-222222222223";

    let rig = AuthRig::new("follow-poll-incomplete-rgs").await;
    rig.config
        .save(MusicBrainzSettings {
            source_mode: MbSourceMode::Official,
            selected_source_mode: MbSourceMode::Official,
            ..MusicBrainzSettings::default()
        })
        .await
        .unwrap();

    let wire = Arc::new(ScriptedWire::new());
    wire.on(
        droppedneedle_providers::executor::Method::Post,
        &format!("{LB_BASE}/1/popularity/release-group"),
        Scripted::Answer {
            status: 200,
            headers: vec![("content-type".to_owned(), "application/json".to_owned())],
            body: json!([{
                "release_group_mbid": RG,
                "total_listen_count": 4200,
                "total_user_count": 150
            }])
            .to_string()
            .into_bytes(),
        },
    );
    let providers = Arc::new(Providers::unpaced_at(
        wire.clone(),
        ProviderEndpoints {
            musicbrainz: "http://mb.prolific.test/ws/2".to_owned(),
            listenbrainz: LB_BASE.to_owned(),
            ..ProviderEndpoints::closed()
        },
    ));
    let mb_settings = rig
        .config
        .live::<MusicBrainzSettings>()
        .read()
        .expect("mb settings");
    let mb_ns = format!("{}:g{}", mb_settings.source_id, mb_settings.generation);
    let key = artist_release_groups_key(&mb_ns, ARTIST);
    // Simulate a follow-poll row that hit its 10-page cap (`complete: false`,
    // `release_fallback_checked: false`) with no catalog walker running.
    providers.cache.keep(
        &key,
        Policy::DISCOGRAPHY,
        &Fetched::Found(CachedArtistReleaseGroups {
            items: vec![CachedReleaseGroupItem {
                id: RG.to_owned(),
                title: Some("First Studio Album".to_owned()),
                primary_type: Some("Album".to_owned()),
                secondary_types: Vec::new(),
                first_release_date: Some("2001-05-01".to_owned()),
                artist_name: Some("Prolific Band".to_owned()),
                credited_artist_mbids: vec![ARTIST.to_owned()],
            }],
            complete: false,
            total: 1_200,
            artist_name: Some("Prolific Band".to_owned()),
            release_fallback_checked: false,
        }),
    );
    let _ = providers.cache.fresh(&key).await;

    let listening = ListeningStore::new(
        rig.platform.db.clone(),
        rig.platform.crypto.clone(),
        rig.platform.clock.clone(),
    );
    let catalog = Catalog::new(
        Upstream::new(
            providers.clone(),
            Arc::new(LiveCatalogSettings::new(&rig.config)),
            listening,
        ),
        LocalCatalog::new(rig.platform.db.clone()),
        crate::common::bundles::quiet_page_sources(&rig.platform.db, rig.platform.clock.clone()),
    );

    // `shared::artist_albums` calls `Catalog::complete_release_groups`, which
    // returns `Ok(None)` if `walking == true`. Stored `follow_poll` rows with
    // `complete: false` must NOT be treated as `walking`, so `artist_albums`
    // returns `Ok(Some(...))` with 0 MusicBrainz calls.
    let albums = shared::artist_albums(
        &catalog,
        &providers.listenbrainz,
        ARTIST,
        10,
        RequestPriority::UserInitiated,
    )
    .await
    .unwrap();
    let albums =
        albums.expect("stored follow_poll row with complete: false must not read as walking");
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0].album.release_group_mbid, RG);
    let mb_calls = wire
        .sent()
        .iter()
        .filter(|r| r.url.host_str() == Some("mb.prolific.test"))
        .count();
    assert_eq!(
        mb_calls, 0,
        "must reuse cached follow_poll row with 0 MB calls"
    );
}

#[tokio::test]
async fn local_album_and_artist_uuids_return_not_found_without_dialing_musicbrainz() {
    use droppedneedle_catalog::metadata::error::CatalogError;
    use droppedneedle_kernel::db::{DbError, Lane};
    use droppedneedle_library::scan::naming::{UNKNOWN_ARTIST_ID, VARIOUS_ARTISTS_ID};
    use droppedneedle_media::playback::listening::ListeningStore;
    use droppedneedle_providers::test_support::ScriptedWire;
    use droppedneedle_providers::{ProviderEndpoints, Providers};

    const LOCAL_ARTIST_UUID: &str = "11111111-2222-4333-8444-555555555555";
    const UNMATCHED_ALBUM_UUID: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    const MATCHED_ALBUM_UUID: &str = "bbbbbbbb-cccc-4ddd-8eee-ffffffffffff";
    const REAL_RG_MBID: &str = "b1392450-e666-3926-a536-22c65f834433";
    const REAL_ARTIST_MBID: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";

    let rig = AuthRig::new("reads-catalog-local-uuid-guard").await;
    rig.platform
        .db
        .write(Lane::Foreground, "test.seed_local_uuids", |tx| {
            tx.execute(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
                 VALUES (?1, 'Local Only Band', 'local only band', 'person', 1000, 1000)",
                [LOCAL_ARTIST_UUID],
            )?;
            tx.execute(
                "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_id, album_artist_name, grouping_source, created_at, updated_at,
                 has_indexed_track)
                 VALUES (?1, 'r1', ?1, 'Local Tape', 'local tape', ?2, 'Local Only Band',
                 'automatic', 1000, 1000, 1)",
                [UNMATCHED_ALBUM_UUID, LOCAL_ARTIST_UUID],
            )?;
            tx.execute(
                "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_id, album_artist_name, grouping_source, created_at, updated_at,
                 has_indexed_track)
                 VALUES (?1, 'r1', ?1, 'OK Computer', 'ok computer', ?2, 'Radiohead',
                 'automatic', 1000, 1000, 1)",
                [MATCHED_ALBUM_UUID, LOCAL_ARTIST_UUID],
            )?;
            tx.execute(
                "INSERT INTO local_album_external_identities
                 (local_album_id, provider, release_group_mbid, decision_source, selected_at)
                 VALUES (?1, 'musicbrainz', ?2, 'manual', 1000)",
                [MATCHED_ALBUM_UUID, REAL_RG_MBID],
            )?;
            Ok::<_, DbError>(())
        })
        .await
        .unwrap();

    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("http://mb.guard.test/ws/2/release-group/{REAL_RG_MBID}"),
        200,
        &[],
        fixture("mb_release_group.json"),
    );
    wire.answer(
        &format!("http://mb.guard.test/ws/2/artist/{REAL_ARTIST_MBID}"),
        200,
        &[],
        fixture("mb_artist.json"),
    );
    wire.answer(
        "http://mb.guard.test/ws/2/release-group",
        200,
        &[],
        fixture("mb_artist_release_groups.json"),
    );
    let providers = Arc::new(Providers::unpaced_at(
        wire.clone(),
        ProviderEndpoints {
            musicbrainz: "http://mb.guard.test/ws/2".to_owned(),
            ..ProviderEndpoints::closed()
        },
    ));
    let listening = ListeningStore::new(
        rig.platform.db.clone(),
        rig.platform.crypto.clone(),
        rig.platform.clock.clone(),
    );
    let catalog = Catalog::new(
        Upstream::new(
            providers,
            Arc::new(test_settings("http://mb.guard.test/ws/2")),
            listening,
        ),
        LocalCatalog::new(rig.platform.db.clone()),
        crate::common::bundles::quiet_page_sources(&rig.platform.db, rig.platform.clock.clone()),
    );
    let view = crate::common::whole_view("u-1");
    let mb_calls = || {
        wire.sent()
            .iter()
            .filter(|r| r.url.host_str() == Some("mb.guard.test"))
            .count()
    };

    for raw in [
        UNMATCHED_ALBUM_UUID.to_owned(),
        UNMATCHED_ALBUM_UUID.to_ascii_uppercase(),
    ] {
        assert!(
            matches!(
                catalog.album_basic(&view, &raw).await,
                Err(CatalogError::NotFound)
            ),
            "unmatched local album UUID ({raw}) must return NotFound"
        );
    }
    for id in [LOCAL_ARTIST_UUID, VARIOUS_ARTISTS_ID, UNKNOWN_ARTIST_ID] {
        assert!(
            matches!(catalog.artist(&view, id).await, Err(CatalogError::NotFound)),
            "artist({id}) must return NotFound"
        );
        assert!(
            matches!(
                catalog.artist_page_top_songs(&view, id, 5, None).await,
                Err(CatalogError::NotFound)
            ),
            "artist_page_top_songs({id}) must return NotFound"
        );
        assert!(
            matches!(
                catalog.similar_albums(&view, REAL_RG_MBID, id, 5).await,
                Err(CatalogError::NotFound)
            ),
            "similar_albums({id}) must return NotFound"
        );
        assert!(
            matches!(
                catalog.more_by_artist(&view, REAL_RG_MBID, id, 5).await,
                Err(CatalogError::NotFound)
            ),
            "more_by_artist({id}) must return NotFound"
        );
    }
    assert_eq!(
        mb_calls(),
        0,
        "local album/artist UUIDs and sentinel ids must never dial MusicBrainz"
    );

    // Positive half: matched local album UUID resolves to REAL_RG_MBID and dials MB for it;
    // a real non-library artist MBID still dials MB cleanly.
    let matched = catalog
        .album_basic(&view, &MATCHED_ALBUM_UUID.to_ascii_uppercase())
        .await
        .expect("matched local album UUID resolves to release group");
    assert_eq!(matched.musicbrainz_id, REAL_RG_MBID);
    assert!(
        wire.sent()
            .iter()
            .all(|r| !r.url.path().contains(MATCHED_ALBUM_UUID)),
        "MusicBrainz must be dialed with the release-group MBID, never the local album UUID"
    );
    let real_artist = catalog
        .artist(&view, REAL_ARTIST_MBID)
        .await
        .expect("real non-library artist MBID still resolves via MusicBrainz");
    assert_eq!(real_artist.musicbrainz_id, REAL_ARTIST_MBID);
    assert!(mb_calls() >= 2, "real MBIDs must still reach MusicBrainz");
}

#[tokio::test]
async fn more_by_artist_sorts_primary_studio_releases_before_secondary_and_singles() {
    use droppedneedle_catalog::metadata::upstream::LiveCatalogSettings;
    use droppedneedle_kernel::runtime_config::sections::{MbSourceMode, MusicBrainzSettings};
    use droppedneedle_media::playback::listening::ListeningStore;
    use droppedneedle_providers::musicbrainz::cache::{
        CachedArtistReleaseGroups, CachedReleaseGroupItem, artist_release_groups_key,
    };
    use droppedneedle_providers::test_support::ScriptedWire;
    use droppedneedle_providers::{Fetched, Policy, ProviderEndpoints, Providers};

    const ARTIST: &str = "a1b2c3d4-1111-4222-8333-444444444444";
    const CURRENT: &str = "a1b2c3d4-0000-4222-8333-444444444444";

    let rig = AuthRig::new("reads-catalog-more-by-artist-sort").await;
    rig.config
        .save(MusicBrainzSettings {
            source_mode: MbSourceMode::Official,
            selected_source_mode: MbSourceMode::Official,
            ..MusicBrainzSettings::default()
        })
        .await
        .unwrap();
    let wire = Arc::new(ScriptedWire::new());
    let providers = Arc::new(Providers::unpaced_at(
        wire,
        ProviderEndpoints {
            musicbrainz: "http://mb.sort.test/ws/2".to_owned(),
            ..ProviderEndpoints::closed()
        },
    ));
    let mb_settings = rig
        .config
        .live::<MusicBrainzSettings>()
        .read()
        .expect("mb settings");
    let mb_ns = format!("{}:g{}", mb_settings.source_id, mb_settings.generation);
    let item = |id: &str, title: &str, primary: &str, secondary: &[&str], date: &str| {
        CachedReleaseGroupItem {
            id: id.to_owned(),
            title: Some(title.to_owned()),
            primary_type: Some(primary.to_owned()),
            secondary_types: secondary.iter().map(|s| (*s).to_owned()).collect(),
            first_release_date: Some(date.to_owned()),
            artist_name: Some("Studio Band".to_owned()),
            credited_artist_mbids: vec![ARTIST.to_owned()],
        }
    };
    let key = artist_release_groups_key(&mb_ns, ARTIST);
    providers.cache.keep(
        &key,
        Policy::DISCOGRAPHY,
        &Fetched::Found(CachedArtistReleaseGroups {
            items: vec![
                item(CURRENT, "Current Album", "Album", &[], "2023-01-01"),
                item("rg-single", "Latest Single", "Single", &[], "2025-05-01"),
                item("rg-live", "Live 2024", "Album", &["Live"], "2024-06-01"),
                item("rg-ep", "Studio EP", "EP", &[], "2022-03-01"),
                item("rg-old-lp", "Classic LP", "Album", &[], "2015-04-01"),
                item("rg-new-lp", "New LP", "Album", &[], "2020-09-01"),
            ],
            complete: true,
            total: 6,
            artist_name: Some("Studio Band".to_owned()),
            release_fallback_checked: false,
        }),
    );
    let _ = providers.cache.fresh(&key).await;
    let listening = ListeningStore::new(
        rig.platform.db.clone(),
        rig.platform.crypto.clone(),
        rig.platform.clock.clone(),
    );
    let catalog = Catalog::new(
        Upstream::new(
            providers,
            Arc::new(LiveCatalogSettings::new(&rig.config)),
            listening,
        ),
        LocalCatalog::new(rig.platform.db.clone()),
        crate::common::bundles::quiet_page_sources(&rig.platform.db, rig.platform.clock.clone()),
    );
    let resp = catalog
        .more_by_artist(&crate::common::whole_view("u-1"), CURRENT, ARTIST, 10)
        .await
        .expect("more_by_artist succeeds");
    let titles: Vec<&str> = resp.albums.iter().map(|a| a.title.as_str()).collect();
    assert_eq!(
        titles,
        vec![
            "New LP",
            "Classic LP",
            "Studio EP",
            "Live 2024",
            "Latest Single"
        ]
    );
}
