//! Library reads over the real stores on a migrated template database:
//! input validation and fault hiding over the routes, and
//! the catalog, favorites and lookups reads, including a missing and an
//! excluded track proving streamable-only counts.

use crate::common::auth::{AuthRig, test_principal, with_test_principal};
use crate::common::{ScratchDir, TestApp};
use droppedneedle_catalog::local;
use droppedneedle_catalog::lyrics::{
    APP_LOOKUPS_PER_HOUR, LyricsError, LyricsQuery, LyricsService, OnlineLyricsSource,
};
use droppedneedle_providers::lrclib::LyricsCandidate;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use droppedneedle_auth::users::roles::{Role, SessionKind};
use droppedneedle_kernel::db::Db;
use droppedneedle_library::scan::coordinator::SharedResolver;
use droppedneedle_library::tags::lyrics::{LineInput, Lyrics, Piece};
use droppedneedle_media::stream::local_files::LibraryFiles;
use local::LibraryDeps;
use local::store::LocalCatalog;
use local::stores::{
    After, AlbumFilter, AlbumSort, ArtistScope, ArtistSort, BoxFuture, LyricsPort, StoreError,
    TrackFilter, TrackSort,
};
use local::view::LibraryView;
use serde_json::Value;
use tower::ServiceExt as _;

/// Lyrics answered from a fixed set.
struct ScriptedLyrics(HashMap<String, Lyrics>);

impl LyricsPort for ScriptedLyrics {
    fn get<'a>(&'a self, track_id: &'a str) -> BoxFuture<'a, Result<Option<Lyrics>, StoreError>> {
        Box::pin(async move { Ok(self.0.get(track_id).cloned()) })
    }
}

fn scripted_lyrics() -> ScriptedLyrics {
    ScriptedLyrics(HashMap::from([(
        "t1".to_owned(),
        Lyrics::from_lines(vec![
            LineInput {
                start_ms: Some(1000),
                end_ms: None,
                pieces: vec![Piece::plain("line one")],
            },
            LineInput {
                start_ms: Some(4500),
                end_ms: None,
                pieces: vec![Piece::plain("line two")],
            },
        ])
        .expect("lines with text"),
    )]))
}

/// The production library deps over one database, with `lyrics` for the
/// lyrics route, or the production lyrics without an online lookup. The
/// cover cache, the download policy and the users come from `beside`;
/// the metadata catalog holds no releases and calls no provider.
pub(crate) fn deps(beside: &AuthRig, db: &Db, lyrics: Option<Arc<dyn LyricsPort>>) -> LibraryDeps {
    let catalog = LocalCatalog::new(db.clone());
    let files = LibraryFiles::new(
        db.clone(),
        beside.platform.clock.clone(),
        SharedResolver::default(),
    );
    let releases = crate::common::bundles::offline_catalog(db, beside.deps.clone());
    let covers = droppedneedle_catalog::wiring::artwork(
        &beside.platform,
        &crate::common::catalog_inputs(&beside.platform),
        releases.clone(),
    );
    LibraryDeps {
        lyrics: lyrics.unwrap_or_else(|| {
            Arc::new(LyricsService::new(
                catalog.clone(),
                files.clone(),
                Arc::new(crate::common::bundles::NoOnlineLyrics),
                Arc::clone(&beside.platform.clock),
            ))
        }),
        catalog,
        upgrade_policy: beside.config.live(),
        covers,
        releases,
        clock: Arc::clone(&beside.platform.clock),
        events: beside.platform.events.clone(),
        smart_summaries: Arc::new(
            droppedneedle_catalog::collections::smart_playlists::SmartSummaryCache::new(),
        ),
        sound_analysis: beside.config.live(),
        sound: droppedneedle_library::sound::SoundSearch::new(db.clone(), beside.config.live()),
    }
}

/// Every album the server holds, asked for by `user`.
fn server_of(user: &str) -> LibraryView {
    let caller = test_principal(user, Role::User, "s", SessionKind::Standard);
    LibraryView::of(&caller, local::models::LibraryViewKind::Server).expect("anyone may ask")
}

/// The signed-in user the routes run as.
const ADA: (&str, Role) = ("user-ada", Role::User);

#[tokio::test]
async fn server_play_totals_are_aggregate_and_admin_only() {
    let fixture = sqlite_fixture().await;
    seed(
        &fixture,
        "INSERT INTO auth_users (id, display_name, role, created_at) VALUES ('user-ada', 'Ada', 'user', 1);
         INSERT INTO library_play_history
          (id,user_id,local_track_id,local_album_id,local_artist_id,track_name,artist_name,played_at)
         VALUES
          ('play-a','user-ada','t1','al1','a1','Song','Artist',1000),
          ('play-b','u1','t1','al1','a1','Song','Artist',2000),
          ('play-album','u1',NULL,'al1','a1','Album','Artist',3000);",
    )
    .await;
    let rig = AuthRig::new("server-play-totals").await;
    let post_totals = |body: String| {
        Request::post("/api/v3/library/play-totals")
            .header("content-type", "application/json")
            .body(Body::from(body))
            .unwrap()
    };
    let request = || {
        post_totals(
            r#"{"artists":["a1"],"tracks":["t1","t1","t2"],"albums":["al1","al2"]}"#.to_owned(),
        )
    };
    let allowed = app(
        deps(&rig, fixture.runtime.db(), None),
        Some(("user-root", Role::Admin)),
    )
    .oneshot(request())
    .await
    .unwrap();
    assert_eq!(allowed.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(allowed.into_body(), 4096)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        serde_json::json!({
            "artists":{"a1":3},"tracks":{"t1":2},"albums":{"al1":3}
        })
    );

    // Moving played track t1 to al2 shifts its 2 plays onto al2 while al1 keeps its direct play.
    seed(
        &fixture,
        "UPDATE local_tracks SET local_album_id = 'al2' WHERE id = 't1';",
    )
    .await;
    let after_move = app(
        deps(&rig, fixture.runtime.db(), None),
        Some(("user-root", Role::Admin)),
    )
    .oneshot(request())
    .await
    .unwrap();
    assert_eq!(after_move.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(after_move.into_body(), 4096)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        serde_json::json!({
            "artists":{"a1":3},"tracks":{"t1":2},"albums":{"al1":1,"al2":2}
        })
    );

    // Requests exceeding 250 item IDs fail with 400.
    let too_many_ids: Vec<String> = (0..251).map(|i| format!("a-{i}")).collect();
    let too_many = app(
        deps(&rig, fixture.runtime.db(), None),
        Some(("user-root", Role::Admin)),
    )
    .oneshot(post_totals(
        serde_json::json!({ "artists": too_many_ids }).to_string(),
    ))
    .await
    .unwrap();
    assert_eq!(too_many.status(), StatusCode::BAD_REQUEST);

    let ranked = "/api/v3/library/artists?sort=server_plays&order=desc&limit=1";
    let (status, top) = get(
        app(
            deps(&rig, fixture.runtime.db(), None),
            Some(("user-root", Role::Admin)),
        ),
        ranked,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{top}");
    assert_eq!(top["items"][0]["id"], "a1");
    assert_eq!(top["server_plays"], serde_json::json!({"a1":3}));

    // Both plain users and trusted curators are refused across all three admin surfaces.
    for caller in [ADA, ("user-curator", Role::Trusted)] {
        let refused = app(deps(&rig, fixture.runtime.db(), None), Some(caller))
            .oneshot(request())
            .await
            .unwrap();
        assert_eq!(refused.status(), StatusCode::FORBIDDEN, "{caller:?}");
        let (status, _) = get(
            app(deps(&rig, fixture.runtime.db(), None), Some(caller)),
            ranked,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{caller:?}");
        let (status, _) = get(
            app(deps(&rig, fixture.runtime.db(), None), Some(caller)),
            "/api/v3/library/artists?include_server_plays=true",
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{caller:?}");
    }
    for (scope, top_id, top_count, zero_id) in [
        ("albums", "al2", 2_u64, "al3"),
        ("tracks", "t1", 2_u64, "t2"),
    ] {
        let base = format!("/api/v3/library/{scope}");
        let admin = || {
            app(
                deps(&rig, fixture.runtime.db(), None),
                Some(("user-root", Role::Admin)),
            )
        };
        let ranked = format!("{base}?sort=server_plays&order=desc&limit=1");
        let (status, first) = get(admin(), &ranked).await;
        assert_eq!(status, StatusCode::OK, "{first}");
        assert_eq!(first["items"][0]["id"], top_id);
        assert_eq!(first["server_plays"][top_id], top_count);
        let next = first["next"].as_str().expect("cursor token");
        let (status, second) = get(
            admin(),
            &format!("{base}?sort=server_plays&order=desc&limit=1&after={next}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{second}");
        assert_ne!(second["items"][0]["id"], top_id);

        // Ascending order puts 0-play items first (omitted from server_plays) and top-played last.
        let (status, asc) = get(admin(), &format!("{base}?sort=server_plays&order=asc")).await;
        assert_eq!(status, StatusCode::OK, "{asc}");
        let asc_items = asc["items"].as_array().expect("asc items");
        assert_eq!(asc_items[0]["id"], zero_id);
        assert!(asc["server_plays"].get(zero_id).is_none());
        assert_eq!(asc_items.last().unwrap()["id"], top_id);
        assert_eq!(asc["server_plays"][top_id], top_count);

        let (status, normal_order) =
            get(admin(), &format!("{base}?include_server_plays=true")).await;
        assert_eq!(status, StatusCode::OK, "{normal_order}");
        assert_eq!(normal_order["server_plays"][top_id], top_count);
        assert!(normal_order["server_plays"].get(zero_id).is_none());

        // Both plain users and trusted curators are refused across sort and include_server_plays.
        for caller in [ADA, ("user-curator", Role::Trusted)] {
            for url in [ranked.clone(), format!("{base}?include_server_plays=true")] {
                let (status, _) = get(
                    app(deps(&rig, fixture.runtime.db(), None), Some(caller)),
                    &url,
                )
                .await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{caller:?} {url}");
            }
        }
    }

    // Defense-in-depth: service layer rejects ServerPlays sort without &Admin.
    let service_deps = deps(&rig, fixture.runtime.db(), None);
    let album_err = local::services::list_albums(
        &service_deps,
        &server_of("user-ada"),
        &local::models::ListPageQuery::default(),
        &local::models::AlbumQuery {
            sort: Some(local::models::AlbumListSort::ServerPlays),
            ..Default::default()
        },
        None,
    )
    .await
    .expect_err("albums ServerPlays without admin must fail");
    assert!(
        matches!(album_err, local::services::LibraryFailure::Forbidden(_)),
        "expected Forbidden, got {album_err:?}"
    );
    let track_err = local::services::list_tracks(
        &service_deps,
        &server_of("user-ada"),
        &local::models::ListPageQuery::default(),
        &local::models::TrackQuery {
            sort: Some(local::models::TrackListSort::ServerPlays),
            ..Default::default()
        },
        false,
        None,
    )
    .await
    .expect_err("tracks ServerPlays without admin must fail");
    assert!(
        matches!(track_err, local::services::LibraryFailure::Forbidden(_)),
        "expected Forbidden, got {track_err:?}"
    );
}

/// Router signed in as `caller`, or anonymous when None.
fn app(deps: LibraryDeps, caller: Option<(&str, Role)>) -> Router {
    let router = local::routes().with_state(deps).into_router();
    match caller {
        Some((user_id, role)) => with_test_principal(
            router,
            test_principal(user_id, role, "sess-1", SessionKind::Standard),
        ),
        None => router,
    }
}

pub(crate) async fn get(app: Router, path: &str) -> (StatusCode, Value) {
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
    if status == StatusCode::NO_CONTENT {
        assert!(bytes.is_empty(), "a 204 has no body");
        return (status, Value::Null);
    }
    let json: Value = serde_json::from_slice(&bytes).expect("body is json");
    (status, json)
}

/// Every library route with ids the seeded catalog holds. The fault loop
/// walks this.
const ROUTES: &[&str] = &[
    "/api/v3/library/albums",
    "/api/v3/library/albums/letters",
    "/api/v3/library/albums/al1",
    "/api/v3/library/albums/al1/tracks",
    "/api/v3/library/albums/al1/copies",
    "/api/v3/library/albums/unlinked-copies?title=Second%20Dawn&artist=Aurora",
    "/api/v3/library/artists",
    "/api/v3/library/artists/letters",
    "/api/v3/library/artists/a1",
    "/api/v3/library/artists/a1/albums",
    "/api/v3/library/artists/a1/appearances",
    "/api/v3/library/artists/a1/gap",
    "/api/v3/library/tracks",
    "/api/v3/library/tracks/letters",
    "/api/v3/library/tracks/t1",
    "/api/v3/library/tracks/t1/lyrics",
    "/api/v3/library/stats",
    "/api/v3/library/recently-added",
    "/api/v3/library/albums/match/rg1",
    "/api/v3/library/genres",
    "/api/v3/library/decades",
    "/api/v3/library/suggestions",
];

#[tokio::test]
async fn bad_input_stays_in_the_envelope() {
    let fixture = sqlite_fixture().await;
    let beside = AuthRig::new("reads-library").await;
    let app = app(
        deps(
            &beside,
            fixture.runtime.db(),
            Some(Arc::new(scripted_lyrics())),
        ),
        Some(ADA),
    );
    for path in [
        "/api/v3/library/albums?sort=nope",
        "/api/v3/library/albums?order=sideways",
        "/api/v3/library/albums?limit=0",
        "/api/v3/library/albums?limit=abc",
        "/api/v3/library/albums?after=not-a-cursor",
        "/api/v3/library/tracks?after=not-a-cursor",
        "/api/v3/library/albums?decade=1995",
        "/api/v3/library/artists?scope=nope",
        "/api/v3/library/artists?sort=nope",
        "/api/v3/library/tracks?sort=nope",
        "/api/v3/library/suggestions?limit=99",
    ] {
        let (status, json) = get(app.clone(), path).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "for {path}");
        assert_eq!(json["error"]["code"], "INVALID_INPUT", "for {path}");
        assert!(json["error"]["message"].is_string(), "for {path}");
    }
}

#[tokio::test]
async fn every_route_hides_store_faults() {
    let scope = TestApp::start("reads-library-faults").await;
    // A database without the catalog's tables: every store read fails.
    let dir = ScratchDir::new("reads-library-faults");
    let secret = dir.join("secret-library.db");
    std::fs::write(&secret, b"").expect("empty database file writes");
    let db = Db::open_for_tests(&secret).expect("empty database opens");
    let beside = AuthRig::new("reads-library-faults").await;
    let app = scope.request_scope(app(deps(&beside, &db, None), Some(ADA)));
    for path in ROUTES {
        let response = app
            .clone()
            .oneshot(
                Request::get(*path)
                    .body(Body::empty())
                    .expect("request builds"),
            )
            .await
            .expect("router answers");
        assert_eq!(
            response.status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "for {path}"
        );
        let request_id = response.headers()["x-request-id"]
            .to_str()
            .expect("request id is text")
            .to_owned();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body reads");
        let text = String::from_utf8(bytes.to_vec()).expect("body is text");
        assert!(!text.contains("no such table"), "cause leaked on {path}");
        let json: Value = serde_json::from_str(&text).expect("body is json");
        assert_eq!(
            json,
            serde_json::json!({"error": {
                "code": "INTERNAL_ERROR",
                "message": "Internal server error",
                "details": {"error_id": request_id},
            }}),
            "for {path}"
        );
    }
}

struct SqliteFixture {
    runtime: droppedneedle_kernel::db::DbRuntime,
    catalog: LocalCatalog,
    /// Declared last so the database closes before the directory goes.
    _scratch: ScratchDir,
}

async fn sqlite_fixture() -> SqliteFixture {
    let dir = ScratchDir::new("reads-library");
    let runtime = crate::common::scratch_runtime(&dir.join("app.db")).await;
    let seed = [
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) VALUES \
         ('a1', 'Aurora', 'aurora', 'group', 1000, 1000), \
         ('a2', 'Boreal', 'boreal', 'person', 1500, 1500), \
         ('a3', 'Guest', 'guest', 'person', 1600, 1600), \
         ('ax', 'Retired', 'retired', 'person', 900, 900)",
        "UPDATE local_artists SET retired_into_artist_id = 'a1' WHERE id = 'ax'",
        "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_name, album_artist_name_folded, album_artist_id, year, \
         grouping_source, created_at, updated_at) VALUES \
         ('al1', 'r1', 'g1', 'First Light', 'first light', 'Aurora', 'aurora', 'a1', 1994, 'automatic', 1000, 1000), \
         ('al2', 'r1', 'g2', 'Second Dawn', 'second dawn', 'Aurora', 'aurora', 'a1', 2001, 'automatic', 2000, 2000), \
         ('al3', 'r1', 'g3', 'Lone Peak', 'lone peak', 'Boreal', 'boreal', 'a2', 1994, 'automatic', 1500, 1500), \
         ('al4', 'r1', 'g4', 'First Light (Deluxe)', 'first light (deluxe)', 'Aurora', 'aurora', 'a1', 1994, 'automatic', 1200, 1200)",
        "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, \
         file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, artist_name, artist_name_folded, \
         album_title, album_title_folded, album_artist_name, album_artist_name_folded, \
         disc_number, track_number, year, duration_seconds, file_format, availability, \
         ingest_source, imported_at, membership_source) VALUES \
         ('t1', 'al1', 'r1', '/m/t1.flac', 't1.flac', 'h1', 4000000, 1, 's1', 'Opener', 'opener', \
          'Aurora', 'aurora', 'First Light', 'first light', 'Aurora', 'aurora', 1, 1, 1994, 200.0, 'flac', 'indexed', 'scan', 1000.0, 'automatic'), \
         ('t2', 'al1', 'r1', '/m/t2.flac', 't2.flac', 'h2', 4000000, 1, 's2', 'Closer', 'closer', \
          'Aurora', 'aurora', 'First Light', 'first light', 'Aurora', 'aurora', 1, 2, 1994, 200.0, 'flac', 'indexed', 'scan', 1100.0, 'automatic'), \
         ('t3', 'al1', 'r1', '/m/t3.flac', 't3.flac', 'h3', 4000000, 1, 's3', 'Gone', 'gone', \
          'Aurora', 'aurora', 'First Light', 'first light', 'Aurora', 'aurora', 1, 3, 1994, 200.0, 'flac', 'missing', 'scan', 1150.0, 'automatic'), \
         ('t4', 'al2', 'r1', '/m/t4.mp3', 't4.mp3', 'h4', 3000000, 1, 's4', 'Single', 'single', \
          'Aurora', 'aurora', 'Second Dawn', 'second dawn', 'Aurora', 'aurora', 1, 1, 2001, 180.0, 'mp3', 'indexed', 'scan', 2000.0, 'automatic'), \
         ('t5', 'al2', 'r1', '/m/t5.mp3', 't5.mp3', 'h5', 3000000, 1, 's5', 'Skipped', 'skipped', \
          'Aurora', 'aurora', 'Second Dawn', 'second dawn', 'Aurora', 'aurora', 1, 2, 2001, 180.0, 'mp3', 'excluded', 'scan', 2050.0, 'automatic'), \
         ('t6', 'al3', 'r1', '/m/t6.flac', 't6.flac', 'h6', 5000000, 1, 's6', 'Peak', 'peak', \
          'Boreal', 'boreal', 'Lone Peak', 'lone peak', 'Boreal', 'boreal', 1, 1, 1994, 220.0, 'flac', 'indexed', 'scan', 1500.0, 'automatic'), \
         ('tg4', 'al4', 'r1', '/m/tg4.flac', 'tg4.flac', 'hg4', 4000000, 1, 'sg4', 'Lost', 'lost', \
          'Aurora', 'aurora', 'First Light (Deluxe)', 'first light (deluxe)', 'Aurora', 'aurora', 1, 1, 1994, 200.0, 'flac', 'missing', 'scan', 1200.0, 'automatic')",
        "INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) VALUES \
         ('t1', 0, 'a1', 'main'), ('t2', 0, 'a1', 'main'), ('t3', 0, 'a1', 'main'), \
         ('t4', 0, 'a1', 'main'), ('t5', 0, 'a1', 'main'), \
         ('t6', 0, 'a2', 'main'), ('t6', 1, 'a3', 'guest')",
        "INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) VALUES \
         ('al1', 0, 'a1', 'main'), ('al2', 0, 'a1', 'main'), \
         ('al3', 0, 'a2', 'main'), ('al4', 0, 'a1', 'main')",
        "INSERT INTO local_album_external_identities \
         (local_album_id, provider, release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
         ('al1', 'musicbrainz', 'rg1', 'r1', 'manual', 1000), \
         ('al4', 'musicbrainz', 'rg1', NULL, 'manual', 1200)",
        "INSERT INTO local_artist_external_identities \
         (local_artist_id, provider, provider_artist_id, decision_source, selected_at) VALUES \
         ('a1', 'musicbrainz', 'm1', 'manual', 1000), \
         ('a3', 'musicbrainz', 'm3', 'manual', 1600)",
        "INSERT INTO local_album_artwork (local_album_id, source, updated_at) VALUES \
         ('al1', 'embedded', 1000)",
        "INSERT INTO local_track_genres (local_track_id, position, name, folded_name, source) VALUES \
         ('t1', 0, 'Rock', 'rock', 'local'), ('t2', 0, 'Rock', 'rock', 'local'), \
         ('t4', 0, 'Jazz', 'jazz', 'local')",
        "INSERT INTO auth_users (id, display_name, role, created_at) VALUES ('u1', 'U', 'user', 1)",
        "INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) VALUES \
         ('u1', 'album', 'al1', 1000), ('u1', 'artist', 'a2', 1000), ('u1', 'track', 't4', 1000)",
    ]
    .join(";\n");
    runtime
        .db()
        .write(
            droppedneedle_kernel::db::Lane::Foreground,
            "library seed",
            move |tx| {
                tx.execute_batch(&seed)
                    .map_err(droppedneedle_kernel::db::DbError::from)
            },
        )
        .await
        .expect("seed batch runs");
    SqliteFixture {
        catalog: LocalCatalog::new(runtime.db().clone()),
        runtime,
        _scratch: dir,
    }
}

/// A release document for the missing-tracks tests: one disc of `tracks`
/// by `artist`, 200 s each, then a medium for each `(position, format)` in
/// `extra` holding one bonus track.
pub(crate) fn release_document(
    id: &str,
    group: &str,
    title: &str,
    artist: &str,
    tracks: &[&str],
    extra: &[(u32, &str)],
) -> droppedneedle_library::matching::model::Release {
    use droppedneedle_library::matching::model::{
        CreditedArtist, Release, ReleaseMedium, ReleaseTrack,
    };
    let mut release = Release {
        id: id.into(),
        release_group_id: group.into(),
        title: title.into(),
        artists: vec![CreditedArtist {
            name: artist.into(),
            ..Default::default()
        }],
        tracks: tracks
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let position = u32::try_from(index + 1).unwrap();
                ReleaseTrack {
                    id: format!("{id}-{position}"),
                    recording_id: format!("{id}-rec-{position}"),
                    title: (*name).into(),
                    disc: 1,
                    position,
                    absolute_position: position,
                    length_ms: Some(200_000),
                    ..Default::default()
                }
            })
            .collect(),
        ..Default::default()
    };
    let count = u32::try_from(tracks.len()).unwrap();
    for (position, format) in extra {
        release.media.push(ReleaseMedium {
            position: *position,
            format: Some((*format).into()),
            track_count: 1,
            ..Default::default()
        });
        release.tracks.push(ReleaseTrack {
            id: format!("{id}-medium-{position}"),
            title: format!("Bonus {format}"),
            disc: *position,
            position: 1,
            absolute_position: count + position,
            ..Default::default()
        });
    }
    release
}

/// The missing-tracks filter lists, before paging, each copy whose
/// accepted edition has audio tracks no file holds, with how many: each
/// copy against its own edition, a video disc left out. A release
/// document that lands without a catalog write is picked up.
#[tokio::test]
async fn missing_albums_use_each_copys_edition_before_paging() {
    use droppedneedle_kernel::{db::Lane, test_support::ManualClock};
    use droppedneedle_library::identify::sqlite::SqliteIdentifyStore;

    let fixture = sqlite_fixture().await;
    seed(
        &fixture,
        "UPDATE local_album_external_identities SET release_mbid='edition-long' WHERE local_album_id='al1';
         INSERT INTO local_album_external_identities
         (local_album_id,provider,release_group_mbid,release_mbid,decision_source,selected_at)
         VALUES ('al2','musicbrainz','rg1','edition-short','manual',1000),
                ('al3','musicbrainz','rg2','edition-peak','manual',1000);
         UPDATE local_tracks SET title='Renamed opener',title_folded='renamed opener' WHERE id='t1';
         INSERT INTO local_track_external_identities
         (local_track_id,provider,release_mbid,release_track_mbid,recording_mbid,decision_source,selected_at)
         VALUES ('t1','musicbrainz','edition-long','edition-long-1','rec-opener','manual',1000),
                ('t2','musicbrainz','edition-long','edition-long-2','rec-closer','manual',1000);",
    )
    .await;
    let store = SqliteIdentifyStore::new(
        fixture.runtime.db().clone(),
        Arc::new(ManualClock::at(1_790_000_000_000)),
    );
    let keep = |release| {
        store
            .save_release(&release, Lane::Foreground)
            .expect("release is kept");
    };
    keep(release_document(
        "edition-long",
        "rg1",
        "First Light",
        "Aurora",
        &["Opener", "Closer", "Gone"],
        &[],
    ));
    keep(release_document(
        "edition-short",
        "rg1",
        "Second Dawn",
        "Aurora",
        &["Single"],
        &[],
    ));

    let auth = AuthRig::new("missing-album-copies").await;
    let shared = deps(&auth, fixture.runtime.db(), None);
    let router = || app(shared.clone(), Some(ADA));
    let url = "/api/v3/library/albums?missing_tracks=true&limit=1";
    let (status, before) = get(router(), url).await;
    assert_eq!(status, StatusCode::OK, "{before}");
    assert_eq!(
        before["total"], 1,
        "only al1's edition is on file: {before}"
    );
    keep(release_document(
        "edition-peak",
        "rg2",
        "Lone Peak",
        "Boreal",
        &["Peak", "Encore"],
        &[(2, " DVD-Video "), (3, "DVD-Audio")],
    ));

    // The request that meets the new document waits for the pass it starts.
    let (status, first) = get(router(), url).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["total"], 2, "the new document counts: {first}");
    assert_eq!(first["items"][0]["id"], "al1", "{first}");
    assert_eq!(first["items"][0]["unowned_count"], 1, "{first}");
    let cursor = first["next"].as_str().expect("next copy");
    let (status, second) = get(router(), &format!("{url}&after={cursor}")).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["items"][0]["id"], "al3", "{second}");
    assert_eq!(second["items"][0]["unowned_count"], 2, "{second}");
    let (_, by_offset) = get(router(), &format!("{url}&offset=1")).await;
    assert_eq!(by_offset["items"], second["items"], "{by_offset}");
    let (_, filtered) = get(router(), &format!("{url}&formats=mp3")).await;
    assert_eq!(filtered["total"], 0, "{filtered}");
    let (_, letters) = get(
        router(),
        "/api/v3/library/albums/letters?missing_tracks=true",
    )
    .await;
    assert_eq!(
        sorted_ids(&letters["letters"], "key"),
        ["F", "L"],
        "{letters}"
    );
}

/// An unconfirmed guess names a release the files may not be: the
/// missing-tracks filter never lists it, whatever that release lacks.
#[tokio::test]
async fn missing_albums_leave_out_a_guessed_edition() {
    use droppedneedle_kernel::{db::Lane, test_support::ManualClock};
    use droppedneedle_library::identify::sqlite::SqliteIdentifyStore;

    let fixture = sqlite_fixture().await;
    seed(
        &fixture,
        "UPDATE local_album_external_identities SET release_mbid='edition-long' WHERE local_album_id='al1';
         INSERT INTO local_album_external_identities
         (local_album_id,provider,release_group_mbid,release_mbid,decision_source,selected_at)
         VALUES ('al3','musicbrainz','rg2','edition-peak','automatic',1000);
         INSERT INTO library_album_match_state (local_album_id, state, reason_code, updated_at)
         VALUES ('al3', 'unconfirmed', 'UNCONFIRMED_MATCH', 1000);",
    )
    .await;
    let store = SqliteIdentifyStore::new(
        fixture.runtime.db().clone(),
        Arc::new(ManualClock::at(1_790_000_000_000)),
    );
    for release in [
        release_document(
            "edition-long",
            "rg1",
            "First Light",
            "Aurora",
            &["Opener", "Closer", "Gone"],
            &[],
        ),
        release_document(
            "edition-peak",
            "rg2",
            "Lone Peak",
            "Boreal",
            &["Peak", "Encore"],
            &[],
        ),
    ] {
        store
            .save_release(&release, Lane::Foreground)
            .expect("release is kept");
    }
    let auth = AuthRig::new("missing-album-guess").await;
    let (status, listed) = get(
        app(deps(&auth, fixture.runtime.db(), None), Some(ADA)),
        "/api/v3/library/albums?missing_tracks=true",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(sorted_ids(&listed["items"], "id"), ["al1"], "{listed}");
}

/// A copy's count on the missing-tracks list is its album page's: the
/// edition plan's `unowned_count`, for a copy whose files all sit on
/// tracks and for one whose files the plan scores, with a file that is
/// another version of a track and a video disc.
#[tokio::test]
async fn missing_tracks_count_is_the_album_pages() {
    use droppedneedle_kernel::db::Lane;

    let app = TestApp::start("missing-tracks-pin").await;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    app.seed(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) VALUES \
         ('mp-a1', 'Aurora', 'aurora', 'group', 1000, 1000), \
         ('mp-a2', 'Boreal', 'boreal', 'person', 1000, 1000);
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_name, album_artist_name_folded, album_artist_id, year, grouping_source, \
         created_at, updated_at) VALUES \
         ('mp-scored', 'r1', 'mp1', 'First Light', 'first light', 'Aurora', 'aurora', 'mp-a1', 1994, 'automatic', 1000, 1000), \
         ('mp-placed', 'r1', 'mp2', 'Lone Peak', 'lone peak', 'Boreal', 'boreal', 'mp-a2', 1995, 'automatic', 1000, 1000);
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, \
         file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, artist_name, artist_name_folded, \
         album_title, album_title_folded, album_artist_name, album_artist_name_folded, \
         disc_number, track_number, year, duration_seconds, duration_measured, file_format, availability, \
         ingest_source, imported_at, membership_source) VALUES \
         ('mp-s1', 'mp-scored', 'r1', '/m/s1.flac', 's1.flac', 'hs1', 4000000, 1, 'ss1', 'Opener', 'opener', \
          'Aurora', 'aurora', 'First Light', 'first light', 'Aurora', 'aurora', 1, 1, 1994, 200.0, 1, 'flac', 'indexed', 'scan', 1000.0, 'automatic'), \
         ('mp-s2', 'mp-scored', 'r1', '/m/s2.flac', 's2.flac', 'hs2', 4000000, 1, 'ss2', 'Closer', 'closer', \
          'Aurora', 'aurora', 'First Light', 'first light', 'Aurora', 'aurora', 1, 2, 1994, 200.0, 1, 'flac', 'indexed', 'scan', 1000.0, 'automatic'), \
         ('mp-s4', 'mp-scored', 'r1', '/m/s4.flac', 's4.flac', 'hs4', 4000000, 1, 'ss4', 'Gone', 'gone', \
          'Aurora', 'aurora', 'First Light', 'first light', 'Aurora', 'aurora', 1, 9, 1994, 290.0, 1, 'flac', 'indexed', 'scan', 1000.0, 'automatic'), \
         ('mp-p1', 'mp-placed', 'r1', '/m/p1.flac', 'p1.flac', 'hp1', 4000000, 1, 'sp1', 'Peak', 'peak', \
          'Boreal', 'boreal', 'Lone Peak', 'lone peak', 'Boreal', 'boreal', 1, 1, 1995, 200.0, 1, 'flac', 'indexed', 'scan', 1000.0, 'automatic'), \
         ('mp-p2', 'mp-placed', 'r1', '/m/p2.flac', 'p2.flac', 'hp2', 4000000, 1, 'sp2', 'Encore', 'encore', \
          'Boreal', 'boreal', 'Lone Peak', 'lone peak', 'Boreal', 'boreal', 1, 2, 1995, 200.0, 1, 'flac', 'indexed', 'scan', 1000.0, 'automatic');
         INSERT INTO local_album_external_identities \
         (local_album_id, provider, release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
         ('mp-scored', 'musicbrainz', 'mp-rg1', 'mp-long', 'manual', 1000), \
         ('mp-placed', 'musicbrainz', 'mp-rg2', 'mp-peak', 'manual', 1000);
         INSERT INTO local_track_external_identities \
         (local_track_id, provider, release_mbid, release_track_mbid, recording_mbid, decision_source, selected_at) VALUES \
         ('mp-s1', 'musicbrainz', 'mp-long', 'mp-long-1', 'mp-long-rec-1', 'manual', 1000), \
         ('mp-p1', 'musicbrainz', 'mp-peak', 'mp-peak-1', 'mp-peak-rec-1', 'manual', 1000), \
         ('mp-p2', 'musicbrainz', 'mp-peak', 'mp-peak-2', 'mp-peak-rec-2', 'manual', 1000);",
    )
    .await;
    let store = &app.state().library.identify_store;
    for release in [
        release_document(
            "mp-long",
            "mp-rg1",
            "First Light",
            "Aurora",
            &["Opener", "Closer", "Middle", "Gone"],
            &[(2, "DVD-Video")],
        ),
        release_document(
            "mp-peak",
            "mp-rg2",
            "Lone Peak",
            "Boreal",
            &["Peak", "Encore", "Summit"],
            &[],
        ),
    ] {
        store
            .save_release(&release, Lane::Foreground)
            .expect("release is kept");
    }

    let (status, list) = app
        .call(
            "GET",
            "/api/v3/library/albums?missing_tracks=true",
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let listed: HashMap<&str, &Value> = list["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|album| (album["id"].as_str().expect("id"), &album["unowned_count"]))
        .collect();
    for album in ["mp-scored", "mp-placed"] {
        let (status, plan) = app
            .call(
                "GET",
                &format!("/api/v3/library/albums/{album}/edition/plan"),
                &headers,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{plan}");
        assert_eq!(plan["unowned_count"], 1, "{album}: {plan}");
        assert_eq!(
            listed.get(album),
            Some(&&plan["unowned_count"]),
            "{album}: {list}"
        );
        if album == "mp-scored" {
            assert_eq!(
                (&plan["missing_count"], &plan["other_version_count"]),
                (&serde_json::json!(2), &serde_json::json!(1)),
                "the video disc is not missing, Gone is another version: {plan}"
            );
        }
    }
    app.stop().await;
}

/// The store reads the seeded catalog back: album lists with their counts,
/// identity and filters, sorts and the release group lookup, an album's
/// tracks and copies, artist scopes and credits, track filters and stats,
/// genres, decades and suggestion pools, favourites, and the ALAC name.
#[tokio::test]
async fn the_seeded_catalog_reads_back() {
    let fixture = sqlite_fixture().await;

    // Albums: streamable counts, identity and filters.
    let filter = AlbumFilter::default();
    let (albums, total) = fixture
        .catalog
        .list_albums(
            &LibraryView::everything(),
            &filter,
            AlbumSort::Name,
            false,
            50,
            &After::default(),
        )
        .await
        .map(|page| (page.items, page.total))
        .expect("albums list");
    assert_eq!(total, 3, "albums");
    let first = albums
        .iter()
        .find(|album| album.id == "al1")
        .expect("al1 listed");
    assert_eq!(first.track_count, 2, "al1");
    assert_eq!(first.total_duration_seconds, 400.0, "al1");
    assert_eq!(first.total_size_bytes, 8_000_000, "al1");
    assert_eq!(first.format.as_deref(), Some("flac"), "al1");
    assert_eq!(first.release_group_mbid.as_deref(), Some("rg1"), "al1");
    assert_eq!(first.artist_mbid.as_deref(), Some("m1"), "al1");
    assert!(first.linked, "al1");
    assert!(first.cover_available, "al1");
    let second = albums
        .iter()
        .find(|album| album.id == "al2")
        .expect("al2 listed");
    assert_eq!(second.track_count, 1, "al2");
    assert!(!second.linked, "al2");

    assert!(
        fixture
            .catalog
            .get_album("nope")
            .await
            .expect("lookup runs")
            .is_none(),
        "unknown album"
    );

    for (filter, want, case) in [
        (
            AlbumFilter {
                q: Some("peak".to_owned()),
                ..Default::default()
            },
            1,
            "q filter",
        ),
        (
            AlbumFilter {
                decade: Some(1990),
                ..Default::default()
            },
            2,
            "decade filter",
        ),
        (
            AlbumFilter {
                artist_id: Some("a1".to_owned()),
                ..Default::default()
            },
            2,
            "artist filter",
        ),
    ] {
        let (_, total) = fixture
            .catalog
            .list_albums(
                &LibraryView::everything(),
                &filter,
                AlbumSort::Name,
                false,
                50,
                &After::default(),
            )
            .await
            .map(|page| (page.items, page.total))
            .expect(case);
        assert_eq!(total, want, "{case}");
    }

    // The artist sort, both ways, and the release group lookup.
    let filter = AlbumFilter::default();
    let (albums, _) = fixture
        .catalog
        .list_albums(
            &LibraryView::everything(),
            &filter,
            AlbumSort::Artist,
            false,
            50,
            &After::default(),
        )
        .await
        .map(|page| (page.items, page.total))
        .expect("artist sort");
    assert_eq!(
        albums
            .iter()
            .map(|album| album.id.as_str())
            .collect::<Vec<_>>(),
        ["al1", "al2", "al3"],
        "artist sort"
    );
    let (albums, _) = fixture
        .catalog
        .list_albums(
            &LibraryView::everything(),
            &filter,
            AlbumSort::Artist,
            true,
            50,
            &After::default(),
        )
        .await
        .map(|page| (page.items, page.total))
        .expect("artist sort desc");
    assert_eq!(
        albums
            .iter()
            .map(|album| album.id.as_str())
            .collect::<Vec<_>>(),
        ["al3", "al2", "al1"],
        "artist sort desc"
    );

    let found = fixture
        .catalog
        .get_album_by_release_group("rg1")
        .await
        .expect("lookup runs")
        .expect("rg1 resolves");
    assert_eq!(found.id, "al1", "release group lookup");
    assert!(
        fixture
            .catalog
            .get_album_by_release_group("nope")
            .await
            .expect("lookup runs")
            .is_none(),
        "unknown release group"
    );

    // An album's tracks and its copies.
    let (tracks, total) = fixture
        .catalog
        .album_tracks("al1", 50, 0)
        .await
        .expect("tracks list");
    assert_eq!(total, 2, "album tracks");
    assert_eq!(
        tracks
            .iter()
            .map(|track| track.id.as_str())
            .collect::<Vec<_>>(),
        ["t1", "t2"],
        "album tracks"
    );
    let copies = fixture
        .catalog
        .album_copies("al1")
        .await
        .expect("copies list");
    assert!(copies.is_empty(), "al1 copies: al4 has no files");
    let copies = fixture
        .catalog
        .album_copies("al2")
        .await
        .expect("copies list");
    assert!(copies.is_empty(), "al2 copies");

    // Artists: scopes and credits. Every credited artist is listed; the
    // retired row and the migration's uncredited Various/Unknown sentinels
    // stay out.
    let (artists, total, led, contributors) = fixture
        .catalog
        .list_artists(
            &LibraryView::everything(),
            ArtistScope::All,
            None,
            ArtistSort::Name,
            false,
            50,
            0,
        )
        .await
        .expect("artists list");
    assert_eq!((total, led, contributors), (3, 2, 1), "artists");
    assert!(!artists.iter().any(|artist| artist.id == "ax"), "artists");

    let (scoped, total, _, _) = fixture
        .catalog
        .list_artists(
            &LibraryView::everything(),
            ArtistScope::Contributors,
            None,
            ArtistSort::Name,
            false,
            50,
            0,
        )
        .await
        .expect("contributors list");
    assert_eq!(total, 1, "contributors");
    assert_eq!(scoped[0].id, "a3", "contributors");

    let a1 = fixture
        .catalog
        .get_artist(&LibraryView::everything(), "a1")
        .await
        .expect("lookup runs")
        .expect("a1 found");
    // al4 has no files, so it is not counted as one of a1's albums.
    assert_eq!(
        (
            a1.album_count,
            a1.track_count,
            a1.led_track_count,
            a1.appearance_album_count
        ),
        (2, 3, 3, 0),
        "a1"
    );
    assert_eq!(a1.artist_mbid.as_deref(), Some("m1"), "a1");

    let a3 = fixture
        .catalog
        .get_artist(&LibraryView::everything(), "a3")
        .await
        .expect("lookup runs")
        .expect("a3 found");
    assert_eq!(
        (
            a3.album_count,
            a3.track_count,
            a3.led_track_count,
            a3.appearance_album_count,
            a3.appearance_track_count
        ),
        (0, 1, 0, 1, 1),
        "a3"
    );

    let (led_albums, total) = fixture
        .catalog
        .led_albums(&LibraryView::everything(), "a1", 50, &After::default())
        .await
        .map(|page| (page.items, page.total))
        .expect("led list");
    assert_eq!(total, 2, "led albums");
    assert_eq!(led_albums[0].id, "al1", "led albums");

    let (appearances, total) = fixture
        .catalog
        .artist_appearances(&LibraryView::everything(), "a3", 50, &After::default())
        .await
        .map(|page| (page.items, page.total))
        .expect("appearances list");
    assert_eq!(total, 1, "appearances");
    assert_eq!(appearances[0].id, "al3", "appearances");

    // Tracks: filters and stats.
    let filter = TrackFilter {
        q: Some("single".to_owned()),
        ..Default::default()
    };
    let (tracks, total) = fixture
        .catalog
        .list_tracks(
            &LibraryView::everything(),
            &filter,
            TrackSort::Title,
            false,
            50,
            &After::default(),
        )
        .await
        .map(|page| (page.items, page.total))
        .expect("q filter");
    assert_eq!(total, 1, "track q filter");
    assert_eq!(tracks[0].id, "t4", "track q filter");
    assert_eq!(tracks[0].genre.as_deref(), Some("Jazz"), "track q filter");

    let filter = TrackFilter {
        genre: Some("Rock".to_owned()),
        ..Default::default()
    };
    let (_, total) = fixture
        .catalog
        .list_tracks(
            &LibraryView::everything(),
            &filter,
            TrackSort::Title,
            false,
            50,
            &After::default(),
        )
        .await
        .map(|page| (page.items, page.total))
        .expect("genre filter");
    assert_eq!(total, 2, "track genre filter");

    let filter = TrackFilter {
        artist_id: Some("a3".to_owned()),
        ..Default::default()
    };
    let (tracks, total) = fixture
        .catalog
        .list_tracks(
            &LibraryView::everything(),
            &filter,
            TrackSort::Title,
            false,
            50,
            &After::default(),
        )
        .await
        .map(|page| (page.items, page.total))
        .expect("artist filter");
    assert_eq!(total, 1, "track artist filter");
    assert_eq!(tracks[0].id, "t6", "track artist filter");

    assert!(
        fixture
            .catalog
            .get_track("t3")
            .await
            .expect("lookup runs")
            .is_none(),
        "a missing track"
    );

    let stats = fixture
        .catalog
        .stats(&LibraryView::everything())
        .await
        .expect("stats read");
    assert_eq!(
        (stats.total_albums, stats.total_artists, stats.total_tracks),
        (3, 3, 4),
        "the Artists card counts what the Artists page lists, not uncredited rows"
    );
    assert_eq!(stats.total_size_bytes, 16_000_000, "stats");
    assert_eq!(stats.format_breakdown.get("flac"), Some(&3), "stats");
    assert_eq!(stats.format_breakdown.get("mp3"), Some(&1), "stats");

    // Genres and decades.
    let genres = fixture
        .catalog
        .genres(&LibraryView::everything())
        .await
        .expect("genres list");
    assert_eq!(genres.len(), 2, "genres");
    assert_eq!(genres[0].folded_name, "rock", "genres");
    assert_eq!(
        (genres[0].track_count, genres[0].album_count),
        (2, 1),
        "genres"
    );

    let decades = fixture
        .catalog
        .decades(&LibraryView::everything())
        .await
        .expect("decades list");
    assert_eq!(decades.len(), 2, "decades");
    assert_eq!(decades[0].cover_album_id.as_deref(), Some("al1"));
    assert_eq!(decades[1].cover_album_id, None);
    assert_eq!(
        (decades[0].decade, decades[0].album_count),
        (1990, 2),
        "decades"
    );
    assert_eq!(
        (decades[1].decade, decades[1].album_count),
        (2000, 1),
        "decades"
    );

    // Favourites.
    let ids = ["al1".to_owned(), "al2".to_owned()];
    let marked = fixture
        .catalog
        .filter_favorites("u1", "album", &ids)
        .await
        .expect("filter runs");
    assert_eq!(
        marked,
        std::collections::HashSet::from(["al1".to_owned()]),
        "favourites"
    );
    let counts = fixture
        .catalog
        .favorite_counts(&server_of("u1"))
        .await
        .expect("counts read");
    assert_eq!(counts, (1, 1, 1), "favourites");
    let counts = fixture
        .catalog
        .favorite_counts(&server_of("nobody"))
        .await
        .expect("counts read");
    assert_eq!(counts, (0, 0, 0), "no favourites");

    // A web player picks its transcode by this name: an MP4 file with a bit
    // depth is ALAC, and one without stays what it is. Last: it rewrites
    // t1 and t2.
    seed(
        &fixture,
        "UPDATE local_tracks SET file_format = 'm4a', bit_depth = 16 WHERE id = 't1'; \
         UPDATE local_tracks SET file_format = 'm4a' WHERE id = 't2'",
    )
    .await;
    let (tracks, _) = fixture
        .catalog
        .album_tracks("al1", 50, 0)
        .await
        .expect("tracks list");
    assert_eq!(
        tracks
            .iter()
            .map(|track| track.format.as_str())
            .collect::<Vec<_>>(),
        ["alac", "m4a"],
        "alac"
    );
}

/// The album and artist pages over the seeded catalog: an album page
/// carries its row revision (what a stale Apply is refused by) and its
/// pending review, appearances answer by MusicBrainz id as by library id,
/// and albums tell how many tracks their edition has. Asking whether the
/// library holds something is no fault, so "no" is a 204.
#[tokio::test]
async fn album_and_artist_pages_answer_the_seeded_catalog() {
    let fixture = sqlite_fixture().await;
    let beside = AuthRig::new("reads-library").await;
    let deps = deps(
        &beside,
        fixture.runtime.db(),
        Some(Arc::new(scripted_lyrics())),
    );

    // A run of 404s gets a person banned by CrowdSec, so only an id that has
    // to exist answers one.
    for (path, want) in [
        ("artists/M3", StatusCode::OK),
        ("artists/no-such-artist", StatusCode::NO_CONTENT),
        ("albums/match/rg1", StatusCode::OK),
        ("albums/match/no-such-album", StatusCode::NO_CONTENT),
        ("tracks/t1/lyrics", StatusCode::OK),
        ("tracks/t2/lyrics", StatusCode::NO_CONTENT),
        ("tracks/no-such-track/lyrics", StatusCode::NOT_FOUND),
        ("albums/no-such-album/tracks", StatusCode::NOT_FOUND),
    ] {
        let path = format!("/api/v3/library/{path}");
        let (status, body) = get(app(deps.clone(), Some(ADA)), &path).await;
        assert_eq!(status, want, "{path}: {body}");
    }

    // Appearances by MusicBrainz id as by library id.
    let (status, by_id) = get(
        app(deps.clone(), Some(ADA)),
        "/api/v3/library/artists/a3/appearances",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{by_id}");
    assert_eq!(by_id["total"], 1, "{by_id}");
    let (status, by_mbid) = get(
        app(deps.clone(), Some(ADA)),
        "/api/v3/library/artists/M3/appearances",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{by_mbid}");
    assert_eq!(by_mbid, by_id, "appearances by MusicBrainz id");
    let (status, body) = get(
        app(deps.clone(), Some(ADA)),
        "/api/v3/library/artists/no-such-artist/appearances",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // A suggested track names its credited artist, so the player links it,
    // and carries its album's release group and whether its cover routes
    // answer 404, so a queue shows the cover the album shows.
    let (status, body) = get(app(deps.clone(), Some(ADA)), "/api/v3/library/suggestions").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let suggested = |id: &str| {
        body["items"]
            .as_array()
            .and_then(|items| items.iter().find(|item| item["track_id"] == id))
            .cloned()
            .unwrap_or_else(|| panic!("{id} suggested: {body}"))
    };
    let peak = suggested("t6");
    assert_eq!(peak["artist_id"], "a2", "{peak}");
    assert!(peak["release_group_mbid"].is_null(), "{peak}");
    assert_eq!(peak["art_missing"], true, "{peak}");
    let opener = suggested("t1");
    assert_eq!(opener["release_group_mbid"], "rg1", "{opener}");
    assert_eq!(opener["art_missing"], false, "{opener}");

    // An album page's revision and pending review.
    let uri = "/api/v3/library/albums/al2";
    let (status, body) = get(app(deps.clone(), Some(ADA)), uri).await;
    assert_eq!(status, 200, "album page");
    assert_eq!(body["row_revision"], 1, "album page");
    // Its seeded track joining moved it once.
    assert_eq!(body["listing_revision"], 1, "album page");
    assert!(body["pending_review_id"].is_null(), "album page");
    seed(
        &fixture,
        "UPDATE local_albums SET row_revision = 7 WHERE id = 'al2'; \
         INSERT INTO library_identify_reviews (id, local_album_id, reason_code, \
         candidates_json, state, created_at, updated_at) VALUES \
         ('done', 'al2', 'r', '[]', 'approved', 3, 3), \
         ('open', 'al2', 'r', '[]', 'pending', 2, 2)",
    )
    .await;
    let (_, body) = get(app(deps.clone(), Some(ADA)), uri).await;
    assert_eq!(body["row_revision"], 7, "album page after a write");
    assert_eq!(
        body["pending_review_id"], "open",
        "album page after a write"
    );

    // How many tracks an album's edition has: with no MusicBrainz release
    // held, from its files' tags; an album no tag tells about has none. The
    // list and the album agree.
    seed(
        &fixture,
        "INSERT INTO local_track_edition_tags (local_track_id, total_discs, total_tracks) \
         VALUES ('t1', 1, 12), ('t2', 1, 12)",
    )
    .await;
    let (status, page) = get(
        app(deps.clone(), Some(ADA)),
        "/api/v3/library/albums?limit=50",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let counts: Vec<(String, u64, Value)> = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|album| {
            (
                album["id"].as_str().unwrap().to_owned(),
                album["track_count"].as_u64().unwrap(),
                album["expected_track_count"].clone(),
            )
        })
        .filter(|(id, _, _)| id == "al1" || id == "al3")
        .collect();
    assert_eq!(
        counts,
        [
            ("al1".to_owned(), 2, serde_json::json!(12)),
            ("al3".to_owned(), 1, Value::Null)
        ],
        "edition track counts"
    );
    let (status, album) = get(app(deps, Some(ADA)), "/api/v3/library/albums/al1").await;
    assert_eq!(status, StatusCode::OK, "{album}");
    assert_eq!(
        album["expected_track_count"],
        serde_json::json!(12),
        "edition track count"
    );
}

/// One artist's albums, one of each kind the album rules tell apart: a live
/// album with files, one merged into it (with its own identity and an
/// indexed track), one whose only track is missing, one whose only track
/// is excluded, one with no tracks, and two copies of one release group,
/// the older without files. One track carries only the id in its tags, one
/// a match that differs from its tags.
const ALBUM_KINDS: &str = "INSERT INTO local_artists (id, display_name, folded_name, kind, \
    created_at, updated_at) VALUES ('ar-aurora', 'Aurora', 'aurora', 'group', 1, 1); \
    INSERT INTO local_artist_external_identities (local_artist_id, provider, provider_artist_id, \
    decision_source, selected_at) VALUES ('ar-aurora', 'musicbrainz', 'mb-aurora', 'manual', 1); \
    INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_name, \
    album_artist_name_folded, album_artist_id, year, grouping_source, created_at, updated_at) VALUES \
    ('al-live', 'root', 'k-live', 'Set Live', 'set live', 'Aurora', 'aurora', 'ar-aurora', 1994, 'automatic', 10, 10), \
    ('al-retired', 'root', 'k-retired', 'Set Retired', 'set retired', 'Aurora', 'aurora', 'ar-aurora', 1995, 'automatic', 20, 20), \
    ('al-missing', 'root', 'k-missing', 'Set Missing', 'set missing', 'Aurora', 'aurora', 'ar-aurora', 1996, 'automatic', 30, 30), \
    ('al-excluded', 'root', 'k-excluded', 'Set Excluded', 'set excluded', 'Aurora', 'aurora', 'ar-aurora', 1997, 'automatic', 40, 40), \
    ('al-empty', 'root', 'k-empty', 'Set Empty', 'set empty', 'Aurora', 'aurora', 'ar-aurora', 1998, 'automatic', 50, 50), \
    ('al-pair-a', 'root', 'k-pair-a', 'Set Pair', 'set pair', 'Aurora', 'aurora', 'ar-aurora', 1999, 'automatic', 60, 60), \
    ('al-pair-b', 'root', 'k-pair-b', 'Set Pair', 'set pair', 'Aurora', 'aurora', 'ar-aurora', 1999, 'automatic', 70, 70); \
    UPDATE local_albums SET retired_into_album_id = 'al-live' WHERE id = 'al-retired'; \
    INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) \
    SELECT id, 0, 'ar-aurora', 'main' FROM local_albums WHERE id LIKE 'al-%'; \
    INSERT INTO local_album_external_identities (local_album_id, provider, release_group_mbid, \
    decision_source, selected_at) VALUES ('al-live', 'musicbrainz', 'rg-live', 'manual', 1), \
    ('al-retired', 'musicbrainz', 'rg-retired', 'manual', 1), \
    ('al-missing', 'musicbrainz', 'rg-missing', 'manual', 1), \
    ('al-excluded', 'musicbrainz', 'rg-excluded', 'manual', 1), \
    ('al-empty', 'musicbrainz', 'rg-empty', 'manual', 1), \
    ('al-pair-a', 'musicbrainz', 'rg-pair', 'manual', 1), \
    ('al-pair-b', 'musicbrainz', 'rg-pair', 'manual', 1); \
    INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, \
    file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, artist_name, \
    artist_name_folded, album_title, album_title_folded, album_artist_name, \
    album_artist_name_folded, track_number, duration_seconds, file_format, availability, \
    embedded_recording_mbid, ingest_source, imported_at, membership_source) VALUES \
    ('tk-matched', 'al-live', 'root', '/m/1.flac', '1.flac', 'h1', 1000, 1, 's1', 'Matched', 'matched', \
     'Aurora', 'aurora', 'Set Live', 'set live', 'Aurora', 'aurora', 1, 200.0, 'flac', 'indexed', \
     '9b2c4f10-0000-4000-8000-0000000000a3', 'scan', 1, 'automatic'), \
    ('tk-tagged', 'al-live', 'root', '/m/2.flac', '2.flac', 'h2', 1000, 1, 's2', 'Tagged', 'tagged', \
     'Aurora', 'aurora', 'Set Live', 'set live', 'Aurora', 'aurora', 2, 200.0, 'flac', 'indexed', \
     '9b2c4f10-0000-4000-8000-0000000000a2', 'scan', 1, 'automatic'), \
    ('tk-retired', 'al-retired', 'root', '/m/3.flac', '3.flac', 'h3', 1000, 1, 's3', 'Old', 'old', \
     'Aurora', 'aurora', 'Set Retired', 'set retired', 'Aurora', 'aurora', 1, 200.0, 'flac', 'indexed', \
     NULL, 'scan', 1, 'automatic'), \
    ('tk-missing', 'al-missing', 'root', '/m/4.flac', '4.flac', 'h4', 1000, 1, 's4', 'Gone', 'gone', \
     'Aurora', 'aurora', 'Set Missing', 'set missing', 'Aurora', 'aurora', 1, 200.0, 'flac', 'missing', \
     NULL, 'scan', 1, 'automatic'), \
    ('tk-excluded', 'al-excluded', 'root', '/m/5.flac', '5.flac', 'h5', 1000, 1, 's5', 'Out', 'out', \
     'Aurora', 'aurora', 'Set Excluded', 'set excluded', 'Aurora', 'aurora', 1, 200.0, 'flac', 'excluded', \
     NULL, 'scan', 1, 'automatic'), \
    ('tk-pair', 'al-pair-b', 'root', '/m/6.flac', '6.flac', 'h6', 1000, 1, 's6', 'Kept', 'kept', \
     'Aurora', 'aurora', 'Set Pair', 'set pair', 'Aurora', 'aurora', 1, 200.0, 'flac', 'indexed', \
     NULL, 'scan', 1, 'automatic'); \
    INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
    SELECT id, 0, 'ar-aurora', 'main' FROM local_tracks WHERE id LIKE 'tk-%'; \
    INSERT INTO local_track_external_identities (local_track_id, provider, recording_mbid, \
    decision_source, selected_at) VALUES ('tk-matched', 'musicbrainz', '9b2c4f10-0000-4000-8000-0000000000a1', 'manual', 1); \
    INSERT INTO acquire_new_release_feed (release_group_mbid_lower, release_group_mbid, artist_mbid_lower, \
    artist_name, title, first_release_date, discovered_at) \
    SELECT release_group_mbid, release_group_mbid, 'mb-aurora', 'Aurora', release_group_mbid, \
    date('now'), 1 FROM local_album_external_identities GROUP BY release_group_mbid;";

/// Ids of a JSON list of objects, under `key`, sorted.
fn sorted_ids(items: &Value, key: &str) -> Vec<String> {
    let mut ids: Vec<String> = items
        .as_array()
        .unwrap_or_else(|| panic!("a list: {items}"))
        .iter()
        .map(|item| item[key].as_str().expect("an id").to_owned())
        .collect();
    ids.sort();
    ids
}

/// A merged album appears nowhere and its id answers for the survivor; an
/// album without files is left off the web lists, counts as owned nowhere
/// and never reaches a player app; a track's recording id is its
/// match's, else its tags'.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_album_set_everywhere() {
    use crate::common::compat::{CompatApp, PLAYER, named, rest};

    let rig = CompatApp::unscanned("reads-library-album-set").await;
    rig.app.seed(ALBUM_KINDS).await;
    let player_id: String = rig
        .app
        .db()
        .query_row(
            "SELECT id FROM auth_users WHERE username = ?1",
            [PLAYER],
            |row| row.get(0),
        )
        .expect("player row");
    rig.app
        .seed_with(
            "INSERT INTO acquire_followed_artists (user_id, artist_mbid, artist_mbid_lower, \
             artist_name, followed_at, updated_at) VALUES (?1, 'mb-aurora', 'mb-aurora', \
             'Aurora', 1, 1)",
            [&player_id],
        )
        .await;
    let (status, login) = rig
        .app
        .call(
            "POST",
            "/api/v3/auth/login",
            &[],
            Some(serde_json::json!({
                "username": PLAYER,
                "password": format!("{PLAYER}-password-1234"),
                "transport": "bearer",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{login}");
    let bearer = format!("Bearer {}", login["token"].as_str().expect("token"));
    let native = [("authorization", bearer.as_str())];
    let auth = rig.subsonic_auth("album-set");
    let subsonic = |call: &str| rest(call, &auth);

    // The web list: every live album with files.
    let (status, page) = rig
        .app
        .call("GET", "/api/v3/library/albums?limit=200", &native, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(sorted_ids(&page["items"], "id"), ["al-live", "al-pair-b"]);
    assert_eq!(page["total"], 2, "{page}");

    // Check albums and the Favourites count read the same list rule.
    rig.app
        .seed(format!(
            "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
             updated_at) VALUES ('al-missing', 'unconfirmed', 'CLOSE_CALL', 1), \
             ('al-live', 'unconfirmed', 'CLOSE_CALL', 1); \
             INSERT INTO library_album_looks_wrong (local_album_id, user_id, created_at) \
             VALUES ('al-excluded', '{player_id}', 1); \
             INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
             VALUES ('{player_id}', 'album', 'al-missing', 1), \
             ('{player_id}', 'album', 'al-live', 1);"
        ))
        .await;
    let (status, stats) = rig
        .app
        .call("GET", "/api/v3/library/stats", &native, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    assert_eq!(
        (
            &stats["guess_count"],
            &stats["looks_wrong_count"],
            &stats["check_count"],
            &stats["favorite_albums"],
        ),
        (
            &Value::from(1),
            &Value::from(0),
            &Value::from(1),
            &Value::from(1)
        ),
        "{stats}"
    );
    for (state, listed) in [("unconfirmed", vec!["al-live"]), ("looks_wrong", vec![])] {
        let (status, waiting) = rig
            .app
            .call(
                "GET",
                &format!("/api/v3/library/unconfirmed?state={state}"),
                &native,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{waiting}");
        assert_eq!(sorted_ids(&waiting["items"], "album_id"), listed, "{state}");
    }

    // A merged album's id answers for the album it merged into.
    let (status, album) = rig
        .app
        .call("GET", "/api/v3/library/albums/al-retired", &native, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{album}");
    assert_eq!(album["id"], "al-live", "{album}");
    let (status, tracks) = rig
        .app
        .call(
            "GET",
            "/api/v3/library/albums/match/al-retired",
            &native,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{tracks}");
    assert_eq!(
        sorted_ids(&tracks["items"], "id"),
        ["tk-matched", "tk-tagged"]
    );
    // A track left on a merged album is not searched, listed or returned.
    let (status, found) = rig
        .app
        .call("GET", "/api/v3/library/tracks?q=old", &native, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{found}");
    assert_eq!(found["total"], 0, "{found}");
    let (status, listed) = rig
        .app
        .call("GET", "/api/v3/library/tracks?limit=200", &native, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(
        sorted_ids(&listed["items"], "id"),
        ["tk-matched", "tk-pair", "tk-tagged"]
    );

    // The status of a group held only by a copy without files names that
    // copy, not in library, so its album page still reaches it.
    let (status, held) = rig
        .app
        .call(
            "GET",
            "/api/v3/library/albums/rg-missing/status",
            &native,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{held}");
    assert_eq!(
        (&held["album_id"], &held["in_library"]),
        (&Value::from("al-missing"), &Value::from(false)),
        "{held}"
    );

    // A release group answers with the copy that has files.
    let (status, tracks) = rig
        .app
        .call("GET", "/api/v3/library/albums/match/rg-pair", &native, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{tracks}");
    assert_eq!(sorted_ids(&tracks["items"], "id"), ["tk-pair"]);

    // A track's recording id: its match's, else its tags'.
    let (status, tracks) = rig
        .app
        .call(
            "GET",
            "/api/v3/library/albums/al-live/tracks",
            &native,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{tracks}");
    assert_eq!(
        named(&tracks["items"], "id", "tk-matched")["recording_mbid"],
        "9b2c4f10-0000-4000-8000-0000000000a1"
    );
    assert_eq!(
        named(&tracks["items"], "id", "tk-tagged")["recording_mbid"],
        "9b2c4f10-0000-4000-8000-0000000000a2"
    );

    // Owned: the library half of search, membership and follows.
    let (status, found) = rig
        .app
        .call("GET", "/api/v3/search?q=set&buckets=albums", &native, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{found}");
    let library_hits: Vec<Value> = found["albums"]
        .as_array()
        .expect("album hits")
        .iter()
        .filter(|hit| hit["id"].is_string())
        .cloned()
        .collect();
    assert_eq!(
        sorted_ids(&Value::Array(library_hits), "id"),
        ["al-live", "al-pair-b"]
    );
    let (status, membership) = rig
        .app
        .call(
            "POST",
            "/api/v3/library/membership",
            &native,
            Some(serde_json::json!({"album_ids": [
                "rg-live", "rg-retired", "rg-missing", "rg-excluded", "rg-empty", "rg-pair"
            ]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{membership}");
    assert_eq!(
        membership["owned_ids"],
        serde_json::json!(["rg-live", "rg-pair"])
    );
    let not_owned = ["rg-empty", "rg-excluded", "rg-missing", "rg-retired"];
    let (status, releases) = rig
        .app
        .call(
            "GET",
            "/api/v3/following/new-releases/recent?days=365&limit=50&include_owned=false",
            &native,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{releases}");
    assert_eq!(
        sorted_ids(&releases["items"], "release_group_mbid"),
        not_owned
    );
    // New from your artists lists the follow's releases owned or not, and
    // marks owned exactly the albums the library owns.
    let (status, listed) = rig
        .app
        .call("GET", "/api/v3/discover/new-releases", &native, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let mut marked: Vec<String> = listed["items"]
        .as_array()
        .expect("a list")
        .iter()
        .filter(|row| row["album"]["in_library"] == true)
        .map(|row| {
            row["album"]["musicbrainz_id"]
                .as_str()
                .expect("an id")
                .to_owned()
        })
        .collect();
    marked.sort();
    assert_eq!(marked, ["rg-live", "rg-pair"], "{listed}");

    // Player apps: owned albums only, listed, by id and in artist counts.
    let subsonic_json = |body: Vec<u8>| -> Value {
        let json: Value = serde_json::from_slice(&body).expect("json answer");
        json["subsonic-response"].clone()
    };
    let (status, _, body) = rig
        .app
        .raw(
            "GET",
            &subsonic("getAlbumList2?type=alphabeticalByName&size=500"),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        sorted_ids(&subsonic_json(body)["albumList2"]["album"], "id"),
        ["al-al-live", "al-al-pair-b"]
    );
    for id in ["al-al-empty", "al-al-pair-a"] {
        let (_, _, body) = rig
            .app
            .raw("GET", &subsonic(&format!("getAlbum?id={id}")), &[], None)
            .await;
        let answer = subsonic_json(body);
        assert_eq!(answer["error"]["code"], 70, "{id}: {answer}");
    }
    let (_, _, body) = rig
        .app
        .raw("GET", &subsonic("getAlbum?id=al-al-live"), &[], None)
        .await;
    let album = subsonic_json(body);
    let songs = &album["album"]["song"];
    assert_eq!(
        named(songs, "id", "tr-tk-matched")["musicBrainzId"],
        "9b2c4f10-0000-4000-8000-0000000000a1"
    );
    assert_eq!(
        named(songs, "id", "tr-tk-tagged")["musicBrainzId"],
        "9b2c4f10-0000-4000-8000-0000000000a2"
    );
    let (_, _, body) = rig.app.raw("GET", &subsonic("getArtists"), &[], None).await;
    let artists = subsonic_json(body);
    let aurora = artists["artists"]["index"]
        .as_array()
        .expect("artist index")
        .iter()
        .flat_map(|index| index["artist"].as_array().cloned().unwrap_or_default())
        .find(|artist| artist["name"] == "Aurora")
        .unwrap_or_else(|| panic!("Aurora listed: {artists}"));
    assert_eq!(aurora["albumCount"], 2, "{aurora}");

    rig.stop().await;
}

/// An artist leading an album of its own who also appears on someone
/// else's is listed under both tabs, each filtered by its own count: the
/// led tracks for album artists, the appearances for contributors.
#[tokio::test]
async fn an_album_artist_who_appears_elsewhere_is_also_a_contributor() {
    let fixture = sqlite_fixture().await;
    seed(
        &fixture,
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) VALUES \
         ('a4', 'Atb', 'atb', 'person', 1700, 1700);
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_name, album_artist_name_folded, album_artist_id, year, \
         grouping_source, created_at, updated_at) VALUES \
         ('al5', 'r1', 'g5', 'Own One', 'own one', 'Atb', 'atb', 'a4', 2000, 'automatic', 1700, 1700), \
         ('al6', 'r1', 'g6', 'Guest Spots', 'guest spots', 'Boreal', 'boreal', 'a2', 2002, 'automatic', 1700, 1700);
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, \
         file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, artist_name, artist_name_folded, \
         album_title, album_title_folded, album_artist_name, album_artist_name_folded, \
         disc_number, track_number, year, duration_seconds, file_format, availability, \
         ingest_source, imported_at, membership_source) VALUES \
         ('t7', 'al5', 'r1', '/m/t7.flac', 't7.flac', 'h7', 4000000, 1, 's7', 'Own', 'own', \
          'Atb', 'atb', 'Own One', 'own one', 'Atb', 'atb', 1, 1, 2000, 200.0, 'flac', 'indexed', 'scan', 1700.0, 'automatic'), \
         ('t8', 'al6', 'r1', '/m/t8.flac', 't8.flac', 'h8', 4000000, 1, 's8', 'One', 'one', \
          'Boreal', 'boreal', 'Guest Spots', 'guest spots', 'Boreal', 'boreal', 1, 1, 2002, 200.0, 'flac', 'indexed', 'scan', 1700.0, 'automatic'), \
         ('t9', 'al6', 'r1', '/m/t9.flac', 't9.flac', 'h9', 4000000, 1, 's9', 'Two', 'two', \
          'Boreal', 'boreal', 'Guest Spots', 'guest spots', 'Boreal', 'boreal', 1, 2, 2002, 200.0, 'flac', 'indexed', 'scan', 1700.0, 'automatic'), \
         ('t10', 'al6', 'r1', '/m/t10.flac', 't10.flac', 'h10', 4000000, 1, 's10', 'Three', 'three', \
          'Boreal', 'boreal', 'Guest Spots', 'guest spots', 'Boreal', 'boreal', 1, 3, 2002, 200.0, 'flac', 'indexed', 'scan', 1700.0, 'automatic');
         INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) VALUES \
         ('t7', 0, 'a4', 'main'), \
         ('t8', 0, 'a2', 'main'), ('t8', 1, 'a4', 'guest'), \
         ('t9', 0, 'a2', 'main'), ('t9', 1, 'a4', 'guest'), \
         ('t10', 0, 'a2', 'main'), ('t10', 1, 'a4', 'guest');
         INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) VALUES \
         ('al5', 0, 'a4', 'main'), ('al6', 0, 'a2', 'main');",
    )
    .await;
    let beside = AuthRig::new("reads-library-contributors").await;
    let app = || app(deps(&beside, fixture.runtime.db(), None), Some(ADA));

    for (query, want, totals) in [
        ("scope=album_artists", vec!["a1", "a2", "a4"], (3, 2)),
        ("scope=contributors", vec!["a3", "a4"], (3, 2)),
        ("scope=album_artists&min_tracks=2", vec!["a1", "a2"], (2, 1)),
        ("scope=contributors&min_tracks=2", vec!["a4"], (2, 1)),
        // Boreal leads four tracks; Atb leads one and appears on three.
        ("scope=album_artists&min_tracks=4", vec!["a2"], (1, 0)),
        ("scope=contributors&min_tracks=4", vec![], (1, 0)),
    ] {
        let (status, page) = get(app(), &format!("/api/v3/library/artists?{query}")).await;
        assert_eq!(status, StatusCode::OK, "{query}: {page}");
        assert_eq!(sorted_ids(&page["items"], "id"), want, "{query}");
        assert_eq!(page["total"], serde_json::json!(want.len()), "{query}");
        assert_eq!(
            (&page["album_artist_total"], &page["contributor_total"]),
            (&serde_json::json!(totals.0), &serde_json::json!(totals.1)),
            "{query}"
        );
    }
}

/// Run `sql` on the fixture's database as one write.
/// The album list keeps albums in some formats, or hides them, and drops
/// albums with fewer tracks than asked; the format filter's counts cover
/// the whole list. The artist list drops artists with fewer tracks, in
/// every scope and in the scope totals alike.
#[tokio::test]
async fn lists_filter_by_formats_and_minimum_tracks() {
    let fixture = sqlite_fixture().await;
    let beside = AuthRig::new("reads-library").await;
    let app = || app(deps(&beside, fixture.runtime.db(), None), Some(ADA));
    let ids = |page: &Value| sorted_ids(&page["items"], "id");

    for (query, want) in [
        ("min_tracks=2", vec!["al1"]),
        ("formats=MP3", vec!["al2"]),
        ("formats=flac,mp3", vec!["al1", "al2", "al3"]),
        ("formats=flac&format_mode=without", vec!["al2"]),
        ("formats=flac&min_tracks=2", vec!["al1"]),
        ("format=mp3", vec!["al2"]),
    ] {
        let (status, page) = get(app(), &format!("/api/v3/library/albums?{query}")).await;
        assert_eq!(status, StatusCode::OK, "{query}: {page}");
        assert_eq!(ids(&page), want, "{query}");
        assert_eq!(page["total"], serde_json::json!(want.len()), "{query}");
    }
    let (status, _) = get(app(), "/api/v3/library/albums?format_mode=except").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, formats) = get(app(), "/api/v3/library/albums/formats").await;
    assert_eq!(status, StatusCode::OK, "{formats}");
    assert_eq!(
        formats["items"],
        serde_json::json!([
            {"format": "flac", "album_count": 2},
            {"format": "mp3", "album_count": 1}
        ])
    );

    // An artist passes the minimum when the count its card shows reaches
    // it: an album artist's tracks on the albums it leads, a contributor's
    // appearances. Each tab's total counts the same artists, in every
    // order.
    let reaching = |scope: &str, field: &str, min: u64| {
        let app = app();
        let scope = scope.to_owned();
        let field = field.to_owned();
        async move {
            let (status, page) = get(app, &format!("/api/v3/library/artists?scope={scope}")).await;
            assert_eq!(status, StatusCode::OK, "{page}");
            let mut ids: Vec<String> = page["items"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|artist| artist[field.as_str()].as_u64().unwrap() >= min)
                .map(|artist| artist["id"].as_str().unwrap().to_owned())
                .collect();
            ids.sort();
            ids
        }
    };
    let mut seen_filtered_out = false;
    for min in 2..=4 {
        let led = reaching("album_artists", "led_track_count", min).await;
        let appearing = reaching("contributors", "appearance_track_count", min).await;
        for (query, want) in [
            (format!("scope=album_artists&min_tracks={min}"), &led),
            (
                format!("scope=album_artists&sort=album_count&order=desc&min_tracks={min}"),
                &led,
            ),
            (format!("scope=contributors&min_tracks={min}"), &appearing),
        ] {
            let (status, page) = get(app(), &format!("/api/v3/library/artists?{query}")).await;
            assert_eq!(status, StatusCode::OK, "{query}: {page}");
            assert_eq!(ids(&page), *want, "{query}");
            assert_eq!(page["total"], serde_json::json!(want.len()), "{query}");
            // The filtered page keeps the unfiltered page's order.
            let in_order = |page: &Value| -> Vec<String> {
                page["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|artist| artist["id"].as_str().unwrap().to_owned())
                    .filter(|id| want.contains(id))
                    .collect()
            };
            let unfiltered = query.replace(&format!("&min_tracks={min}"), "");
            let (status, all) = get(app(), &format!("/api/v3/library/artists?{unfiltered}")).await;
            assert_eq!(status, StatusCode::OK, "{unfiltered}: {all}");
            assert_eq!(in_order(&page), in_order(&all), "{query}");
            assert_eq!(
                (
                    page["album_artist_total"].as_u64().unwrap(),
                    page["contributor_total"].as_u64().unwrap()
                ),
                (led.len() as u64, appearing.len() as u64),
                "{query}"
            );
        }
        let all = reaching("album_artists", "led_track_count", 1).await;
        seen_filtered_out |= led.len() < all.len();
    }
    assert!(
        seen_filtered_out,
        "the fixture has an artist the minimum drops"
    );
}

/// The artist list orders by the caller's own plays, most first, whole
/// list before paging, and carries the page's play figures by artist id
/// when sorted by them or asked for; nobody else's plays count.
#[tokio::test]
async fn artist_page_sorts_and_displays_the_callers_play_history() {
    let fixture = sqlite_fixture().await;
    seed(
        &fixture,
        "INSERT INTO auth_users (id, display_name, role, created_at)
         VALUES ('user-ada', 'Ada', 'user', 1);
         INSERT INTO library_play_history
         (id, user_id, local_artist_id, track_name, artist_name, played_at) VALUES
         ('artist-listen1', 'user-ada', 'a2', 'Song', 'Boreal', 1000),
         ('artist-listen2', 'user-ada', 'a2', 'Song', 'Boreal', 2000),
         ('artist-listen3', 'u1', 'a1', 'Song', 'Aurora', 3000);",
    )
    .await;
    let auth = AuthRig::new("artist-page-history").await;
    let router = |caller| app(deps(&auth, fixture.runtime.db(), None), Some(caller));
    let route = "/api/v3/library/artists";
    let (status, plain) = get(router(ADA), route).await;
    assert_eq!(status, StatusCode::OK, "{plain}");
    assert!(plain.get("play_stats").is_none(), "{plain}");

    for (caller, first_wanted, plays, last, second_wanted) in [
        (ADA, "a2", 2, 2.0, "a1"),
        (("u1", Role::User), "a1", 1, 3.0, "a2"),
    ] {
        let path = format!("{route}?scope=album_artists&sort=my_plays&order=desc&limit=1");
        let (status, first) = get(router(caller), &path).await;
        assert_eq!(status, StatusCode::OK, "{first}");
        assert_eq!(first["items"][0]["id"], first_wanted, "{first}");
        assert_eq!(
            first["play_stats"],
            serde_json::json!({first_wanted: {"play_count": plays, "last_played": last}}),
            "{first}"
        );
        let cursor = first["next"].as_str().expect("next artist");
        let (status, second) = get(router(caller), &format!("{path}&after={cursor}")).await;
        assert_eq!(status, StatusCode::OK, "{second}");
        assert_eq!(second["items"][0]["id"], second_wanted, "{second}");
        assert_eq!(
            second["play_stats"],
            serde_json::json!({second_wanted: {"play_count": 0, "last_played": null}}),
            "{second}"
        );
    }

    let (status, page) = get(
        router(ADA),
        &format!("{route}?include_play_stats=true&scope=album_artists"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        page["play_stats"],
        serde_json::json!({
            "a1": {"play_count": 0, "last_played": null},
            "a2": {"play_count": 2, "last_played": 2.0},
        }),
        "{page}"
    );
}

#[tokio::test]
async fn track_page_includes_only_the_callers_requested_play_history() {
    let fixture = sqlite_fixture().await;
    seed(&fixture, "INSERT INTO auth_users (id, display_name, role, created_at) VALUES ('user-ada', 'Ada', 'user', 1);
        INSERT INTO library_play_history (id, user_id, local_track_id, track_name, artist_name, played_at) VALUES
        ('listen1', 'user-ada', 't1', 'First', 'Artist', 10000),
        ('listen2', 'user-ada', 't1', 'First', 'Artist', 25000),
        ('listen3', 'u1', 't2', 'Second', 'Artist', 40000)").await;
    let auth = AuthRig::new("track-page-history").await;
    let router = |caller| app(deps(&auth, fixture.runtime.db(), None), Some(caller));
    let path = "/api/v3/library/tracks?formats=flac&include_play_stats=true";
    let (status, plain) = get(router(ADA), "/api/v3/library/tracks").await;
    assert_eq!(status, StatusCode::OK);
    assert!(plain.get("play_stats").is_none());
    for (caller, played, other, count, last) in [
        (ADA, "t1", "t2", 2, 25.0),
        (("u1", Role::User), "t2", "t1", 1, 40.0),
    ] {
        let (status, page) = get(router(caller), path).await;
        assert_eq!(status, StatusCode::OK);
        let stats = page["play_stats"].as_object().expect("play history");
        assert_eq!(stats.len(), page["items"].as_array().expect("tracks").len());
        assert_eq!(
            stats[played],
            serde_json::json!({"play_count":count, "last_played":last})
        );
        assert_eq!(
            stats[other],
            serde_json::json!({"play_count":0, "last_played":null})
        );
    }
    let (_, first) = get(router(ADA), &format!("{path}&limit=1")).await;
    let id = first["items"][0]["id"].as_str().expect("track id");
    let stats = first["play_stats"].as_object().expect("play history");
    assert_eq!(stats.len(), 1);
    assert!(stats.contains_key(id));
}

/// The lists keep what the caller rated within a span of stars, at least
/// or at most so many, and leave out what they did not rate or only
/// someone else did; the track bound reads either way. Each list's total
/// and each artist tab's total count the same items as the page.
#[tokio::test]
async fn lists_filter_by_your_rating_and_by_fewer_tracks() {
    let fixture = sqlite_fixture().await;
    seed(
        &fixture,
        "INSERT INTO auth_users (id, display_name, role, created_at) VALUES ('user-ada', 'Ada', 'user', 1); \
         INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at) VALUES \
         ('user-ada', 'album', 'al1', 5, 1), ('user-ada', 'album', 'al2', 2, 1), \
         ('user-ada', 'album', 'al3', 4, 1), ('u1', 'album', 'al4', 5, 1), \
         ('user-ada', 'artist', 'a1', 4, 1), ('user-ada', 'artist', 'a2', 1, 1), \
         ('u1', 'artist', 'a3', 5, 1), \
         ('user-ada', 'track', 't1', 5, 1), ('user-ada', 'track', 't2', 3, 1), \
         ('user-ada', 'track', 't6', 1, 1), ('u1', 'track', 't4', 5, 1)",
    )
    .await;
    let beside = AuthRig::new("reads-library-rating").await;
    let app = || app(deps(&beside, fixture.runtime.db(), None), Some(ADA));
    let ids = |page: &Value| sorted_ids(&page["items"], "id");

    for (query, want) in [
        ("min_tracks=2&tracks_mode=below", vec!["al2", "al3"]),
        ("min_tracks=2&tracks_mode=at_least", vec!["al1"]),
        ("rating=4", vec!["al1", "al3"]),
        ("rating=4&rating_mode=at_least", vec!["al1", "al3"]),
        ("rating=2&rating_mode=at_most", vec!["al2"]),
        ("rating=5", vec!["al1"]),
        ("rating=1", vec!["al1", "al2", "al3"]),
        ("rating=4&min_tracks=2&tracks_mode=below", vec!["al3"]),
        ("rating=1&formats=flac&format_mode=without", vec!["al2"]),
        ("rating=1&sort=name&order=desc", vec!["al1", "al2", "al3"]),
    ] {
        let (status, page) = get(app(), &format!("/api/v3/library/albums?{query}")).await;
        assert_eq!(status, StatusCode::OK, "{query}: {page}");
        assert_eq!(ids(&page), want, "{query}");
        assert_eq!(page["total"], serde_json::json!(want.len()), "{query}");
    }

    for (query, want, (led, contributing)) in [
        (
            "scope=album_artists&min_tracks=2&tracks_mode=below",
            vec!["a2"],
            (1, 1),
        ),
        (
            "scope=album_artists&sort=album_count&order=desc&min_tracks=2&tracks_mode=below",
            vec!["a2"],
            (1, 1),
        ),
        (
            "scope=contributors&min_tracks=2&tracks_mode=below",
            vec!["a3"],
            (1, 1),
        ),
        ("scope=album_artists&rating=4", vec!["a1"], (1, 0)),
        (
            "scope=album_artists&sort=album_count&order=desc&rating=4",
            vec!["a1"],
            (1, 0),
        ),
        (
            "scope=album_artists&rating=1&rating_mode=at_most",
            vec!["a2"],
            (1, 0),
        ),
        ("scope=contributors&rating=1", Vec::new(), (2, 0)),
        (
            "scope=album_artists&rating=1&min_tracks=2",
            vec!["a1"],
            (1, 0),
        ),
    ] {
        let (status, page) = get(app(), &format!("/api/v3/library/artists?{query}")).await;
        assert_eq!(status, StatusCode::OK, "{query}: {page}");
        assert_eq!(ids(&page), want, "{query}");
        assert_eq!(page["total"], serde_json::json!(want.len()), "{query}");
        assert_eq!(
            (
                page["album_artist_total"].as_u64().unwrap(),
                page["contributor_total"].as_u64().unwrap()
            ),
            (led, contributing),
            "{query}"
        );
    }

    for (query, want) in [
        ("formats=flac", vec!["t1", "t2", "t6"]),
        ("formats=FLAC&format_mode=without", vec!["t4"]),
        ("rating=3", vec!["t1", "t2"]),
        ("rating=3&rating_mode=at_most", vec!["t2", "t6"]),
        ("rating=1&formats=mp3", Vec::new()),
        ("rating=1&q=closer", vec!["t2"]),
    ] {
        let (status, page) = get(app(), &format!("/api/v3/library/tracks?{query}")).await;
        assert_eq!(status, StatusCode::OK, "{query}: {page}");
        assert_eq!(ids(&page), want, "{query}");
        assert_eq!(page["total"], serde_json::json!(want.len()), "{query}");
    }

    for path in [
        "/api/v3/library/albums?rating=6",
        "/api/v3/library/albums?rating=0",
        "/api/v3/library/albums?rating=3&rating_mode=exactly",
        "/api/v3/library/albums?min_tracks=2&tracks_mode=above",
        "/api/v3/library/artists?rating=9",
        "/api/v3/library/artists?min_tracks=2&tracks_mode=fewer",
        "/api/v3/library/tracks?rating=6",
        "/api/v3/library/tracks?formats=flac&format_mode=except",
    ] {
        let (status, body) = get(app(), path).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
    }
}

async fn seed(fixture: &SqliteFixture, sql: &'static str) {
    fixture
        .runtime
        .db()
        .write(
            droppedneedle_kernel::db::Lane::Foreground,
            "library seed",
            move |tx| {
                tx.execute_batch(sql)
                    .map_err(droppedneedle_kernel::db::DbError::from)
            },
        )
        .await
        .expect("seed runs");
}

/// The library holds a release group only while a live copy of it has an
/// indexed track: the landing and the wanted watcher read this to decide
/// whether an album still needs fetching.
#[tokio::test]
async fn library_holds_a_group_only_through_an_indexed_track_on_a_live_copy() {
    use droppedneedle_acquire::edition::library_holds;

    let fixture = sqlite_fixture().await;
    let db = fixture.runtime.db();
    assert!(library_holds(db, "RG1").await.unwrap(), "any case holds");

    seed(
        &fixture,
        "INSERT INTO local_album_external_identities \
         (local_album_id, provider, release_group_mbid, decision_source, selected_at) \
         VALUES ('al3', 'musicbrainz', 'rg3', 'manual', 1500); \
         UPDATE local_tracks SET availability = 'missing' WHERE id = 't6'",
    )
    .await;
    assert!(
        !library_holds(db, "rg3").await.unwrap(),
        "a copy whose files are gone holds nothing"
    );

    seed(
        &fixture,
        "UPDATE local_tracks SET availability = 'indexed' WHERE id = 't6'",
    )
    .await;
    assert!(library_holds(db, "rg3").await.unwrap());

    seed(
        &fixture,
        "UPDATE local_albums SET retired_into_album_id = 'al1' WHERE id = 'al3'",
    )
    .await;
    assert!(
        !library_holds(db, "rg3").await.unwrap(),
        "a merged-away copy holds nothing"
    );
}

/// A `0` year tag names no decade: the decade list shows no 0s card,
/// which the shelf filter would refuse and so open empty.
#[tokio::test]
async fn zero_years_never_open_a_0s_shelf() {
    let fixture = sqlite_fixture().await;
    seed(
        &fixture,
        "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_name, album_artist_name_folded, album_artist_id, year, \
         grouping_source, created_at, updated_at) VALUES \
         ('z1', 'r1', 'gz1', 'No Date', 'no date', 'Aurora', 'aurora', 'a1', 0, \
          'automatic', 1700, 1700); \
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
         path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
         artist_name, artist_name_folded, album_title, album_title_folded, album_artist_name, \
         album_artist_name_folded, disc_number, track_number, year, duration_seconds, \
         file_format, availability, ingest_source, imported_at, membership_source) VALUES \
         ('zt1', 'z1', 'r1', '/m/zt1.flac', 'zt1.flac', 'hz1', 1000, 1, 'sz1', 'One', 'one', \
          'Aurora', 'aurora', 'No Date', 'no date', 'Aurora', 'aurora', 1, 1, 0, 200.0, \
          'flac', 'indexed', 'scan', 1700.0, 'automatic')",
    )
    .await;
    let beside = AuthRig::new("reads-library-zero-year").await;

    let (status, body) = get(
        app(deps(&beside, fixture.runtime.db(), None), Some(ADA)),
        "/api/v3/library/decades",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let decades: Vec<i64> = body["items"]
        .as_array()
        .expect("decade items")
        .iter()
        .filter_map(|item| item["decade"].as_i64())
        .collect();
    assert!(!decades.is_empty(), "the seeded decades are listed: {body}");
    assert!(!decades.contains(&0), "a zero year has no shelf: {body}");
}

/// A pending review counts and lists only while its album is listed: an
/// album whose files are all gone needs nobody until they come back. A
/// closed review stays in the history, so an exclusion can still be
/// reopened.
#[tokio::test]
async fn needs_you_counts_and_lists_only_listed_albums() {
    use droppedneedle_library::identify::models::ReviewState;
    use droppedneedle_library::reviews::{self, ReviewFilter};

    let fixture = sqlite_fixture().await;
    // al2 has an indexed file; al4's only file is missing.
    seed(
        &fixture,
        "INSERT INTO library_identify_reviews (id, local_album_id, reason_code, \
         candidates_json, state, created_at, updated_at) VALUES \
         ('rv-listed', 'al2', 'r', '[]', 'pending', 1, 1), \
         ('rv-gone', 'al4', 'r', '[]', 'pending', 2, 2), \
         ('rv-excluded', 'al4', 'r', '[]', 'excluded', 3, 3)",
    )
    .await;
    let extras = fixture.catalog.stats_extras().await.expect("stats extras");
    assert_eq!(extras.review_count, 1, "Home's need-you count");

    let listed = |states: Vec<ReviewState>| {
        let db = fixture.runtime.db().clone();
        async move {
            let filter = ReviewFilter {
                states,
                limit: 50,
                ..ReviewFilter::default()
            };
            let page = db
                .read("test.reviews", move |conn| {
                    reviews::list(conn, &filter).map_err(droppedneedle_kernel::db::DbError::from)
                })
                .await
                .expect("reviews list");
            let mut ids: Vec<String> = page.rows.into_iter().map(|row| row.review.id).collect();
            ids.sort();
            (ids, page.total)
        }
    };
    assert_eq!(
        listed(vec![ReviewState::Pending]).await,
        (vec!["rv-listed".to_owned()], 1),
        "Needs you"
    );
    assert_eq!(
        listed(vec![ReviewState::Excluded]).await,
        (vec!["rv-excluded".to_owned()], 1),
        "the history keeps an exclusion"
    );

    // Its file is back: the review needs someone again.
    seed(
        &fixture,
        "UPDATE local_tracks SET availability = 'indexed' WHERE id = 'tg4'",
    )
    .await;
    let extras = fixture.catalog.stats_extras().await.expect("stats extras");
    assert_eq!(extras.review_count, 2, "Home's need-you count");
    assert_eq!(
        listed(vec![ReviewState::Pending]).await,
        (vec!["rv-gone".to_owned(), "rv-listed".to_owned()], 2),
        "Needs you"
    );
}

/// Copies of an album share its release group whatever the case each
/// match row spells it in. Copies of a track share its verified recording:
/// the asked track first, then the other playable tracks placed on an
/// accepted album's release, never a detached album's, an unplaced file's
/// or a file's tags, and whether the caller shares ratings across them.
/// The album page learns which tracks have copies to find.
#[tokio::test]
async fn copies_match_the_release_group_in_any_case() {
    const RECORDING: &str = "aaaaaaaa-0000-4000-8000-00000000000a";
    let fixture = sqlite_fixture().await;
    seed(
        &fixture,
        "INSERT INTO local_album_external_identities \
         (local_album_id, provider, release_group_mbid, release_mbid, decision_source, \
         selected_at) VALUES ('al3', 'musicbrainz', 'RG1', 'r3', 'manual', 1500), \
         ('al2', 'musicbrainz', 'rg2', 'r2', 'manual', 2000); \
         INSERT INTO library_album_match_state (local_album_id, state, reason_code, updated_at) \
         VALUES ('al2', 'unmatched', 'DETACHED_BY_PERSON', 1); \
         INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) VALUES \
         ('t1', 'musicbrainz', 'aaaaaaaa-0000-4000-8000-00000000000a', 'r1', 'rt1', 'manual', 1), \
         ('t2', 'musicbrainz', 'aaaaaaaa-0000-4000-8000-00000000000a', 'r1', NULL, 'manual', 1), \
         ('t3', 'musicbrainz', 'aaaaaaaa-0000-4000-8000-00000000000a', 'r1', 'rt3', 'manual', 1), \
         ('t4', 'musicbrainz', 'aaaaaaaa-0000-4000-8000-00000000000a', 'r2', 'rt4', 'manual', 1), \
         ('t6', 'musicbrainz', 'AAAAAAAA-0000-4000-8000-00000000000A', 'R3', 'rt6', 'manual', 1); \
         UPDATE local_tracks SET embedded_recording_mbid = 'aaaaaaaa-0000-4000-8000-00000000000a' \
         WHERE id = 'tg4'; \
         INSERT INTO local_track_aliases (alias, local_track_id, created_at) \
         VALUES ('t3', 't6', 1)",
    )
    .await;
    let copies: Vec<String> = fixture
        .catalog
        .album_copies("al1")
        .await
        .expect("copies")
        .into_iter()
        .map(|album| album.id)
        .collect();
    assert_eq!(copies, ["al3"]);

    let beside = AuthRig::new("reads-library-track-copies").await;
    let app = app(deps(&beside, fixture.runtime.db(), None), Some(ADA));
    for (asked, want) in [
        ("t1", vec![("t1", true), ("t6", false)]),
        // A missing track answers for the track it continued into.
        ("t3", vec![("t6", true), ("t1", false)]),
    ] {
        let (status, body) = get(
            app.clone(),
            &format!("/api/v3/library/tracks/{asked}/copies"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["recording_mbid"], RECORDING, "{asked}");
        let found: Vec<(&str, bool)> = body["copies"]
            .as_array()
            .expect("copies")
            .iter()
            .map(|copy| {
                (
                    copy["track"]["id"].as_str().expect("id"),
                    copy["this_copy"].as_bool().expect("this_copy"),
                )
            })
            .collect();
        assert_eq!(found, want, "{asked}");
        let (status, one) = get(app.clone(), &format!("/api/v3/library/tracks/{asked}")).await;
        assert_eq!(status, StatusCode::OK, "{one}");
        assert_eq!(one, body["copies"][0]["track"], "{asked}: one track alone");
    }
    for unverified in ["t2", "t4"] {
        let (status, body) = get(
            app.clone(),
            &format!("/api/v3/library/tracks/{unverified}/copies"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body,
            serde_json::json!({"recording_mbid": null, "copies": [], "sharing": false}),
            "{unverified}"
        );
    }
    // The footer learns whether the caller shares ratings across copies.
    seed(
        &fixture,
        "INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('user-ada', 'Ada', 'user', 1); \
         INSERT INTO catalog_rating_sharing (user_id, enabled_at) VALUES ('user-ada', 1)",
    )
    .await;
    let (status, body) = get(app.clone(), "/api/v3/library/tracks/t1/copies").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["sharing"], true, "{body}");
    for unknown in ["t5", "nope"] {
        let (status, body) = get(
            app.clone(),
            &format!("/api/v3/library/tracks/{unknown}/copies"),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{unknown}: {body}");
        let (status, _) = get(app.clone(), &format!("/api/v3/library/tracks/{unknown}")).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{unknown}");
    }
    let (status, body) = get(app, "/api/v3/library/albums/al1/tracks").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["verified_track_ids"], serde_json::json!(["t1", "t3"]));
}

/// An album page asks for copies by name: only a live copy with files and
/// no MusicBrainz match, under the same folded title and album artist, is
/// listed. A linked copy, another artist's album and one without files are
/// not, and a blank name is refused.
#[tokio::test]
async fn unlinked_copies_list_only_unmatched_albums_of_that_name() {
    let fixture = sqlite_fixture().await;
    seed(
        &fixture,
        "UPDATE local_albums SET title = 'Second Dawn', title_folded = 'second dawn' \
         WHERE id IN ('al1', 'al3'); \
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_name, album_artist_name_folded, album_artist_id, year, \
         grouping_source, created_at, updated_at) VALUES \
         ('al5', 'r1', 'g5', 'Second Dawn', 'second dawn', 'Aurora', 'aurora', 'a1', 2001, \
          'automatic', 500, 500)",
    )
    .await;
    let beside = AuthRig::new("reads-library-unlinked").await;
    let app = app(deps(&beside, fixture.runtime.db(), None), Some(ADA));
    let (status, body) = get(
        app.clone(),
        "/api/v3/library/albums/unlinked-copies?title=SECOND%20%20Dawn&artist=aurora",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        serde_json::json!({"copies": [
            {"id": "al2", "title": "Second Dawn", "track_count": 1, "format": "mp3"}
        ]})
    );

    let (status, body) = get(
        app,
        "/api/v3/library/albums/unlinked-copies?title=%20&artist=aurora",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

/// Two copies own one release group and the older has the higher id: the
/// album status names the copy playback opens, never the lower id.
#[tokio::test]
async fn the_album_status_names_the_copy_playback_opens() {
    let fixture = sqlite_fixture().await;
    seed(
        &fixture,
        "INSERT INTO local_album_external_identities \
         (local_album_id, provider, release_group_mbid, decision_source, selected_at) \
         VALUES ('al3', 'musicbrainz', 'rg1', 'manual', 1500); \
         UPDATE local_albums SET created_at = 500 WHERE id = 'al3'",
    )
    .await;
    let plays = fixture
        .catalog
        .get_album_by_release_group("rg1")
        .await
        .expect("album by group")
        .map(|album| album.id);
    assert_eq!(plays.as_deref(), Some("al3"), "the oldest copy plays");

    let beside = AuthRig::new("reads-library-status-copy").await;
    let (status, body) = get(
        app(deps(&beside, fixture.runtime.db(), None), Some(ADA)),
        "/api/v3/library/albums/rg1/status",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["album_id"], "al3", "{body}");
}

/// Names that fold the same, sort before `a` or after `z`: digits,
/// punctuation, an accent folding away, curly quotes, braces, Hangul and a
/// letter folding keeps. Each is an artist, an album of theirs and a track
/// on it, by them, in FLAC every other row.
const AWKWARD_NAMES: &[&str] = &[
    "123 Go",
    "'Quoted'",
    "_Under",
    "\u{201c}Curly\u{201d}",
    "Ábaco",
    "abaco",
    "ABACO",
    "Mañana",
    "Zebra",
    "zz Top",
    "{Brace}",
    "~Tilde",
    "한국어",
    "Æon",
    "Beta",
];

/// The base fixture with [`AWKWARD_NAMES`] added, a track with no artist
/// name, and some of them hearted by Ada.
async fn awkward_fixture() -> SqliteFixture {
    use droppedneedle_kernel::db::fold_text;
    let fixture = sqlite_fixture().await;
    let quoted = |text: &str| text.replace('\'', "''");
    let mut sql = vec![
        "INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('user-ada', 'Ada', 'user', 1)"
            .to_owned(),
    ];
    for (index, name) in AWKWARD_NAMES.iter().enumerate() {
        let (name, folded) = (quoted(name), quoted(&fold_text(name)));
        let format = if index % 2 == 0 { "flac" } else { "mp3" };
        sql.push(format!(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
             VALUES ('w{index:02}', '{name}', '{folded}', 'person', 3000, 3000)"
        ));
        sql.push(format!(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_name, album_artist_name_folded, album_artist_id, year, \
             grouping_source, created_at, updated_at) VALUES \
             ('wal{index:02}', 'r1', 'wg{index:02}', '{name}', '{folded}', '{name}', '{folded}', \
             'w{index:02}', 2010, 'automatic', {at}, {at})",
            at = 3000 + index
        ));
        sql.push(format!(
            "INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) \
             VALUES ('wal{index:02}', 0, 'w{index:02}', 'main')"
        ));
        sql.push(format!(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             artist_name, artist_name_folded, album_title, album_title_folded, \
             album_artist_name, album_artist_name_folded, disc_number, track_number, year, \
             duration_seconds, file_format, availability, ingest_source, imported_at, \
             membership_source) VALUES \
             ('wt{index:02}', 'wal{index:02}', 'r1', '/m/wt{index:02}.{format}', \
             'wt{index:02}.{format}', 'wh{index:02}', 1000, 1, 'ws{index:02}', '{name}', \
             '{folded}', '{name}', '{folded}', '{name}', '{folded}', '{name}', '{folded}', \
             1, 1, 2010, 100.0, '{format}', 'indexed', 'scan', 3000.0, 'automatic')"
        ));
        sql.push(format!(
            "INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
             VALUES ('wt{index:02}', 0, 'w{index:02}', 'main')"
        ));
    }
    sql.push(
        "UPDATE local_tracks SET artist_name = NULL, artist_name_folded = NULL WHERE id = 'wt14'"
            .to_owned(),
    );
    sql.push(
        "INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) VALUES \
         ('user-ada', 'album', 'wal00', 1), ('user-ada', 'album', 'wal04', 2), \
         ('user-ada', 'album', 'wal09', 3), ('user-ada', 'album', 'wal12', 4), \
         ('user-ada', 'artist', 'w03', 1), ('user-ada', 'artist', 'w05', 2), \
         ('user-ada', 'artist', 'w13', 3), \
         ('user-ada', 'track', 'wt01', 1), ('user-ada', 'track', 'wt06', 2), \
         ('user-ada', 'track', 'wt10', 3), ('user-ada', 'track', 't1', 4)"
            .to_owned(),
    );
    let batch = sql.join(";\n");
    fixture
        .runtime
        .db()
        .write(
            droppedneedle_kernel::db::Lane::Foreground,
            "awkward names",
            move |tx| {
                tx.execute_batch(&batch)
                    .map_err(droppedneedle_kernel::db::DbError::from)
            },
        )
        .await
        .expect("awkward names seed");
    fixture
}

/// A list's query without its seed, which a cursor carries itself.
fn without_seed(query: &str) -> String {
    query
        .split('&')
        .filter(|part| !part.starts_with("seed="))
        .collect::<Vec<_>>()
        .join("&")
}

/// Every row of a list, walked page by page on its cursors from `query`.
async fn walk_list(app: &dyn Fn() -> Router, list: &str, query: &str) -> Vec<Value> {
    let mut rows = Vec::new();
    let mut path = format!("/api/v3/library/{list}?{query}&limit=4");
    let onward = without_seed(query);
    loop {
        let (status, page) = get(app(), &path).await;
        assert_eq!(status, StatusCode::OK, "{path}: {page}");
        rows.extend(page["items"].as_array().expect("items").iter().cloned());
        match page["next"].as_str() {
            Some(next) => path = format!("/api/v3/library/{list}?{onward}&limit=4&after={next}"),
            None => return rows,
        }
    }
}

/// The letter a row's sort name files it under, worked out here from the
/// name the row shows: no text or a first folded character before `a` is
/// `#`, `a` to `z` its capital, anything after `z` `other`.
fn letter_of(name: &str) -> String {
    let folded = droppedneedle_kernel::db::fold_text(name);
    match folded.chars().next() {
        Some(letter @ 'a'..='z') => letter.to_ascii_uppercase().to_string(),
        Some(letter) if letter > 'z' => "other".to_owned(),
        _ => "#".to_owned(),
    }
}

/// A list's letters as its rows show them: runs of one letter, each with
/// its first position and length. Each letter is one run.
fn letters_of(rows: &[Value], name: &str) -> Vec<Value> {
    let mut letters: Vec<(String, u64, u64)> = Vec::new();
    for (position, row) in rows.iter().enumerate() {
        let letter = letter_of(row[name].as_str().unwrap_or_default());
        match letters.last_mut() {
            Some((last, _, count)) if *last == letter => *count += 1,
            _ => {
                assert!(
                    letters.iter().all(|(seen, ..)| *seen != letter),
                    "{letter} comes in two runs: {rows:?}"
                );
                letters.push((letter, position as u64, 1));
            }
        }
    }
    letters
        .into_iter()
        .map(|(key, position, count)| {
            serde_json::json!({"key": key, "position": position, "count": count})
        })
        .collect()
}

fn ids_of(rows: &[Value]) -> Vec<&str> {
    rows.iter()
        .map(|row| row["id"].as_str().expect("an id"))
        .collect()
}

/// Each list sorted by a name answers a letter index whose positions and
/// counts are where a walk of the list puts each letter, both ways round,
/// with and without a filter and over one person's favourites; any other
/// sort has no letters.
#[tokio::test]
async fn letter_indexes_match_a_walk_of_the_list() {
    let fixture = awkward_fixture().await;
    let beside = AuthRig::new("reads-library-letters").await;
    let app = || app(deps(&beside, fixture.runtime.db(), None), Some(ADA));
    for (list, query, name) in [
        ("albums", "sort=name", "title"),
        ("albums", "sort=name&order=desc", "title"),
        ("albums", "sort=artist", "artist_name"),
        ("albums", "sort=artist&order=desc", "artist_name"),
        ("albums", "sort=name&formats=flac", "title"),
        ("albums", "sort=name&order=desc&favorites=true", "title"),
        ("artists", "sort=name", "name"),
        ("artists", "sort=name&order=desc", "name"),
        ("artists", "sort=name&scope=album_artists&q=a", "name"),
        ("artists", "sort=name&favorites=true", "name"),
        ("tracks", "sort=title", "title"),
        ("tracks", "sort=title&order=desc", "title"),
        ("tracks", "sort=artist", "artist_name"),
        ("tracks", "sort=artist&order=desc", "artist_name"),
        ("tracks", "sort=album&order=desc", "album_title"),
        ("tracks", "sort=title&formats=flac", "title"),
        ("tracks", "sort=title&q=abaco", "title"),
        ("tracks", "sort=title&order=desc&favorites=true", "title"),
    ] {
        let rows = walk_list(&app, list, query).await;
        assert!(rows.len() > 1, "{list}?{query} lists rows");
        let (status, index) = get(app(), &format!("/api/v3/library/{list}/letters?{query}")).await;
        assert_eq!(status, StatusCode::OK, "{list}?{query}: {index}");
        assert_eq!(
            index["letters"].as_array().expect("letters"),
            &letters_of(&rows, name),
            "{list}?{query}"
        );
    }
    for path in [
        "/api/v3/library/albums/letters?sort=date_added",
        "/api/v3/library/albums/letters?favorites=true",
        "/api/v3/library/artists/letters?sort=album_count",
        "/api/v3/library/tracks/letters?sort=random",
    ] {
        let (status, index) = get(app(), path).await;
        assert_eq!(status, StatusCode::OK, "{path}: {index}");
        assert_eq!(index, serde_json::json!({"letters": []}), "{path}");
    }
}

/// A page read at a position holds the rows a walk of the list has there,
/// and reading on from it walks the rest; at or past the end the page is
/// empty. A random order keeps its shuffle by its seed. A cursor goes with
/// neither a position nor a seed.
#[tokio::test]
async fn a_page_at_a_position_is_where_the_walk_puts_it() {
    let fixture = awkward_fixture().await;
    let beside = AuthRig::new("reads-library-offsets").await;
    let app = || app(deps(&beside, fixture.runtime.db(), None), Some(ADA));
    for (list, query) in [
        ("albums", "sort=name"),
        ("albums", "sort=artist&order=desc&formats=flac"),
        ("albums", "favorites=true"),
        ("artists", "sort=name&order=desc"),
        ("artists", "sort=album_count&order=desc&scope=album_artists"),
        ("tracks", "sort=artist"),
        ("tracks", "sort=title&formats=flac"),
        ("tracks", "sort=title&q=abaco"),
        ("tracks", "sort=random&seed=7"),
    ] {
        let rows = walk_list(&app, list, query).await;
        let len = rows.len();
        for offset in [0, 1, 4, len - 1, len, len + 5] {
            let path = format!("/api/v3/library/{list}?{query}&limit=3&offset={offset}");
            let (status, page) = get(app(), &path).await;
            assert_eq!(status, StatusCode::OK, "{path}: {page}");
            let want = &rows[offset.min(len)..(offset + 3).min(len)];
            let items = page["items"].as_array().expect("items");
            assert_eq!(ids_of(items), ids_of(want), "{path}");
            assert_eq!(page["total"], serde_json::json!(len), "{path}");
            assert_eq!(page["next"].is_null(), offset + 3 >= len, "{path}");
            let mut read = items.clone();
            let mut next = page["next"].as_str().map(str::to_owned);
            while let Some(cursor) = next {
                let onward = without_seed(query);
                let (status, page) = get(
                    app(),
                    &format!("/api/v3/library/{list}?{onward}&limit=3&after={cursor}"),
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{path} read on: {page}");
                read.extend(page["items"].as_array().expect("items").iter().cloned());
                next = page["next"].as_str().map(str::to_owned);
            }
            assert_eq!(ids_of(&read), ids_of(&rows[offset.min(len)..]), "{path}");
        }
    }
    for path in [
        "/api/v3/library/albums?offset=-1",
        "/api/v3/library/tracks?offset=1&after=abc",
        "/api/v3/library/tracks?sort=random&seed=7&after=abc",
        "/api/v3/library/artists?offset=-5",
    ] {
        let (status, body) = get(app(), path).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
        assert_eq!(body["error"]["code"], "INVALID_INPUT", "{path}");
    }
}

/// LRCLIB as the lyrics service sees it: it counts its lookups and finds
/// one synced line for every track; `kept` is the answer its cache keeps.
struct CountedOnline {
    asked: std::sync::atomic::AtomicUsize,
    kept: Option<LyricsCandidate>,
    self_hosted: bool,
}

fn candidate() -> LyricsCandidate {
    LyricsCandidate {
        provider_id: 1,
        track_name: "Opener".to_owned(),
        artist_name: "Aurora".to_owned(),
        album_name: "First Light".to_owned(),
        duration_seconds: 200.0,
        instrumental: false,
        plain_lyrics: None,
        synced_lyrics: Some("[00:01.00]Found online".to_owned()),
        word_synced: None,
        provider_revision: "r1".to_owned(),
    }
}

impl OnlineLyricsSource for CountedOnline {
    fn switched_on(&self) -> bool {
        true
    }

    fn is_self_hosted(&self) -> bool {
        self.self_hosted
    }

    fn lookup<'a>(
        &'a self,
        _query: LyricsQuery<'a>,
        _priority: droppedneedle_providers::RequestPriority,
    ) -> BoxFuture<'a, Result<Option<LyricsCandidate>, LyricsError>> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(Some(candidate())) })
    }

    fn kept<'a>(
        &'a self,
        _query: LyricsQuery<'a>,
    ) -> BoxFuture<'a, Option<Option<LyricsCandidate>>> {
        let kept = self.kept.clone().map(Some);
        Box::pin(async move { kept })
    }
}

/// A player app's online lyrics lookups are capped at 60 an hour per
/// person: the 61st in the hour answers no lyrics and asks nothing, while
/// another person and the web player still ask, the next hour asks again,
/// and an answer the cache keeps is served past the cap without asking.
#[tokio::test]
async fn app_lyrics_lookups_are_capped_per_person_per_hour() {
    use droppedneedle_kernel::test_support::ManualClock;

    let fixture = sqlite_fixture().await;
    let db = fixture.runtime.db();
    let clock = ManualClock::at(1_000_000);
    let service = |kept, self_hosted| {
        let online = Arc::new(CountedOnline {
            asked: std::sync::atomic::AtomicUsize::new(0),
            kept,
            self_hosted,
        });
        let service = LyricsService::new(
            LocalCatalog::new(db.clone()),
            LibraryFiles::new(
                db.clone(),
                Arc::new(clock.clone()),
                SharedResolver::default(),
            ),
            online.clone(),
            Arc::new(clock.clone()),
        );
        (service, online)
    };
    let asked = |online: &CountedOnline| online.asked.load(Ordering::SeqCst);

    let (lyrics, online) = service(None, false);
    for _ in 0..APP_LOOKUPS_PER_HOUR {
        let found = lyrics.get_for_app("t1", "u1").await.expect("lyrics read");
        assert!(found.is_some(), "under the cap the lookup answers");
    }
    assert_eq!(asked(&online), 60);
    let past = lyrics.get_for_app("t1", "u1").await.expect("lyrics read");
    assert!(past.is_none(), "past the cap nothing is looked up");
    assert_eq!(asked(&online), 60);
    assert!(
        lyrics
            .get_for_app("t1", "u2")
            .await
            .expect("read")
            .is_some()
    );
    assert!(lyrics.get("t1").await.expect("read").is_some());
    assert_eq!(asked(&online), 62);
    clock.advance(3_600_000);
    assert!(
        lyrics
            .get_for_app("t1", "u1")
            .await
            .expect("read")
            .is_some()
    );
    assert_eq!(asked(&online), 63);

    let (lyrics, online) = service(Some(candidate()), false);
    for _ in 0..=APP_LOOKUPS_PER_HOUR {
        let found = lyrics.get_for_app("t1", "u1").await.expect("lyrics read");
        assert!(found.is_some(), "a kept answer is served");
    }
    assert_eq!(asked(&online), 0, "a kept answer asks nothing");

    // Self-hosted LRCLIB bypasses the per-person hourly cap.
    let (lyrics, online) = service(None, true);
    for _ in 0..=(APP_LOOKUPS_PER_HOUR + 5) {
        let found = lyrics.get_for_app("t1", "u1").await.expect("lyrics read");
        assert!(found.is_some(), "self-hosted lookup is not capped");
    }
    assert_eq!(asked(&online), (APP_LOOKUPS_PER_HOUR + 6) as usize);
}

/// Custom LRCLIB origins keep separate cache entries from `lrclib.net` and
/// from each other, and invalid stored addresses fail closed without calling out.
#[tokio::test]
async fn online_lyrics_isolates_cache_per_custom_origin_and_fails_closed() {
    use droppedneedle_catalog::lyrics::OnlineLyrics;
    use droppedneedle_kernel::runtime_config::sections::LyricsSettings;
    use droppedneedle_providers::test_support::ScriptedWire;
    use droppedneedle_providers::{ProviderEndpoints, Providers, RequestPriority};

    let rig = crate::common::auth::AuthRig::new("lyrics-cache-origin").await;
    let wire = Arc::new(ScriptedWire::new());
    let found_body = include_bytes!("../fixtures/lrclib/get_found.json").to_vec();
    let missing_body = include_bytes!("../fixtures/lrclib/get_not_found.json").to_vec();
    wire.answer("https://lrclib.net/api/get", 404, &[], missing_body);
    wire.answer(
        "http://127.0.0.1:3301/api/get",
        200,
        &[],
        found_body.clone(),
    );
    wire.answer("http://127.0.0.1:3302/api/get", 200, &[], found_body);

    let providers = Providers::unpaced_at(
        wire.clone(),
        ProviderEndpoints {
            lrclib: "https://lrclib.net".to_owned(),
            ..ProviderEndpoints::closed()
        },
    );
    let online = OnlineLyrics::new(&providers, rig.config.live());
    let query = LyricsQuery {
        title: "Bohemian Rhapsody",
        artist: "Queen",
        album: "A Night at the Opera",
        duration_secs: 355.0,
    };

    // Default lrclib.net caches a miss.
    assert!(
        online
            .lookup(query, RequestPriority::UserInitiated)
            .await
            .expect("default lookup")
            .is_none()
    );
    assert!(!online.is_self_hosted());
    assert_eq!(wire.sent().len(), 1);

    // Explicit https://lrclib.net reuses the exact same default cache key.
    rig.config
        .save_blocking(LyricsSettings {
            enabled: true,
            base_url: Some("https://lrclib.net".to_owned()),
        })
        .expect("save public");
    assert!(
        online
            .lookup(query, RequestPriority::UserInitiated)
            .await
            .expect("explicit public lookup")
            .is_none()
    );
    assert!(!online.is_self_hosted());
    assert_eq!(
        wire.sent().len(),
        1,
        "explicit lrclib.net hits default cache"
    );

    // Switching to self-hosted origin 1 does not reuse the lrclib.net miss.
    rig.config
        .save_blocking(LyricsSettings {
            enabled: true,
            base_url: Some("http://127.0.0.1:3301".to_owned()),
        })
        .expect("save custom 1");
    assert!(online.is_self_hosted());
    let first_custom = online
        .lookup(query, RequestPriority::UserInitiated)
        .await
        .expect("custom 1 lookup");
    assert!(first_custom.is_some());
    assert_eq!(wire.sent().len(), 2);

    // Switching to a second custom origin gets its own cache key too.
    rig.config
        .save_blocking(LyricsSettings {
            enabled: true,
            base_url: Some("http://127.0.0.1:3302".to_owned()),
        })
        .expect("save custom 2");
    assert!(online.is_self_hosted());
    let second_custom = online
        .lookup(query, RequestPriority::UserInitiated)
        .await
        .expect("custom 2 lookup");
    assert!(second_custom.is_some());
    assert_eq!(wire.sent().len(), 3);

    // An invalid stored address fails closed without dialing out.
    rig.config
        .replace_stored_for_test(
            "lyrics_settings",
            r#"{"enabled":true,"base_url":"http://169.254.169.254"}"#,
        )
        .expect("inject invalid");
    assert!(!online.is_self_hosted());
    assert!(
        online
            .lookup(query, RequestPriority::UserInitiated)
            .await
            .is_err()
    );
    assert_eq!(wire.sent().len(), 3, "invalid stored url never dials out");
}

#[tokio::test]
async fn genres_cache_hits_on_same_revision_and_refreshes_on_bump() {
    use droppedneedle_kernel::db::Lane;

    let fixture = sqlite_fixture().await;
    let db = fixture.runtime.db();
    let catalog = LocalCatalog::new(db.clone());

    let first = catalog
        .genres(&LibraryView::everything())
        .await
        .expect("initial genres");
    let initial_count = first.len();

    // Update a track's genre WITHOUT bumping library_catalog_revision:
    // the revision-keyed cache serves the memoized list.
    db.write(Lane::Foreground, "test.genres.raw_update", |tx| {
        tx.execute_batch(
            "DELETE FROM local_track_genres WHERE local_track_id = 't1'; \
             INSERT INTO local_track_genres (local_track_id, position, name, folded_name, source) \
             VALUES ('t1', 0, 'Shoegaze', 'shoegaze', 'local');",
        )?;
        Ok::<_, droppedneedle_kernel::db::DbError>(())
    })
    .await
    .unwrap();
    let cached = catalog
        .genres(&LibraryView::everything())
        .await
        .expect("cached genres");
    assert_eq!(cached.len(), initial_count);
    assert!(
        !cached.iter().any(|g| g.folded_name == "shoegaze"),
        "genres() must hit revision cache while catalog revision is unchanged"
    );

    // Now bump library_catalog_revision: the next read recomputes fresh genres.
    db.write(Lane::Foreground, "test.genres.bump_revision", |tx| {
        tx.execute(
            "INSERT INTO library_catalog_revision (singleton, value) VALUES (1, 1) \
             ON CONFLICT(singleton) DO UPDATE SET value = value + 1",
            [],
        )?;
        Ok::<_, droppedneedle_kernel::db::DbError>(())
    })
    .await
    .unwrap();
    let refreshed = catalog
        .genres(&LibraryView::everything())
        .await
        .expect("refreshed genres");
    assert!(
        refreshed.iter().any(|g| g.folded_name == "shoegaze"),
        "genres() must refresh after library_catalog_revision advances"
    );

    // Retired artists must never be returned by artists_by_ids.
    db.write(Lane::Foreground, "test.artists.seed_retired", |tx| {
        tx.execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at, retired_into_artist_id) \
             VALUES ('a-live', 'Live Band', 'live band', 'group', 1000, 1000, NULL), \
                    ('a-retired', 'Retired Band', 'retired band', 'group', 1000, 1000, 'a-live');",
        )?;
        Ok::<_, droppedneedle_kernel::db::DbError>(())
    })
    .await
    .unwrap();
    let artists = catalog
        .artists_by_ids(
            &LibraryView::everything(),
            &["a-live".to_owned(), "a-retired".to_owned()],
        )
        .await
        .expect("artists_by_ids");
    assert_eq!(artists.len(), 1);
    assert_eq!(artists[0].id, "a-live");
}

#[tokio::test]
async fn album_detail_and_copies_carry_copy_hints_while_list_omits_them() {
    use droppedneedle_kernel::db::Lane;

    let fixture = sqlite_fixture().await;
    let db = fixture.runtime.db();
    let hash_zeros = "0".repeat(64);
    let sha_r1 = "a".repeat(64);
    let sha_r4 = "b".repeat(64);
    let doc_r1 = serde_json::json!({
        "id": "r1",
        "title": "First Light",
        "date": "1994-05-01",
        "country": "US",
        "disambiguation": null,
        "media": [{ "position": 1, "format": "CD", "track_count": 2 }],
        "tracks": []
    })
    .to_string();
    let doc_r4 = serde_json::json!({
        "id": "r4",
        "title": "First Light (Deluxe)",
        "date": "2014-05-01",
        "country": "GB",
        "disambiguation": "20th anniversary",
        "media": [
            { "position": 1, "format": "CD", "track_count": 1 },
            { "position": 2, "format": "CD", "track_count": 1 }
        ],
        "tracks": []
    })
    .to_string();

    db.write(Lane::Foreground, "test.copy_hints.seed", move |tx| {
        tx.execute(
            "UPDATE local_tracks SET relative_path = 'Aurora/First Light/01 Opener.flac' WHERE id = 't1'",
            [],
        )?;
        tx.execute(
            "UPDATE local_tracks SET availability = 'indexed', title = 'Bonus Song', title_folded = 'bonus song', \
             relative_path = 'Aurora/First Light (Deluxe)/01 Bonus Song.flac' WHERE id = 'tg4'",
            [],
        )?;
        tx.execute(
            "UPDATE local_album_external_identities SET release_mbid = 'r4' WHERE local_album_id = 'al4'",
            [],
        )?;
        tx.execute(
            "INSERT INTO library_management_metadata_snapshots \
             (id, provider, entity_kind, entity_id, input_hash, canonical_payload_json, payload_sha256, fetched_at) \
             VALUES ('snap-r1', 'musicbrainz', 'release', 'r1', ?1, ?2, ?3, 1000), \
                    ('snap-r4', 'musicbrainz', 'release', 'r4', ?1, ?4, ?5, 2000)",
            rusqlite::params![hash_zeros, doc_r1, sha_r1, doc_r4, sha_r4],
        )?;
        Ok::<_, droppedneedle_kernel::db::DbError>(())
    })
    .await
    .expect("copy hints seed");

    let beside = AuthRig::new("reads-library-copy-hints").await;

    // Non-admins (plain users and trusted curators) get copy hints without
    // folder or track paths on the wire.
    for caller in [ADA, ("user-curator", Role::Trusted)] {
        let router = app(deps(&beside, db, None), Some(caller));

        let (status, detail) = get(router.clone(), "/api/v3/library/albums/al1").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(detail["sample_track_title"], "Opener", "{detail}");
        assert_eq!(detail["edition_label"], "1994 · US · CD", "{detail}");
        assert!(
            detail.get("folder_path").is_none(),
            "non-admin must not receive folder_path: {detail}"
        );

        let (status, copies) = get(router.clone(), "/api/v3/library/albums/al1/copies").await;
        assert_eq!(status, StatusCode::OK);
        let sibling = copies["items"]
            .as_array()
            .expect("copies items")
            .iter()
            .find(|item| item["id"] == "al4")
            .expect("al4 returned as sibling copy");
        assert_eq!(sibling["sample_track_title"], "Bonus Song", "{sibling}");
        assert_eq!(
            sibling["edition_label"], "2014 · GB · 2×CD · 20th anniversary",
            "{sibling}"
        );
        assert!(
            sibling.get("folder_path").is_none(),
            "non-admin must not receive sibling folder_path: {sibling}"
        );

        let (status, tracks) = get(router.clone(), "/api/v3/library/albums/al1/tracks").await;
        assert_eq!(status, StatusCode::OK);
        for item in tracks["items"].as_array().expect("album tracks") {
            assert!(
                item.get("relative_path").is_none(),
                "non-admin must not receive track relative_path: {item}"
            );
        }

        let (status, one_track) = get(router.clone(), "/api/v3/library/tracks/t1").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            one_track.get("relative_path").is_none(),
            "non-admin must not receive single-track relative_path: {one_track}"
        );

        let (status, album_status) = get(router.clone(), "/api/v3/library/albums/al1/status").await;
        assert_eq!(status, StatusCode::OK);
        for item in album_status["tracks"].as_array().expect("status tracks") {
            assert!(
                item.get("relative_path").is_none(),
                "non-admin must not receive status track relative_path: {item}"
            );
        }

        let (status, list) = get(router, "/api/v3/library/albums").await;
        assert_eq!(status, StatusCode::OK);
        for item in list["items"].as_array().expect("list items") {
            assert!(
                item["sample_track_title"].is_null(),
                "list_albums must not populate sample_track_title: {item}"
            );
            assert!(
                item["edition_label"].is_null(),
                "list_albums must not populate edition_label: {item}"
            );
            assert!(
                item.get("folder_path").is_none(),
                "list_albums must not populate folder_path: {item}"
            );
        }
    }

    // Admins receive library-relative folder_path on detail & /copies (never on
    // bulk list_albums) and relative_path on tracks, never exposing host mounts.
    let admin = app(deps(&beside, db, None), Some(("user-root", Role::Admin)));

    let (status, detail) = get(admin.clone(), "/api/v3/library/albums/al1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["folder_path"], "Aurora/First Light", "{detail}");

    let (status, root_album) = get(admin.clone(), "/api/v3/library/albums/al2").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(root_album["folder_path"], "t4.mp3", "{root_album}");

    let (status, copies) = get(admin.clone(), "/api/v3/library/albums/al1/copies").await;
    assert_eq!(status, StatusCode::OK);
    let sibling = copies["items"]
        .as_array()
        .expect("copies items")
        .iter()
        .find(|item| item["id"] == "al4")
        .expect("al4 returned as sibling copy");
    assert_eq!(
        sibling["folder_path"], "Aurora/First Light (Deluxe)",
        "{sibling}"
    );

    let (status, list) = get(admin.clone(), "/api/v3/library/albums").await;
    assert_eq!(status, StatusCode::OK);
    for item in list["items"].as_array().expect("list items") {
        assert!(
            item.get("folder_path").is_none(),
            "list_albums must not populate folder_path for admins: {item}"
        );
    }

    let (status, tracks) = get(admin.clone(), "/api/v3/library/albums/al1/tracks").await;
    assert_eq!(status, StatusCode::OK);
    let t1 = tracks["items"]
        .as_array()
        .expect("album tracks")
        .iter()
        .find(|item| item["id"] == "t1")
        .expect("t1 present");
    assert_eq!(
        t1["relative_path"], "Aurora/First Light/01 Opener.flac",
        "{t1}"
    );

    let (status, one_track) = get(admin.clone(), "/api/v3/library/tracks/t1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        one_track["relative_path"], "Aurora/First Light/01 Opener.flac",
        "{one_track}"
    );

    let (status, album_status) = get(admin, "/api/v3/library/albums/al1/status").await;
    assert_eq!(status, StatusCode::OK);
    let status_t1 = album_status["tracks"]
        .as_array()
        .expect("status tracks")
        .iter()
        .find(|item| item["id"] == "t1")
        .expect("status t1 present");
    assert_eq!(
        status_t1["relative_path"], "Aurora/First Light/01 Opener.flac",
        "{status_t1}"
    );
}

#[tokio::test]
async fn multi_album_artist_ownership_lists_counts_and_displays_joint_albums() {
    use droppedneedle_kernel::db::Lane;

    let dir = ScratchDir::new("reads-library-multi-album-artist");
    let runtime = crate::common::scratch_runtime(&dir.join("app.db")).await;
    let db = runtime.db();
    let seed = [
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) VALUES \
         ('alan', 'Alan Menken', 'alan menken', 'person', 1000, 1000), \
         ('howard', 'Howard Ashman', 'howard ashman', 'person', 1100, 1100), \
         ('tim', 'Tim Rice', 'tim rice', 'person', 1200, 1200), \
         ('robin', 'Robin Williams', 'robin williams', 'person', 1300, 1300), \
         ('solo', 'Canonical Solo', 'canonical solo', 'person', 1400, 1400)",
        "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_name, album_artist_name_folded, album_artist_id, year, \
         grouping_source, created_at, updated_at, retired_into_album_id) VALUES \
         ('al-joint', 'r1', 'g-joint', 'Aladdin', 'aladdin', \
          'Alan Menken, Howard Ashman & Tim Rice', 'alan menken, howard ashman & tim rice', \
          'alan', 1992, 'automatic', 1000, 1000, NULL), \
         ('al-solo', 'r1', 'g-solo', 'Solo Record', 'solo record', \
          'Old Solo Tag', 'old solo tag', 'solo', 1995, 'automatic', 1100, 1100, NULL), \
         ('al-retired', 'r1', 'g-ret', 'Retired Joint', 'retired joint', \
          'Alan Menken, Howard Ashman & Tim Rice', 'alan menken, howard ashman & tim rice', \
          'alan', 1992, 'automatic', 900, 900, 'al-joint')",
        "INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) VALUES \
         ('al-joint', 0, 'alan', 'main'), \
         ('al-joint', 1, 'howard', 'main'), \
         ('al-joint', 2, 'tim', 'main'), \
         ('al-joint', 3, 'howard', 'main'), \
         ('al-solo', 0, 'solo', 'main'), \
         ('al-retired', 0, 'alan', 'main'), \
         ('al-retired', 1, 'howard', 'main'), \
         ('al-retired', 2, 'tim', 'main')",
        "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, \
         file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, artist_name, artist_name_folded, \
         album_title, album_title_folded, album_artist_name, album_artist_name_folded, \
         disc_number, track_number, year, duration_seconds, file_format, availability, \
         ingest_source, imported_at, membership_source) VALUES \
         ('tj1', 'al-joint', 'r1', '/m/tj1.flac', 'tj1.flac', 'hj1', 4000000, 1, 'sj1', \
          'Friend Like Me', 'friend like me', 'Robin Williams', 'robin williams', \
          'Aladdin', 'aladdin', 'Alan Menken, Howard Ashman & Tim Rice', \
          'alan menken, howard ashman & tim rice', 1, 1, 1992, 148.0, 'flac', 'indexed', \
          'scan', 1000, 'automatic'), \
         ('tj2', 'al-joint', 'r1', '/m/tj2.flac', 'tj2.flac', 'hj2', 4000000, 1, 'sj2', \
          'A Whole New World', 'a whole new world', 'Alan Menken', 'alan menken', \
          'Aladdin', 'aladdin', 'Alan Menken, Howard Ashman & Tim Rice', \
          'alan menken, howard ashman & tim rice', 1, 2, 1992, 160.0, 'flac', 'indexed', \
          'scan', 1100, 'automatic'), \
         ('ts1', 'al-solo', 'r1', '/m/ts1.flac', 'ts1.flac', 'hs1', 3000000, 1, 'ss1', \
          'Only One', 'only one', 'Canonical Solo', 'canonical solo', \
          'Solo Record', 'solo record', 'Old Solo Tag', 'old solo tag', \
          1, 1, 1995, 200.0, 'flac', 'indexed', 'scan', 1200, 'automatic'), \
         ('tr1', 'al-retired', 'r1', '/m/tr1.flac', 'tr1.flac', 'hr1', 3000000, 1, 'sr1', \
          'Ghost Track', 'ghost track', 'Alan Menken', 'alan menken', \
          'Retired Joint', 'retired joint', 'Alan Menken, Howard Ashman & Tim Rice', \
          'alan menken, howard ashman & tim rice', 1, 1, 1992, 150.0, 'flac', 'indexed', \
          'scan', 900, 'automatic')",
        "INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) VALUES \
         ('tj1', 0, 'alan', 'main'), \
         ('tj1', 1, 'howard', 'main'), \
         ('tj1', 2, 'robin', 'guest'), \
         ('tj2', 0, 'alan', 'main'), \
         ('ts1', 0, 'solo', 'main'), \
         ('tr1', 0, 'alan', 'main')",
    ]
    .join(";\n");
    db.write(Lane::Foreground, "multi album artist seed", move |tx| {
        tx.execute_batch(&seed)
            .map_err(droppedneedle_kernel::db::DbError::from)
    })
    .await
    .expect("seed runs");

    let beside = AuthRig::new("reads-library-multi-album-artist").await;
    let router = app(deps(&beside, db, None), Some(ADA));

    // Scope = album_artists: Alan, Howard, Tim and Solo (never Robin).
    let (status, album_artists) = get(
        router.clone(),
        "/api/v3/library/artists?scope=album_artists&sort=name&order=asc",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{album_artists}");
    let items = album_artists["items"].as_array().expect("items");
    let ids: Vec<&str> = items
        .iter()
        .map(|item| item["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, ["alan", "solo", "howard", "tim"]);
    assert_eq!(album_artists["album_artist_total"], 4);
    assert_eq!(album_artists["contributor_total"], 1);
    for id in ["alan", "howard", "tim"] {
        let row = items
            .iter()
            .find(|item| item["id"] == id)
            .unwrap_or_else(|| panic!("missing {id}"));
        assert_eq!(
            row["album_count"], 1,
            "{id} album_count (deduped, no retired)"
        );
        assert_eq!(
            row["led_track_count"], 2,
            "{id} led_track_count (deduped, no retired)"
        );
        assert_eq!(
            row["appearance_album_count"], 0,
            "{id} appearance_album_count"
        );
    }

    // Scope = contributors: only track-only guest Robin.
    let (status, contributors) = get(
        router.clone(),
        "/api/v3/library/artists?scope=contributors&sort=appearance_count&order=desc",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{contributors}");
    let contrib_ids: Vec<&str> = contributors["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["id"].as_str().expect("id"))
        .collect();
    assert_eq!(contrib_ids, ["robin"]);
    assert_eq!(contributors["items"][0]["album_count"], 0);
    assert_eq!(contributors["items"][0]["appearance_album_count"], 1);

    // Scope = all sorted by album_count desc: all 4 album artists precede Robin.
    let (status, by_albums) = get(
        router.clone(),
        "/api/v3/library/artists?scope=all&sort=album_count&order=desc",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{by_albums}");
    let all_ids: Vec<&str> = by_albums["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["id"].as_str().expect("id"))
        .collect();
    assert_eq!(all_ids, ["alan", "solo", "howard", "tim", "robin"]);
    assert_eq!(by_albums["total"], 5);
    assert_eq!(by_albums["album_artist_total"], 4);
    assert_eq!(by_albums["contributor_total"], 1);

    // min_tracks on scope=album_artists counts distinct owned albums' tracks
    // (Alan, Howard, Tim have 2 tracks; Solo has 1; Howard's duplicate credit does not make 4).
    let (status, min2) = get(
        router.clone(),
        "/api/v3/library/artists?scope=album_artists&min_tracks=2&sort=name&order=asc",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{min2}");
    let min2_ids: Vec<&str> = min2["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["id"].as_str().expect("id"))
        .collect();
    assert_eq!(min2_ids, ["alan", "howard", "tim"]);

    let (status, min3) = get(
        router.clone(),
        "/api/v3/library/artists?scope=album_artists&min_tracks=3",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{min3}");
    assert_eq!(min3["items"].as_array().expect("items").len(), 0);
    assert_eq!(min3["total"], 0);

    // Artist albums & appearances endpoints for co-album-artists and track guest.
    for co_id in ["howard", "tim"] {
        let (status, albums) = get(
            router.clone(),
            &format!("/api/v3/library/artists/{co_id}/albums"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{co_id} albums: {albums}");
        assert_eq!(albums["total"], 1, "{co_id} total");
        assert_eq!(albums["items"][0]["id"], "al-joint");
        assert_eq!(
            albums["items"][0]["artist_name"],
            "Alan Menken, Howard Ashman & Tim Rice"
        );

        let (status, apps) = get(
            router.clone(),
            &format!("/api/v3/library/artists/{co_id}/appearances"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{co_id} appearances: {apps}");
        assert_eq!(
            apps["total"], 0,
            "{co_id} must not appear on own joint album"
        );
        assert_eq!(apps["items"].as_array().expect("items").len(), 0);

        let (status, filtered) = get(
            router.clone(),
            &format!("/api/v3/library/albums?artist_id={co_id}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{co_id} filter: {filtered}");
        assert_eq!(filtered["total"], 1);
        assert_eq!(filtered["items"][0]["id"], "al-joint");
    }

    let (status, robin_apps) =
        get(router.clone(), "/api/v3/library/artists/robin/appearances").await;
    assert_eq!(status, StatusCode::OK, "{robin_apps}");
    assert_eq!(robin_apps["total"], 1);
    assert_eq!(robin_apps["items"][0]["id"], "al-joint");

    // Joint album displays full joint credit string; single-artist album keeps canonical display_name.
    let (status, joint_detail) = get(router.clone(), "/api/v3/library/albums/al-joint").await;
    assert_eq!(status, StatusCode::OK, "{joint_detail}");
    assert_eq!(
        joint_detail["artist_name"],
        "Alan Menken, Howard Ashman & Tim Rice"
    );
    let (status, solo_detail) = get(router, "/api/v3/library/albums/al-solo").await;
    assert_eq!(status, StatusCode::OK, "{solo_detail}");
    assert_eq!(solo_detail["artist_name"], "Canonical Solo");
}

#[tokio::test]
async fn library_widget_filters_genres_gap_and_stats() {
    let fixture = sqlite_fixture().await;
    let db = fixture.runtime.db();
    // Seed an ALAC album (with a two-genre track seeded as the scan writes it), a lossy AAC
    // (.m4a without bit_depth) album, play history for Ada and u1, cached artist discography
    // for m1 (with one owned group rg1 and three unowned groups), and an open request on one
    // unowned group.
    db.write(droppedneedle_kernel::db::Lane::Foreground, "widget filters seed", |tx| {
        tx.execute_batch(
            "INSERT INTO auth_users (id, display_name, role, created_at) \
             VALUES ('user-ada', 'Ada', 'user', 1); \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
              album_artist_name, album_artist_name_folded, album_artist_id, year, \
              grouping_source, created_at, updated_at) VALUES \
              ('al-alac', 'r1', 'g-alac', 'Glass Waves', 'glass waves', 'Aurora', 'aurora', 'a1', 2010, 'automatic', 3000, 3000), \
              ('al-aac', 'r1', 'g-aac', 'Compressed Air', 'compressed air', 'Boreal', 'boreal', 'a2', 2018, 'automatic', 4000, 4000), \
              ('al-noyear', 'r1', 'g-noyear', 'Timeless', 'timeless', 'Boreal', 'boreal', 'a2', NULL, 'automatic', 5000, 5000); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, \
              file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, artist_name, artist_name_folded, \
              album_title, album_title_folded, album_artist_name, album_artist_name_folded, \
              disc_number, track_number, year, duration_seconds, file_format, bit_depth, genre, genre_folded, \
              availability, ingest_source, imported_at, membership_source) VALUES \
              ('t-alac', 'al-alac', 'r1', '/m/t-alac.m4a', 't-alac.m4a', 'h-alac', 5000000, 1, 's-alac', \
               'Glass', 'glass', 'Aurora', 'aurora', 'Glass Waves', 'glass waves', 'Aurora', 'aurora', \
               1, 1, 2010, 200.0, 'm4a', 16, 'Ambient; Electronic', 'ambient; electronic', 'indexed', 'scan', 3000.0, 'automatic'), \
              ('t-aac', 'al-aac', 'r1', '/m/t-aac.m4a', 't-aac.m4a', 'h-aac', 2000000, 1, 's-aac', \
               'Lossy', 'lossy', 'Boreal', 'boreal', 'Compressed Air', 'compressed air', 'Boreal', 'boreal', \
               1, 1, 2018, 180.0, 'm4a', NULL, NULL, NULL, 'indexed', 'scan', 4000.0, 'automatic'), \
              ('t-noyear', 'al-noyear', 'r1', '/m/t-ny.wav', 't-ny.wav', 'h-ny', 6000000, 1, 's-ny', \
               'Drift', 'drift', 'Boreal', 'boreal', 'Timeless', 'timeless', 'Boreal', 'boreal', \
               1, 1, NULL, 240.0, 'wav', 24, NULL, NULL, 'indexed', 'scan', 5000.0, 'automatic'); \
             INSERT INTO local_track_genres (local_track_id, position, name, folded_name, source) VALUES \
              ('t-alac', 0, 'Ambient', 'ambient', 'local'), \
              ('t-alac', 1, 'Electronic', 'electronic', 'local'); \
             INSERT INTO library_play_history (id, user_id, local_track_id, local_album_id, local_artist_id, \
              track_name, artist_name, album_name, played_at) VALUES \
              ('p1', 'user-ada', 't1', 'al1', 'a1', 'Opener', 'Aurora', 'First Light', 1000), \
              ('p2', 'user-ada', 't2', 'al1', 'a1', 'Closer', 'Aurora', 'First Light', 2000), \
              ('p3', 'user-ada', 't-alac', 'al-alac', 'a1', 'Glass', 'Aurora', 'Glass Waves', 3000), \
              ('p4', 'u1', 't1', 'al1', 'a1', 'Opener', 'Aurora', 'First Light', 4000); \
             INSERT INTO catalog_artist_albums (artist_mbid, release_group_mbid, position, title, artist_name, \
              primary_type, secondary_types, credited_artist_mbids, first_release_date) VALUES \
              ('m1', 'rg1', 0, 'First Light', 'Aurora', 'Album', '[]', '[\"m1\"]', '1994-05-01'), \
              ('m1', 'aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa', 1, 'Radio Edit', 'Aurora', 'Single', '[]', '[\"m1\"]', '1995-01-01'), \
              ('m1', 'bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb', 2, 'Live at Hall', 'Aurora', 'Album', '[\"Live\"]', '[\"m1\"]', '1996-01-01'), \
              ('m1', 'cccccccc-cccc-cccc-cccc-cccccccccccc', 3, 'Greatest Hits', 'Aurora', 'Album', '[\"Compilation\"]', '[\"m1\"]', '1996-06-01'), \
              ('m1', 'dddddddd-dddd-dddd-dddd-dddddddddddd', 4, 'Guest Appearance', 'Other', 'Album', '[]', '[\"other-artist\"]', '1996-09-01'), \
              ('m1', '11111111-1111-1111-1111-111111111111', 5, 'Missing One', 'Aurora', 'Album', '[]', '[\"m1\"]', '1997-03-10'), \
              ('m1', '22222222-2222-2222-2222-222222222222', 6, 'Missing Two', 'Aurora', 'EP', '[]', '[\"m1\"]', '1999'), \
              ('m1', '33333333-3333-3333-3333-333333333333', 7, 'Missing Three', 'Aurora', 'Album', '[]', NULL, NULL); \
             INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, request_kind, status, \
              artist_name, album_title, user_id, requested_at, origin, generation) VALUES \
              ('22222222-2222-2222-2222-222222222222', '22222222-2222-2222-2222-222222222222', 'album', 'queued', 'Aurora', 'Missing Two', 'user-ada', 1000, 'user', 1);",
        )?;
        Ok::<_, droppedneedle_kernel::db::DbError>(())
    })
    .await
    .expect("seed widget filters fixture");

    let beside = AuthRig::new("reads-library-widgets-auth").await;
    let lib_deps = deps(&beside, db, None);
    lib_deps
        .covers
        .cache()
        .put_miss(
            "caa:release-group:11111111-1111-1111-1111-111111111111:500",
            3600,
        )
        .await;
    let router = app(lib_deps, Some(ADA));

    // 1. StatsView includes lossless_tracks (flac + alac + wav; excludes mp3 + lossy m4a + missing/excluded)
    //    and your_plays (only Ada's 3 plays, not u1's).
    let (status, stats) = get(router.clone(), "/api/v3/library/stats").await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    // Indexed lossless tracks: t1(flac), t2(flac), t6(flac), t-alac(alac), t-noyear(wav) = 5.
    assert_eq!(stats["lossless_tracks"], 5, "{stats}");
    assert_eq!(stats["your_plays"], 3, "{stats}");

    // 2. AlbumQuery genre (case-folded through local_track_genres, including the second genre
    //    on a two-genre track), year_from/year_to, lossless, and validation errors.
    let (status, rock_albums) = get(router.clone(), "/api/v3/library/albums?genre=ROCK").await;
    assert_eq!(status, StatusCode::OK, "{rock_albums}");
    assert_eq!(rock_albums["total"], 1);
    assert_eq!(rock_albums["items"][0]["id"], "al1");

    for genre in ["Ambient", "Electronic"] {
        let (status, matched) = get(
            router.clone(),
            &format!("/api/v3/library/albums?genre={genre}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{genre}: {matched}");
        assert_eq!(matched["total"], 1, "{genre}: {matched}");
        assert_eq!(matched["items"][0]["id"], "al-alac", "{genre}: {matched}");
    }

    let (status, range_albums) = get(
        router.clone(),
        "/api/v3/library/albums?year_from=2000&year_to=2015&sort=year&order=asc",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{range_albums}");
    let range_ids: Vec<&str> = range_albums["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["id"].as_str().unwrap())
        .collect();
    assert_eq!(range_ids, ["al2", "al-alac"]);

    for bad in [
        "/api/v3/library/albums?year_from=1799",
        "/api/v3/library/albums?year_to=2101",
        "/api/v3/library/albums?year_from=2010&year_to=2000",
    ] {
        let (status, body) = get(router.clone(), bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }

    let (status, lossless_albums) = get(
        router.clone(),
        "/api/v3/library/albums?lossless=true&sort=name&order=asc",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{lossless_albums}");
    let lossless_album_ids: Vec<&str> = lossless_albums["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        lossless_album_ids,
        ["al1", "al-alac", "al3", "al-noyear"],
        "lossless albums include flac, alac, wav and exclude mp3 and lossy m4a"
    );

    let (status, lossy_albums) = get(
        router.clone(),
        "/api/v3/library/albums?lossless=false&sort=name&order=asc",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{lossy_albums}");
    let lossy_album_ids: Vec<&str> = lossy_albums["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["id"].as_str().unwrap())
        .collect();
    assert_eq!(lossy_album_ids, ["al-aac", "al2"]);

    // 3. TrackQuery lossless filter (respects track_codec! so ALAC is lossless and AAC is lossy).
    let (status, lossless_tracks) =
        get(router.clone(), "/api/v3/library/tracks?lossless=true").await;
    assert_eq!(status, StatusCode::OK, "{lossless_tracks}");
    assert_eq!(lossless_tracks["total"], 5, "{lossless_tracks}");
    let lossless_track_ids: Vec<&str> = lossless_tracks["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert!(lossless_track_ids.contains(&"t-alac"));
    assert!(!lossless_track_ids.contains(&"t-aac"));
    assert!(!lossless_track_ids.contains(&"t4"));

    let (status, lossy_tracks) = get(router.clone(), "/api/v3/library/tracks?lossless=false").await;
    assert_eq!(status, StatusCode::OK, "{lossy_tracks}");
    assert_eq!(lossy_tracks["total"], 2, "{lossy_tracks}");
    let lossy_track_ids: Vec<&str> = lossy_tracks["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert!(lossy_track_ids.contains(&"t-aac"));
    assert!(lossy_track_ids.contains(&"t4"));

    // 4. GET /api/v3/library/genres returns local genres sorted by track_count desc, name asc.
    let (status, genres) = get(router.clone(), "/api/v3/library/genres").await;
    assert_eq!(status, StatusCode::OK, "{genres}");
    let genre_rows: Vec<(&str, u64, u64)> = genres["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| {
            (
                g["name"].as_str().unwrap(),
                g["track_count"].as_u64().unwrap(),
                g["album_count"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        genre_rows,
        [
            ("Rock", 2, 1),
            ("Ambient", 1, 1),
            ("Electronic", 1, 1),
            ("Jazz", 1, 1),
        ]
    );

    // 5. GET /api/v3/library/artists/{id}/gap resolves via CURRENT_ARTIST (including retired ax -> a1),
    //    subtracts owned albums, applies gate::may_offer (excluding singles, live, compilations and
    //    other-artist releases), flags known-missing covers, distinguishes listed vs uncached, and
    //    records zero wants / zero MB fetches.
    let (status, gap) = get(router.clone(), "/api/v3/library/artists/ax/gap?limit=2").await;
    assert_eq!(status, StatusCode::OK, "{gap}");
    assert_eq!(gap["artist_id"], "a1");
    assert_eq!(gap["artist_mbid"], "m1");
    assert_eq!(gap["listed"], true, "{gap}");
    let missing = gap["missing"].as_array().unwrap();
    assert_eq!(missing.len(), 2, "{gap}");
    assert_eq!(
        missing[0]["release_group_mbid"],
        "11111111-1111-1111-1111-111111111111"
    );
    assert_eq!(missing[0]["year"], 1997);
    assert_eq!(missing[0]["requested"], false);
    assert_eq!(missing[0]["art_missing"], true, "{gap}");
    assert!(missing[0]["cover_url"].is_null(), "{gap}");
    assert_eq!(
        missing[1]["release_group_mbid"],
        "22222222-2222-2222-2222-222222222222"
    );
    assert_eq!(missing[1]["year"], 1999);
    assert_eq!(missing[1]["requested"], true);
    assert_eq!(missing[1]["art_missing"], false, "{gap}");
    assert_eq!(
        missing[1]["cover_url"],
        "/api/v3/covers/release-group/22222222-2222-2222-2222-222222222222?size=250"
    );

    let (status, unlinked_gap) = get(router.clone(), "/api/v3/library/artists/a2/gap").await;
    assert_eq!(status, StatusCode::OK, "{unlinked_gap}");
    assert_eq!(unlinked_gap["artist_id"], "a2");
    assert!(unlinked_gap["artist_mbid"].is_null());
    assert_eq!(unlinked_gap["listed"], false, "{unlinked_gap}");
    assert_eq!(unlinked_gap["missing"], serde_json::json!([]));

    let (status, uncached_gap) = get(router.clone(), "/api/v3/library/artists/a3/gap").await;
    assert_eq!(status, StatusCode::OK, "{uncached_gap}");
    assert_eq!(uncached_gap["artist_id"], "a3");
    assert_eq!(uncached_gap["artist_mbid"], "m3");
    assert_eq!(uncached_gap["listed"], false, "{uncached_gap}");
    assert_eq!(uncached_gap["missing"], serde_json::json!([]));

    let (status, _) = get(router.clone(), "/api/v3/library/artists/no-such-artist/gap").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let wants: i64 = db
        .read("verify no wants", |conn| {
            conn.query_row("SELECT COUNT(*) FROM catalog_fact_fetches", [], |r| {
                r.get(0)
            })
            .map_err(droppedneedle_kernel::db::DbError::from)
        })
        .await
        .expect("count wants");
    assert_eq!(wants, 0, "gap endpoint must never record a want or dial MB");

    // Once a completed MusicBrainz albums fetch exists (even with zero unowned rows),
    // `listed` flips to true so the widget can tell "complete" from "not cached yet".
    db.write(
        droppedneedle_kernel::db::Lane::Foreground,
        "mark m3 discography fetched",
        |tx| {
            tx.execute(
                "INSERT INTO catalog_fact_fetches \
                 (artist_mbid, kind, source, fetched_at, outcome, read_at, due_at) \
                 VALUES ('m3', 'albums', 'musicbrainz', 1000, 'none', 1000, 2000)",
                [],
            )?;
            Ok::<_, droppedneedle_kernel::db::DbError>(())
        },
    )
    .await
    .expect("seed fetch row");
    let (status, cached_empty_gap) = get(router, "/api/v3/library/artists/a3/gap").await;
    assert_eq!(status, StatusCode::OK, "{cached_empty_gap}");
    assert_eq!(cached_empty_gap["listed"], true, "{cached_empty_gap}");
    assert_eq!(cached_empty_gap["missing"], serde_json::json!([]));
}

/// `GET /api/v3/library/albums?sort=random&seed=N` keeps a deterministic
/// shuffle for the same seed across repeated reads and cursor pagination, and
/// varies the order across different seeds.
#[tokio::test]
async fn albums_random_seed_is_deterministic() {
    let fixture = awkward_fixture().await;
    let beside = AuthRig::new("reads-library-album-seed").await;
    let app = || app(deps(&beside, fixture.runtime.db(), None), Some(ADA));

    let first = walk_list(&app, "albums", "sort=random&seed=42").await;
    let second = walk_list(&app, "albums", "sort=random&seed=42").await;
    assert!(first.len() >= 4, "fixture needs enough albums to shuffle");
    assert_eq!(
        ids_of(&first),
        ids_of(&second),
        "same seed must produce identical album order across repeated calls"
    );

    let (status, page_a) = get(app(), "/api/v3/library/albums?sort=random&seed=42&limit=3").await;
    assert_eq!(status, StatusCode::OK, "{page_a}");
    let (status, page_b) = get(app(), "/api/v3/library/albums?sort=random&seed=42&limit=3").await;
    assert_eq!(status, StatusCode::OK, "{page_b}");
    let ids_a = ids_of(page_a["items"].as_array().expect("items"));
    let ids_b = ids_of(page_b["items"].as_array().expect("items"));
    assert_eq!(ids_a, ids_b);
    assert_eq!(ids_a, ids_of(&first[..3]));

    let other_seed = walk_list(&app, "albums", "sort=random&seed=4242").await;
    assert_eq!(other_seed.len(), first.len());
    assert_ne!(
        ids_of(&first),
        ids_of(&other_seed),
        "different seeds should produce a different shuffle"
    );
}

fn encode_rule_query(json: &str) -> String {
    url::form_urlencoded::byte_serialize(json.as_bytes()).collect()
}

/// Compound track smart filters (`rule_group`) cover `rating`, `favorite`,
/// `artist` (including retired alias resolution), and `genre` (`is_not`
/// including untagged tracks) across paging, `/letters`, shuffle,
/// `sort=favorited`, cursor fingerprinting, per-user isolation, and 400
/// validation.
#[tokio::test]
async fn tracks_smart_filters_cover_rules_paging_letters_shuffle_and_isolation() {
    let fixture = sqlite_fixture().await;
    seed(
        &fixture,
        "INSERT INTO auth_users (id, display_name, role, created_at) VALUES
          ('user-ada', 'Ada', 'user', 1),
          ('user-bob', 'Bob', 'user', 2);
         INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) VALUES
          ('a-old', 'Old Aurora', 'old aurora', 'person', 100, 100);
         UPDATE local_artists SET retired_into_artist_id = 'a1' WHERE id = 'a-old';
         INSERT INTO local_artist_aliases (alias, local_artist_id, kind, created_at) VALUES
          ('a-alias', 'a1', 'merged_artist', 100);
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash,
          file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, artist_name,
          artist_name_folded, album_title, album_title_folded, album_artist_name,
          album_artist_name_folded, disc_number, track_number, year, duration_seconds,
          file_format, availability, ingest_source, imported_at, membership_source) VALUES
          ('t-untagged', 'al1', 'r1', '/m/tu.flac', 'tu.flac', 'hu', 1000, 1, 'su', 'Zebra', 'zebra',
           'Aurora', 'aurora', 'First Light', 'first light', 'Aurora', 'aurora', 1, 9, 1994, 180.0,
           'flac', 'indexed', 'scan', 1200000, 'automatic');
         INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) VALUES
          ('t-untagged', 0, 'a1', 'main');
         INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at) VALUES
          ('user-ada', 'track', 't1', 5, 100),
          ('user-ada', 'track', 't2', 4, 200),
          ('user-ada', 'track', 't4', 2, 300),
          ('user-bob', 'track', 't6', 5, 400);
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) VALUES
          ('user-ada', 'track', 't1', 1000),
          ('user-ada', 'track', 't6', 2000),
          ('user-bob', 'track', 't4', 3000);",
    )
    .await;
    let beside = AuthRig::new("reads-library-smart-tracks").await;
    let shared_deps = deps(&beside, fixture.runtime.db(), None);
    let ada = || app(shared_deps.clone(), Some(ADA));
    let bob = || app(shared_deps.clone(), Some(("user-bob", Role::User)));

    // Seeded ALL: rating >= 4 AND favorite = false -> t2 only (t1 is favorited, t4 is 2 stars).
    let rg = r#"{"match":"all","rules":[{"field":"rating","op":"at_least","value":4},{"field":"favorite","value":false}]}"#;
    let (status, body) = get(
        ada(),
        &format!(
            "/api/v3/library/tracks?sort=title&order=asc&rule_group={}",
            encode_rule_query(rg)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    assert_eq!(ids_of(body["items"].as_array().unwrap()), vec!["t2"]);

    // rating is_unrated: Ada left t6 and t-untagged unrated.
    let unrated = r#"{"match":"all","rules":[{"field":"rating","op":"is_unrated"}]}"#;
    let (status, body) = get(
        ada(),
        &format!(
            "/api/v3/library/tracks?sort=title&order=asc&rule_group={}",
            encode_rule_query(unrated)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 2, "{body}");
    assert_eq!(
        ids_of(body["items"].as_array().unwrap()),
        vec!["t6", "t-untagged"]
    );

    // genre is_not Rock MUST include untagged tracks (t-untagged) as well as Jazz (t4) and untagged t6.
    // Fixture genres: t1=Rock, t2=Rock, t4=Jazz, t6=(none), t-untagged=(none).
    let not_rock = r#"{"match":"all","rules":[{"field":"genre","op":"is_not","value":"Rock"}]}"#;
    let (status, body) = get(
        ada(),
        &format!(
            "/api/v3/library/tracks?sort=title&order=asc&rule_group={}",
            encode_rule_query(not_rock)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 3, "{body}");
    let got = ids_of(body["items"].as_array().unwrap());
    assert_eq!(got, vec!["t6", "t4", "t-untagged"]);

    // Retired artist ID (`a-old`) and merged alias (`a-alias`) both resolve to `a1` via CURRENT_ARTISTS.
    for asked in ["a-old", "a-alias"] {
        let rg = format!(
            r#"{{"match":"all","rules":[{{"field":"artist","op":"is","artist_id":"{asked}"}}]}}"#
        );
        let (status, body) = get(
            ada(),
            &format!(
                "/api/v3/library/tracks?sort=title&order=asc&rule_group={}",
                encode_rule_query(&rg)
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{asked}: {body}");
        assert_eq!(body["total"], 4, "{asked}: {body}");
        assert_eq!(
            ids_of(body["items"].as_array().unwrap()),
            vec!["t2", "t1", "t4", "t-untagged"]
        );
    }

    // Match ANY (all positive -> Seeded UNION): rating is 2 OR favorite = true -> t4, t1, t6.
    let any_pos = r#"{"match":"any","rules":[{"field":"rating","op":"is","value":2},{"field":"favorite","value":true}]}"#;
    let (status, body) = get(
        ada(),
        &format!(
            "/api/v3/library/tracks?sort=title&order=asc&rule_group={}",
            encode_rule_query(any_pos)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 3, "{body}");
    assert_eq!(
        ids_of(body["items"].as_array().unwrap()),
        vec!["t1", "t6", "t4"]
    );

    // Favorites scope + default sort (TrackSort::Favorited, newest favorite first: t6 then t1).
    let any_with_favs = r#"{"match":"any","rules":[{"field":"genre","op":"is","value":"Rock"},{"field":"artist","op":"is","artist_id":"a2"}]}"#;
    let (status, body) = get(
        ada(),
        &format!(
            "/api/v3/library/tracks?favorites=true&rule_group={}",
            encode_rule_query(any_with_favs)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 2, "{body}");
    assert_eq!(ids_of(body["items"].as_array().unwrap()), vec!["t6", "t1"]);

    // Paging + cursor fingerprint invalidation when rule_group changes.
    let (status, page1) = get(
        ada(),
        &format!(
            "/api/v3/library/tracks?sort=title&order=asc&limit=1&rule_group={}",
            encode_rule_query(any_pos)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page1}");
    let next = page1["next"].as_str().expect("next cursor").to_owned();
    let (status, page2) = get(
        ada(),
        &format!(
            "/api/v3/library/tracks?sort=title&order=asc&limit=1&after={next}&rule_group={}",
            encode_rule_query(any_pos)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page2}");
    assert_eq!(ids_of(page2["items"].as_array().unwrap()), vec!["t6"]);
    let (status, bad_cursor) = get(
        ada(),
        &format!(
            "/api/v3/library/tracks?sort=title&order=asc&limit=1&after={next}&rule_group={}",
            encode_rule_query(not_rock)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_cursor}");
    assert_eq!(bad_cursor["error"]["code"], "INVALID_INPUT");

    // Letters endpoint agrees with the filtered tracks.
    let (status, letters) = get(
        ada(),
        &format!(
            "/api/v3/library/tracks/letters?sort=title&order=asc&rule_group={}",
            encode_rule_query(any_pos)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{letters}");
    let sum: u64 = letters["letters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["count"].as_u64().unwrap())
        .sum();
    assert_eq!(sum, 3, "letters sum matches filtered total: {letters}");

    // Deterministic shuffle with rule_group.
    let shuffle_qs = format!(
        "sort=random&seed=42&rule_group={}",
        encode_rule_query(any_pos)
    );
    let shuffle_a = walk_list(&ada, "tracks", &shuffle_qs).await;
    let shuffle_b = walk_list(&ada, "tracks", &shuffle_qs).await;
    assert_eq!(ids_of(&shuffle_a), ids_of(&shuffle_b));
    assert_eq!(shuffle_a.len(), 3);

    // Account isolation on shared LocalCatalog::totals cache: personal rating rule
    // must return Ada's count (2: t1, t2) and Bob's count (1: t6), never leaking cached totals.
    let five_plus = r#"{"match":"all","rules":[{"field":"rating","op":"at_least","value":4}]}"#;
    let qs = format!(
        "/api/v3/library/tracks?sort=title&order=asc&rule_group={}",
        encode_rule_query(five_plus)
    );
    let (s_ada, b_ada) = get(ada(), &qs).await;
    let (s_bob, b_bob) = get(bob(), &qs).await;
    assert_eq!(s_ada, StatusCode::OK);
    assert_eq!(s_bob, StatusCode::OK);
    assert_eq!(b_ada["total"], 2, "ada: {b_ada}");
    assert_eq!(b_bob["total"], 1, "bob: {b_bob}");
    assert_eq!(ids_of(b_bob["items"].as_array().unwrap()), vec!["t6"]);

    let letters_qs = format!(
        "/api/v3/library/tracks/letters?sort=title&order=asc&rule_group={}",
        encode_rule_query(five_plus)
    );
    let (_, l_ada) = get(ada(), &letters_qs).await;
    let (_, l_bob) = get(bob(), &letters_qs).await;
    let sum_ada: u64 = l_ada["letters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["count"].as_u64().unwrap())
        .sum();
    let sum_bob: u64 = l_bob["letters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["count"].as_u64().unwrap())
        .sum();
    assert_eq!(sum_ada, 2);
    assert_eq!(sum_bob, 1);

    // Validation rejects malformed, unknown-field, empty, out-of-range, >16 rules, and >4096 bytes.
    let seventeen_rules = format!(
        r#"{{"match":"all","rules":[{}]}}"#,
        [r#"{"field":"favorite","value":true}"#; 17].join(",")
    );
    let oversized = format!(
        r#"{{"match":"all","rules":[{{"field":"genre","op":"is","value":"{}"}}]}}"#,
        "x".repeat(4100)
    );
    for invalid in [
        "not-json",
        r#"{"match":"all","rules":[]}"#,
        r#"{"match":"all","rules":[{"field":"rating","op":"is_unrated","value":3}]}"#,
        r#"{"match":"all","rules":[{"field":"rating","op":"at_least","value":6}]}"#,
        r#"{"match":"all","rules":[{"field":"genre","op":"is","value":"  "}]}"#,
        r#"{"match":"all","extra":true,"rules":[{"field":"favorite","value":true}]}"#,
        seventeen_rules.as_str(),
        oversized.as_str(),
    ] {
        let (status, err) = get(
            ada(),
            &format!(
                "/api/v3/library/tracks?rule_group={}",
                encode_rule_query(invalid)
            ),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "should reject {invalid}: {err}"
        );
        assert_eq!(err["error"]["code"], "INVALID_INPUT");
    }

    // Track year rules (`local_tracks.year`): `is`, `at_least` (includes >2100),
    // `at_most` (includes <1800), `between`, undated excluded, and 400 validation.
    seed(
        &fixture,
        "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash,
          file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, artist_name,
          artist_name_folded, album_title, album_title_folded, album_artist_name,
          album_artist_name_folded, disc_number, track_number, year, duration_seconds,
          file_format, availability, ingest_source, imported_at, membership_source) VALUES
          ('t-archival', 'al1', 'r1', '/m/ta.flac', 'ta.flac', 'hta', 1000, 1, 'sta', 'Archival', 'archival',
           'Aurora', 'aurora', 'First Light', 'first light', 'Aurora', 'aurora', 1, 10, 1750, 180.0,
           'flac', 'indexed', 'scan', 1200001, 'automatic'),
          ('t-future', 'al1', 'r1', '/m/tf.flac', 'tf.flac', 'htf', 1000, 1, 'stf', 'Future', 'future',
           'Aurora', 'aurora', 'First Light', 'first light', 'Aurora', 'aurora', 1, 11, 2200, 180.0,
           'flac', 'indexed', 'scan', 1200002, 'automatic'),
          ('t-undated', 'al1', 'r1', '/m/tn.flac', 'tn.flac', 'htn', 1000, 1, 'stn', 'Undated', 'undated',
           'Aurora', 'aurora', 'First Light', 'first light', 'Aurora', 'aurora', 1, 12, NULL, 180.0,
           'flac', 'indexed', 'scan', 1200003, 'automatic');",
    )
    .await;

    for (rule_json, expected) in [
        (
            r#"{"match":"all","rules":[{"field":"year","op":"is","value":2001}]}"#,
            vec!["t4"],
        ),
        (
            // at_least 2001 matches both 2001 and unbounded future 2200, excluding NULL.
            r#"{"match":"all","rules":[{"field":"year","op":"at_least","value":2001}]}"#,
            vec!["t-future", "t4"],
        ),
        (
            // at_most 1994 matches archival 1750 and 1994 tracks, excluding NULL.
            r#"{"match":"all","rules":[{"field":"year","op":"at_most","value":1994}]}"#,
            vec!["t-archival", "t2", "t1", "t6", "t-untagged"],
        ),
        (
            // between 1995..=2005 matches 2001 (t4), excluding 1750, 1994, 2200, NULL.
            r#"{"match":"all","rules":[{"field":"year","op":"between","min":1995,"max":2005}]}"#,
            vec!["t4"],
        ),
    ] {
        let (status, body) = get(
            ada(),
            &format!(
                "/api/v3/library/tracks?sort=title&order=asc&rule_group={}",
                encode_rule_query(rule_json)
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{rule_json}: {body}");
        assert_eq!(
            ids_of(body["items"].as_array().unwrap()),
            expected,
            "rule {rule_json}: {body}"
        );
    }
    for invalid_year in [
        r#"{"match":"all","rules":[{"field":"year","op":"is","value":1799}]}"#,
        r#"{"match":"all","rules":[{"field":"year","op":"at_least","value":2101}]}"#,
        r#"{"match":"all","rules":[{"field":"year","op":"between","min":2000,"max":1990}]}"#,
        r#"{"match":"all","rules":[{"field":"year","op":"between","value":1995,"min":1990,"max":1999}]}"#,
        r#"{"match":"all","rules":[{"field":"year","op":"is","value":1995,"min":1990}]}"#,
    ] {
        let (status, err) = get(
            ada(),
            &format!(
                "/api/v3/library/tracks?rule_group={}",
                encode_rule_query(invalid_year)
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid_year}: {err}");
        assert_eq!(err["error"]["code"], "INVALID_INPUT");
    }
}

/// Compound album smart filters (`AlbumRuleGroup`) cover `rating`, `favorite`,
/// `artist` (primary, co-credited, and retired/aliased via `CURRENT_ARTISTS`),
/// `genre` (`is_not` including untagged albums), `year` (via `release_sort_date`,
/// unbounded archival <1800 / future >2100, undated excluded), `/letters`,
/// `sort=favorited`, `missing_tracks`, account isolation, cursor fingerprinting,
/// and 400 validation.
#[tokio::test]
async fn albums_smart_filters_cover_rules_letters_missing_tracks_and_isolation() {
    use droppedneedle_kernel::{db::Lane, test_support::ManualClock};
    use droppedneedle_library::identify::sqlite::SqliteIdentifyStore;

    let fixture = sqlite_fixture().await;
    seed(
        &fixture,
        "INSERT INTO auth_users (id, display_name, role, created_at) VALUES
          ('user-ada', 'Ada', 'user', 1),
          ('user-bob', 'Bob', 'user', 2);
         INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) VALUES
          ('a-old', 'Old Aurora', 'old aurora', 'person', 100, 100);
         UPDATE local_artists SET retired_into_artist_id = 'a1' WHERE id = 'a-old';
         INSERT INTO local_artist_aliases (alias, local_artist_id, kind, created_at) VALUES
          ('a-alias', 'a1', 'merged_artist', 100);
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
          album_artist_id, album_artist_name, album_artist_name_folded, year, original_release_date,
          has_indexed_track, grouping_source, created_at, updated_at) VALUES
          ('al-archival', 'r1', 'gk-arch', 'Archival LP', 'archival lp', 'a1', 'Aurora', 'aurora', 1750, NULL, 1, 'automatic', 10, 10),
          ('al-future', 'r1', 'gk-fut', 'Future LP', 'future lp', 'a2', 'Boreal', 'boreal', 2200, '2200-06-01', 1, 'automatic', 11, 11),
          ('al-undated', 'r1', 'gk-und', 'Undated LP', 'undated lp', 'a2', 'Boreal', 'boreal', NULL, NULL, 1, 'automatic', 12, 12);
         INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) VALUES
          ('al-future', 1, 'a1', 'main');
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash,
          file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, artist_name,
          artist_name_folded, album_title, album_title_folded, album_artist_name,
          album_artist_name_folded, disc_number, track_number, year, duration_seconds,
          file_format, availability, ingest_source, imported_at, membership_source) VALUES
          ('t-arch', 'al-archival', 'r1', '/m/a1.flac', 'a1.flac', 'ha1', 1000, 1, 'sa1', 'Arch', 'arch',
           'Aurora', 'aurora', 'Archival LP', 'archival lp', 'Aurora', 'aurora', 1, 1, 1750, 120.0,
           'flac', 'indexed', 'scan', 100, 'automatic'),
          ('t-fut', 'al-future', 'r1', '/m/f1.flac', 'f1.flac', 'hf1', 1000, 1, 'sf1', 'Fut', 'fut',
           'Boreal', 'boreal', 'Future LP', 'future lp', 'Boreal', 'boreal', 1, 1, 2200, 120.0,
           'flac', 'indexed', 'scan', 101, 'automatic'),
          ('t-und', 'al-undated', 'r1', '/m/u1.flac', 'u1.flac', 'hu1', 1000, 1, 'su1', 'Und', 'und',
           'Boreal', 'boreal', 'Undated LP', 'undated lp', 'Boreal', 'boreal', 1, 1, NULL, 120.0,
           'flac', 'indexed', 'scan', 102, 'automatic');
         INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at) VALUES
          ('user-ada', 'album', 'al1', 5, 100),
          ('user-ada', 'album', 'al2', 4, 200),
          ('user-ada', 'album', 'al3', 2, 300),
          ('user-bob', 'album', 'al3', 5, 400);
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) VALUES
          ('user-ada', 'album', 'al1', 1000),
          ('user-ada', 'album', 'al3', 2000),
          ('user-bob', 'album', 'al2', 3000);",
    )
    .await;

    // Give al1 an accepted release with 3 tracks (2 indexed) so missing_tracks=true matches al1 only.
    seed(
        &fixture,
        "UPDATE local_album_external_identities SET release_mbid = 'ed-smart-al1' WHERE local_album_id = 'al1';",
    )
    .await;
    let id_store = SqliteIdentifyStore::new(
        fixture.runtime.db().clone(),
        Arc::new(ManualClock::at(1_790_000_000_000)),
    );
    id_store
        .save_release(
            &release_document(
                "ed-smart-al1",
                "rg1",
                "First Light",
                "Aurora",
                &["Opener", "Closer", "Bonus"],
                &[],
            ),
            Lane::Foreground,
        )
        .expect("saves release");

    let beside = AuthRig::new("reads-library-smart-albums").await;
    let shared_deps = deps(&beside, fixture.runtime.db(), None);
    let ada = || app(shared_deps.clone(), Some(ADA));
    let bob = || app(shared_deps.clone(), Some(("user-bob", Role::User)));

    // Fixture owned albums: al1 (1994, a1, Rock), al2 (1997, a1, Jazz), al3 (2024, a2, untagged),
    // al-archival (1750, a1, untagged), al-future (2200, a2 + co-credited a1, untagged), al-undated (NULL, a2, untagged).

    // 1. Seeded ALL: rating >= 4 AND favorite = false -> al2 only.
    let rg = r#"{"match":"all","rules":[{"field":"rating","op":"at_least","value":4},{"field":"favorite","value":false}]}"#;
    let (status, body) = get(
        ada(),
        &format!(
            "/api/v3/library/albums?sort=name&order=asc&rule_group={}",
            encode_rule_query(rg)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    assert_eq!(ids_of(body["items"].as_array().unwrap()), vec!["al2"]);

    // 2. genre is_not Rock MUST include untagged albums (al3, al-archival, al-future, al-undated) plus Jazz (al2).
    let not_rock = r#"{"match":"all","rules":[{"field":"genre","op":"is_not","value":"Rock"}]}"#;
    let (status, body) = get(
        ada(),
        &format!(
            "/api/v3/library/albums?sort=name&order=asc&rule_group={}",
            encode_rule_query(not_rock)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 5, "{body}");
    assert_eq!(
        ids_of(body["items"].as_array().unwrap()),
        vec!["al-archival", "al-future", "al3", "al2", "al-undated"]
    );

    // 3. Artist rule follows retired/alias IDs AND includes co-credited album (al-future).
    for asked in ["a-old", "a-alias"] {
        let rg = format!(
            r#"{{"match":"all","rules":[{{"field":"artist","op":"is","artist_id":"{asked}"}}]}}"#
        );
        let (status, body) = get(
            ada(),
            &format!(
                "/api/v3/library/albums?sort=name&order=asc&rule_group={}",
                encode_rule_query(&rg)
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{asked}: {body}");
        assert_eq!(body["total"], 4, "{asked}: {body}");
        assert_eq!(
            ids_of(body["items"].as_array().unwrap()),
            vec!["al-archival", "al1", "al-future", "al2"]
        );
    }

    // 4. Release year rules: is, at_least (includes 2200, excludes NULL), at_most (includes 1750, excludes NULL), between.
    for (year_rg, expected) in [
        (
            r#"{"match":"all","rules":[{"field":"year","op":"is","value":2001}]}"#,
            vec!["al2"],
        ),
        (
            r#"{"match":"all","rules":[{"field":"year","op":"at_least","value":2001}]}"#,
            vec!["al-future", "al2"],
        ),
        (
            r#"{"match":"all","rules":[{"field":"year","op":"at_most","value":1994}]}"#,
            vec!["al-archival", "al1", "al3"],
        ),
        (
            r#"{"match":"all","rules":[{"field":"year","op":"between","min":1994,"max":2001}]}"#,
            vec!["al1", "al3", "al2"],
        ),
    ] {
        let (status, body) = get(
            ada(),
            &format!(
                "/api/v3/library/albums?sort=name&order=asc&rule_group={}",
                encode_rule_query(year_rg)
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{year_rg}: {body}");
        assert_eq!(
            ids_of(body["items"].as_array().unwrap()),
            expected,
            "{year_rg}: {body}"
        );
    }

    // 5. favorites=true default sort (AlbumSort::Favorited, newest first: al3 then al1).
    let fav_any = r#"{"match":"any","rules":[{"field":"genre","op":"is","value":"Rock"},{"field":"artist","op":"is","artist_id":"a2"}]}"#;
    let (status, body) = get(
        ada(),
        &format!(
            "/api/v3/library/albums?favorites=true&rule_group={}",
            encode_rule_query(fav_any)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 2, "{body}");
    assert_eq!(
        ids_of(body["items"].as_array().unwrap()),
        vec!["al3", "al1"]
    );

    // 6. missing_tracks=true combined with rule_group.
    let rating_four = r#"{"match":"all","rules":[{"field":"rating","op":"at_least","value":4}]}"#;
    let (status, missing_match) = get(
        ada(),
        &format!(
            "/api/v3/library/albums?missing_tracks=true&rule_group={}",
            encode_rule_query(rating_four)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{missing_match}");
    assert_eq!(missing_match["total"], 1, "{missing_match}");
    assert_eq!(
        ids_of(missing_match["items"].as_array().unwrap()),
        vec!["al1"]
    );
    assert_eq!(missing_match["items"][0]["unowned_count"], 1);

    // 7. Paging + cursor fingerprint mismatch rejected with 400.
    let (status, p1) = get(
        ada(),
        &format!(
            "/api/v3/library/albums?sort=name&order=asc&limit=1&rule_group={}",
            encode_rule_query(rating_four)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{p1}");
    let next = p1["next"].as_str().expect("next cursor");
    let (status, p2) = get(
        ada(),
        &format!(
            "/api/v3/library/albums?sort=name&order=asc&limit=1&after={next}&rule_group={}",
            encode_rule_query(rating_four)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{p2}");
    assert_eq!(ids_of(p2["items"].as_array().unwrap()), vec!["al2"]);
    let (status, stale) = get(
        ada(),
        &format!(
            "/api/v3/library/albums?sort=name&order=asc&limit=1&after={next}&rule_group={}",
            encode_rule_query(not_rock)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{stale}");
    assert_eq!(stale["error"]["code"], "INVALID_INPUT");

    // 8. Letters & account isolation (LocalCatalog::totals bypass for personal rules).
    let qs = format!(
        "/api/v3/library/albums?sort=name&order=asc&rule_group={}",
        encode_rule_query(rating_four)
    );
    let (_, b_ada) = get(ada(), &qs).await;
    let (_, b_bob) = get(bob(), &qs).await;
    assert_eq!(b_ada["total"], 2, "ada: {b_ada}");
    assert_eq!(b_bob["total"], 1, "bob: {b_bob}");
    assert_eq!(ids_of(b_bob["items"].as_array().unwrap()), vec!["al3"]);

    let letters_qs = format!(
        "/api/v3/library/albums/letters?sort=name&order=asc&rule_group={}",
        encode_rule_query(rating_four)
    );
    let (s_l, l_ada) = get(ada(), &letters_qs).await;
    let (_, l_bob) = get(bob(), &letters_qs).await;
    assert_eq!(s_l, StatusCode::OK);
    let sum_ada: u64 = l_ada["letters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["count"].as_u64().unwrap())
        .sum();
    let sum_bob: u64 = l_bob["letters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["count"].as_u64().unwrap())
        .sum();
    assert_eq!(sum_ada, 2);
    assert_eq!(sum_bob, 1);

    // 9. 400 validation rejects bad album rule groups.
    for invalid in [
        "bad-json",
        r#"{"match":"all","rules":[]}"#,
        r#"{"match":"all","rules":[{"field":"year","op":"between","min":2000,"max":1990}]}"#,
        r#"{"match":"all","rules":[{"field":"unknown","value":true}]}"#,
    ] {
        let (status, err) = get(
            ada(),
            &format!(
                "/api/v3/library/albums?rule_group={}",
                encode_rule_query(invalid)
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}: {err}");
        assert_eq!(err["error"]["code"], "INVALID_INPUT");
    }
}

/// Compound artist smart filters (`ArtistRuleGroup`) cover `rating` and
/// `favorite` across scopes, all three scope tab totals, `/letters`,
/// `sort=favorited`, cursor fingerprinting, account isolation, and 400
/// rejection of disallowed fields (`artist`, `genre`, `year`).
#[tokio::test]
async fn artists_smart_filters_cover_rules_scope_totals_letters_and_isolation() {
    let fixture = sqlite_fixture().await;
    seed(
        &fixture,
        "INSERT INTO auth_users (id, display_name, role, created_at) VALUES
          ('user-ada', 'Ada', 'user', 1),
          ('user-bob', 'Bob', 'user', 2);
         INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) VALUES
          ('a-guest', 'Guest Star', 'guest star', 'person', 50, 50);
         INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) VALUES
          ('t1', 1, 'a-guest', 'featured');
         INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at) VALUES
          ('user-ada', 'artist', 'a1', 5, 100),
          ('user-ada', 'artist', 'a2', 3, 200),
          ('user-ada', 'artist', 'a-guest', 4, 300),
          ('user-bob', 'artist', 'a2', 5, 400);
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) VALUES
          ('user-ada', 'artist', 'a1', 1000),
          ('user-ada', 'artist', 'a-guest', 2000),
          ('user-bob', 'artist', 'a2', 3000);",
    )
    .await;

    let beside = AuthRig::new("reads-library-smart-artists").await;
    let shared_deps = deps(&beside, fixture.runtime.db(), None);
    let ada = || app(shared_deps.clone(), Some(ADA));
    let bob = || app(shared_deps.clone(), Some(("user-bob", Role::User)));

    // 1. Seeded ALL: rating >= 4 -> a1 (album artist) + a-guest (contributor).
    let four_plus = r#"{"match":"all","rules":[{"field":"rating","op":"at_least","value":4}]}"#;
    let (status, all_res) = get(
        ada(),
        &format!(
            "/api/v3/library/artists?scope=all&sort=name&order=asc&rule_group={}",
            encode_rule_query(four_plus)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{all_res}");
    assert_eq!(all_res["total"], 2, "{all_res}");
    assert_eq!(all_res["album_artist_total"], 1, "{all_res}");
    assert_eq!(all_res["contributor_total"], 1, "{all_res}");
    assert_eq!(
        ids_of(all_res["items"].as_array().unwrap()),
        vec!["a1", "a-guest"]
    );

    // Scope=contributors narrows items and `total` to contributors while preserving both tab totals.
    let (status, contrib_res) = get(
        ada(),
        &format!(
            "/api/v3/library/artists?scope=contributors&sort=name&order=asc&rule_group={}",
            encode_rule_query(four_plus)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{contrib_res}");
    assert_eq!(contrib_res["total"], 1, "{contrib_res}");
    assert_eq!(contrib_res["album_artist_total"], 1, "{contrib_res}");
    assert_eq!(contrib_res["contributor_total"], 1, "{contrib_res}");
    assert_eq!(
        ids_of(contrib_res["items"].as_array().unwrap()),
        vec!["a-guest"]
    );

    // 2. favorites=true default sort (ArtistSort::Favorited, newest first: a-guest then a1).
    let (status, fav_res) = get(
        ada(),
        &format!(
            "/api/v3/library/artists?scope=all&favorites=true&rule_group={}",
            encode_rule_query(four_plus)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{fav_res}");
    assert_eq!(fav_res["total"], 2, "{fav_res}");
    assert_eq!(
        ids_of(fav_res["items"].as_array().unwrap()),
        vec!["a-guest", "a1"]
    );

    // 3. Catalog exclusion: favorite = false -> a2 (album artist) + a3 (contributor) for Ada.
    let not_fav = r#"{"match":"all","rules":[{"field":"favorite","value":false}]}"#;
    let (status, non_fav) = get(
        ada(),
        &format!(
            "/api/v3/library/artists?scope=all&sort=name&order=asc&rule_group={}",
            encode_rule_query(not_fav)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{non_fav}");
    assert_eq!(non_fav["total"], 2, "{non_fav}");
    assert_eq!(non_fav["album_artist_total"], 1, "{non_fav}");
    assert_eq!(non_fav["contributor_total"], 1, "{non_fav}");
    assert_eq!(
        ids_of(non_fav["items"].as_array().unwrap()),
        vec!["a2", "a3"]
    );

    // 4. Paging + cursor fingerprint mismatch rejection.
    let (status, p1) = get(
        ada(),
        &format!(
            "/api/v3/library/artists?scope=all&sort=name&order=asc&limit=1&rule_group={}",
            encode_rule_query(four_plus)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{p1}");
    let next = p1["next"].as_str().expect("next cursor");
    let (status, p2) = get(
        ada(),
        &format!(
            "/api/v3/library/artists?scope=all&sort=name&order=asc&limit=1&after={next}&rule_group={}",
            encode_rule_query(four_plus)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{p2}");
    assert_eq!(ids_of(p2["items"].as_array().unwrap()), vec!["a-guest"]);
    let (status, stale) = get(
        ada(),
        &format!(
            "/api/v3/library/artists?scope=all&sort=name&order=asc&limit=1&after={next}&rule_group={}",
            encode_rule_query(not_fav)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{stale}");
    assert_eq!(stale["error"]["code"], "INVALID_INPUT");

    // 5. Letters & account isolation (LocalCatalog::totals bypass for personal rules).
    let (s_bob, bob_res) = get(
        bob(),
        &format!(
            "/api/v3/library/artists?scope=all&sort=name&order=asc&rule_group={}",
            encode_rule_query(four_plus)
        ),
    )
    .await;
    assert_eq!(s_bob, StatusCode::OK);
    assert_eq!(bob_res["total"], 1, "bob: {bob_res}");
    assert_eq!(ids_of(bob_res["items"].as_array().unwrap()), vec!["a2"]);

    let letters_qs = format!(
        "/api/v3/library/artists/letters?scope=all&sort=name&order=asc&rule_group={}",
        encode_rule_query(four_plus)
    );
    let (_, l_ada) = get(ada(), &letters_qs).await;
    let (_, l_bob) = get(bob(), &letters_qs).await;
    let sum_ada: u64 = l_ada["letters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["count"].as_u64().unwrap())
        .sum();
    let sum_bob: u64 = l_bob["letters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["count"].as_u64().unwrap())
        .sum();
    assert_eq!(sum_ada, 2);
    assert_eq!(sum_bob, 1);

    // 6. Disallowed fields (`genre`, `artist`, `year`) return 400 INVALID_INPUT on /artists.
    for invalid in [
        r#"{"match":"all","rules":[{"field":"genre","op":"is","value":"Rock"}]}"#,
        r#"{"match":"all","rules":[{"field":"artist","op":"is","artist_id":"a1"}]}"#,
        r#"{"match":"all","rules":[{"field":"year","op":"is","value":1997}]}"#,
        r#"{"match":"all","rules":[]}"#,
    ] {
        let (status, err) = get(
            ada(),
            &format!(
                "/api/v3/library/artists?rule_group={}",
                encode_rule_query(invalid)
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}: {err}");
        assert_eq!(err["error"]["code"], "INVALID_INPUT");
    }
}

/// Personal listening history track rules (`play_count` and `last_played`) read
/// strictly from `library_play_history` (never `media_playback_events`,
/// `media_imported_listens`, or `catalog_user_play_marks`), enforce exact
/// `ManualClock` boundaries, pin `Cursor.at` across pages (rejecting expired,
/// future, or mismatched cursors), isolate accounts, and reject track-only
/// fields on `/albums` and `/artists`.
#[tokio::test]
async fn tracks_smart_filters_cover_listening_history_clock_pinning_and_isolation() {
    use droppedneedle_catalog::local::cursor::Cursor;
    use rusqlite::types::Value as SqlValue;

    let fixture = sqlite_fixture().await;
    let beside = AuthRig::new("reads-library-smart-history").await;
    let now_ms: i64 = 1_790_000_000_000;
    let day_ms: i64 = 86_400_000;
    beside.clock().set(now_ms);

    // Indexed fixture tracks (title ASC): t2 (Closer), t1 (Opener), t6 (Peak), t4 (Single).
    // Ada plays:
    // - t1: 3 plays (now - 40d, now - 20d, now - 5d)
    // - t2: 1 play  (now - 30d exact boundary)
    // - t4: 2 plays (now - 30d - 1ms, now - 60d)
    // - t6: 0 plays in library_play_history (only non-play rows in events/imports/marks)
    // Bob plays:
    // - t6: 4 plays (recent)
    let history_sql = format!(
        "INSERT INTO auth_users (id, display_name, role, created_at) VALUES
          ('user-ada', 'Ada', 'user', 1),
          ('user-bob', 'Bob', 'user', 2);
         INSERT INTO library_play_history
          (id, user_id, local_track_id, local_album_id, local_artist_id, track_name, artist_name, played_at) VALUES
          ('p-a1', 'user-ada', 't1', 'al1', 'a1', 'Opener', 'Aurora', {a1}),
          ('p-a2', 'user-ada', 't1', 'al1', 'a1', 'Opener', 'Aurora', {a2}),
          ('p-a3', 'user-ada', 't1', 'al1', 'a1', 'Opener', 'Aurora', {a3}),
          ('p-a4', 'user-ada', 't2', 'al1', 'a1', 'Closer', 'Aurora', {a4}),
          ('p-a5', 'user-ada', 't4', 'al2', 'a1', 'Single', 'Aurora', {a5}),
          ('p-a6', 'user-ada', 't4', 'al2', 'a1', 'Single', 'Aurora', {a6}),
          ('p-b1', 'user-bob', 't6', 'al3', 'a2', 'Peak', 'Boreal', {b1}),
          ('p-b2', 'user-bob', 't6', 'al3', 'a2', 'Peak', 'Boreal', {b2}),
          ('p-b3', 'user-bob', 't6', 'al3', 'a2', 'Peak', 'Boreal', {b3}),
          ('p-b4', 'user-bob', 't6', 'al3', 'a2', 'Peak', 'Boreal', {b4});
         INSERT INTO media_playback_events
          (id, user_id, local_track_id, track_name, artist_name, source, client, started_at, ended_at, listened_ms, duration_ms, ended_by, came_from, counted) VALUES
          ('ev-1', 'user-ada', 't6', 'Peak', 'Boreal', 'local', 'web', {ev_start}, {now_ms}, 200000, 220000, 'finished', 'library', 1);
         INSERT INTO media_imported_listens
          (user_id, listened_at, artist_name, track_name, imported_at) VALUES
          ('user-ada', {now_secs}, 'Boreal', 'Peak', {now_ms});
         INSERT INTO catalog_user_play_marks
          (user_id, local_track_id, marked_played_at) VALUES
          ('user-ada', 't6', {now_ms});",
        a1 = now_ms - 40 * day_ms,
        a2 = now_ms - 20 * day_ms,
        a3 = now_ms - 5 * day_ms,
        a4 = now_ms - 30 * day_ms,
        a5 = now_ms - 30 * day_ms - 1,
        a6 = now_ms - 60 * day_ms,
        b1 = now_ms - day_ms,
        b2 = now_ms - 2 * day_ms,
        b3 = now_ms - 3 * day_ms,
        b4 = now_ms - 4 * day_ms,
        ev_start = now_ms - 200_000,
        now_secs = now_ms / 1_000,
    );
    fixture
        .runtime
        .db()
        .write(
            droppedneedle_kernel::db::Lane::Foreground,
            "seed listening history",
            move |tx| -> Result<(), droppedneedle_kernel::db::DbError> {
                tx.execute_batch(&history_sql)?;
                Ok(())
            },
        )
        .await
        .expect("history seed");

    let shared_deps = deps(&beside, fixture.runtime.db(), None);
    let ada = || app(shared_deps.clone(), Some(ADA));
    let bob = || app(shared_deps.clone(), Some(("user-bob", Role::User)));

    // 1. play_count operators + proving events/imported listens/play marks never count (t6 stays 0).
    for (rule_json, expected) in [
        (
            r#"{"match":"all","rules":[{"field":"play_count","op":"is","value":0}]}"#,
            vec!["t6"],
        ),
        (
            r#"{"match":"all","rules":[{"field":"play_count","op":"is","value":1}]}"#,
            vec!["t2"],
        ),
        (
            r#"{"match":"all","rules":[{"field":"play_count","op":"at_least","value":2}]}"#,
            vec!["t1", "t4"],
        ),
        (
            r#"{"match":"all","rules":[{"field":"play_count","op":"at_most","value":0}]}"#,
            vec!["t6"],
        ),
        (
            r#"{"match":"all","rules":[{"field":"play_count","op":"at_most","value":1}]}"#,
            vec!["t2", "t6"],
        ),
        (
            r#"{"match":"all","rules":[{"field":"play_count","op":"between","min":1,"max":2}]}"#,
            vec!["t2", "t4"],
        ),
        (
            r#"{"match":"all","rules":[{"field":"play_count","op":"between","min":0,"max":1}]}"#,
            vec!["t2", "t6"],
        ),
    ] {
        let (status, body) = get(
            ada(),
            &format!(
                "/api/v3/library/tracks?sort=title&order=asc&rule_group={}",
                encode_rule_query(rule_json)
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{rule_json}: {body}");
        assert_eq!(body["total"], expected.len(), "{rule_json}: {body}");
        assert_eq!(
            ids_of(body["items"].as_array().unwrap()),
            expected,
            "{rule_json}: {body}"
        );
    }

    // 2. last_played exact ManualClock boundaries (in_last, not_in_last incl. never-played, never).
    let in_last_30 =
        r#"{"match":"all","rules":[{"field":"last_played","op":"in_last","days":30}]}"#;
    let not_in_last_30 =
        r#"{"match":"all","rules":[{"field":"last_played","op":"not_in_last","days":30}]}"#;
    let never_played = r#"{"match":"all","rules":[{"field":"last_played","op":"never"}]}"#;

    for (rule_json, expected) in [
        // t2 is at exact `now_ms - 30d` (included); t4 is 1ms older (excluded); t1 has -5d (included).
        (in_last_30, vec!["t2", "t1"]),
        // not_in_last 30 includes t6 (never played) + t4 (1ms older), excludes t1 (-5d) and t2 (exact).
        (not_in_last_30, vec!["t6", "t4"]),
        // never matches only t6 (ignoring media_playback_events, media_imported_listens, catalog_user_play_marks).
        (never_played, vec!["t6"]),
    ] {
        let (status, body) = get(
            ada(),
            &format!(
                "/api/v3/library/tracks?sort=title&order=asc&rule_group={}",
                encode_rule_query(rule_json)
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{rule_json}: {body}");
        assert_eq!(body["total"], expected.len(), "{rule_json}: {body}");
        assert_eq!(
            ids_of(body["items"].as_array().unwrap()),
            expected,
            "{rule_json}: {body}"
        );
    }

    // 3. Account isolation on tracks + /letters: Bob has 4 recent plays on t6 only.
    let (s_bob, b_bob) = get(
        bob(),
        &format!(
            "/api/v3/library/tracks?sort=title&order=asc&rule_group={}",
            encode_rule_query(in_last_30)
        ),
    )
    .await;
    assert_eq!(s_bob, StatusCode::OK, "{b_bob}");
    assert_eq!(b_bob["total"], 1);
    assert_eq!(ids_of(b_bob["items"].as_array().unwrap()), vec!["t6"]);

    let (_, l_ada) = get(
        ada(),
        &format!(
            "/api/v3/library/tracks/letters?sort=title&order=asc&rule_group={}",
            encode_rule_query(in_last_30)
        ),
    )
    .await;
    let (_, l_bob) = get(
        bob(),
        &format!(
            "/api/v3/library/tracks/letters?sort=title&order=asc&rule_group={}",
            encode_rule_query(in_last_30)
        ),
    )
    .await;
    let sum_letters = |body: &serde_json::Value| -> u64 {
        body["letters"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["count"].as_u64().unwrap())
            .sum()
    };
    assert_eq!(sum_letters(&l_ada), 2);
    assert_eq!(sum_letters(&l_bob), 1);

    // 4. Cursor.at clock pinning across pages on /library/tracks.
    let (status, page1) = get(
        ada(),
        &format!(
            "/api/v3/library/tracks?sort=title&order=asc&limit=1&rule_group={}",
            encode_rule_query(in_last_30)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page1}");
    assert_eq!(page1["total"], 2);
    assert_eq!(ids_of(page1["items"].as_array().unwrap()), vec!["t2"]);
    let cursor_p1 = page1["next"].as_str().expect("page 1 cursor").to_owned();

    // Advance ManualClock by 1ms: t2 is now 1ms outside 30d for fresh reads,
    // but following cursor_p1 stays pinned to `now_ms`.
    beside.clock().advance(1);
    let (_, fresh_after_tick) = get(
        ada(),
        &format!(
            "/api/v3/library/tracks?sort=title&order=asc&rule_group={}",
            encode_rule_query(in_last_30)
        ),
    )
    .await;
    assert_eq!(fresh_after_tick["total"], 1);
    assert_eq!(
        ids_of(fresh_after_tick["items"].as_array().unwrap()),
        vec!["t1"]
    );

    let (status, page2) = get(
        ada(),
        &format!(
            "/api/v3/library/tracks?sort=title&order=asc&limit=1&after={cursor_p1}&rule_group={}",
            encode_rule_query(in_last_30)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page2}");
    assert_eq!(page2["total"], 2, "pinned page 2 keeps page 1 total");
    assert_eq!(ids_of(page2["items"].as_array().unwrap()), vec!["t1"]);
    assert!(page2["next"].is_null());

    // Advance past 24h TTL -> expired cursor rejected with 400 INVALID_INPUT.
    beside.clock().set(now_ms + day_ms + 1);
    let (status, expired) = get(
        ada(),
        &format!(
            "/api/v3/library/tracks?sort=title&order=asc&limit=1&after={cursor_p1}&rule_group={}",
            encode_rule_query(in_last_30)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{expired}");
    assert_eq!(expired["error"]["code"], "INVALID_INPUT");

    // Clock behind cursor.at (future cursor) -> rejected with 400 INVALID_INPUT.
    beside.clock().set(now_ms - 1);
    let (status, future) = get(
        ada(),
        &format!(
            "/api/v3/library/tracks?sort=title&order=asc&limit=1&after={cursor_p1}&rule_group={}",
            encode_rule_query(in_last_30)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{future}");
    assert_eq!(future["error"]["code"], "INVALID_INPUT");

    // Non-clock rule group rejects a cursor carrying `at: Some(_)`; clock rule
    // group rejects a cursor missing `at`.
    beside.clock().set(now_ms);
    let play_at_least_1 =
        r#"{"match":"all","rules":[{"field":"play_count","op":"at_least","value":1}]}"#;
    let parsed_pc =
        droppedneedle_catalog::local::rules::TrackRuleGroup::parse_query(play_at_least_1)
            .expect("valid");
    let bad_clock_on_non_clock = Cursor {
        order: format!("tracks/Title/false/rg:{}", parsed_pc.canonical_hash()),
        seed: 0,
        at: Some(now_ms),
        key: vec![
            SqlValue::Text("closer".to_owned()),
            SqlValue::Text("t2".to_owned()),
        ],
    }
    .encode();
    let (status, err) = get(
        ada(),
        &format!(
            "/api/v3/library/tracks?sort=title&order=asc&limit=1&after={bad_clock_on_non_clock}&rule_group={}",
            encode_rule_query(play_at_least_1)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["code"], "INVALID_INPUT");

    let parsed_lp = droppedneedle_catalog::local::rules::TrackRuleGroup::parse_query(in_last_30)
        .expect("valid");
    let bad_missing_clock = Cursor {
        order: format!("tracks/Title/false/rg:{}", parsed_lp.canonical_hash()),
        seed: 0,
        at: None,
        key: vec![
            SqlValue::Text("closer".to_owned()),
            SqlValue::Text("t2".to_owned()),
        ],
    }
    .encode();
    let (status, err) = get(
        ada(),
        &format!(
            "/api/v3/library/tracks?sort=title&order=asc&limit=1&after={bad_missing_clock}&rule_group={}",
            encode_rule_query(in_last_30)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["code"], "INVALID_INPUT");

    // 5. Validation errors on tracks + 400 rejection on /albums and /artists.
    for invalid in [
        r#"{"match":"all","rules":[{"field":"play_count","op":"at_least","value":0}]}"#,
        r#"{"match":"all","rules":[{"field":"play_count","op":"between","min":5,"max":2}]}"#,
        r#"{"match":"all","rules":[{"field":"last_played","op":"never","days":7}]}"#,
        r#"{"match":"all","rules":[{"field":"last_played","op":"in_last","days":0}]}"#,
    ] {
        let (status, err) = get(
            ada(),
            &format!(
                "/api/v3/library/tracks?rule_group={}",
                encode_rule_query(invalid)
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}: {err}");
        assert_eq!(err["error"]["code"], "INVALID_INPUT");
    }
    for track_only in [
        r#"{"match":"all","rules":[{"field":"play_count","op":"at_least","value":1}]}"#,
        r#"{"match":"all","rules":[{"field":"last_played","op":"never"}]}"#,
    ] {
        for path in ["/api/v3/library/albums", "/api/v3/library/artists"] {
            let (status, err) = get(
                ada(),
                &format!("{path}?rule_group={}", encode_rule_query(track_only)),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "{path} {track_only}: {err}"
            );
            assert_eq!(err["error"]["code"], "INVALID_INPUT");
        }
    }
}

/// When a release group holds multiple live copies (FLAC `Pick::Shown` leader
/// plus a lower-bitrate MP3 second copy), `album_status` returns only the
/// leader copy's tracks and counts, and never lets the MP3 copy inflate
/// `track_count` or flip `below_cutoff` on a FLAC leader.
#[tokio::test]
async fn album_status_scopes_to_shown_leader_copy() {
    use droppedneedle_kernel::runtime_config::sections::DownloadPolicy;

    let fixture = sqlite_fixture().await;
    // `al1` (t1, FLAC, created_at=1000) already owns `rg1`.
    // Add `al3` (t4, MP3 128 kbps, newer created_at=2000) on the same release group `rg1`.
    seed(
        &fixture,
        "UPDATE local_tracks SET file_format = 'flac', bit_rate = 1000, bit_depth = 16 \
         WHERE id = 't1'; \
         UPDATE local_tracks SET file_format = 'mp3', bit_rate = 128, bit_depth = NULL \
         WHERE local_album_id = 'al3'; \
         INSERT INTO local_album_external_identities \
         (local_album_id, provider, release_group_mbid, decision_source, selected_at) \
         VALUES ('al3', 'musicbrainz', 'rg1', 'automatic', 2000);",
    )
    .await;

    let beside = AuthRig::new("reads-library-status-shown-leader").await;
    beside
        .config
        .save(DownloadPolicy {
            upgrade_allowed: true,
            quality_cutoff: "lossless".to_owned(),
            ..DownloadPolicy::default()
        })
        .await
        .expect("save download policy");

    let (status, body) = get(
        app(deps(&beside, fixture.runtime.db(), None), Some(ADA)),
        "/api/v3/library/albums/rg1/status",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["album_id"], "al1", "Pick::Shown leader copy: {body}");
    assert_eq!(
        body["track_count"], 2,
        "must count only the leader copy's tracks, not sum all copies: {body}"
    );
    let tracks = body["tracks"].as_array().expect("tracks array");
    assert_eq!(tracks.len(), 2, "{body}");
    for track in tracks {
        assert_eq!(track["album_id"], "al1", "only leader copy tracks: {body}");
        assert_eq!(
            track["below_cutoff"], false,
            "MP3 second copy must not bleed below_cutoff into FLAC leader: {body}"
        );
    }
}

/// `/api/v3/library/tracks/{id}/lyrics` exposes word cues (with UTF-8-safe
/// Rust slicing preserving inter-cue whitespace and leading/trailing text),
/// line end times, singers, background vocals, and translation layers for
/// TTML/word-synced tracks, while omitting empty optional fields on plain LRC.
#[tokio::test]
async fn lyrics_route_exposes_word_cues_agents_layers_and_omits_empty_for_plain_lrc() {
    use droppedneedle_library::tags::TrackFile;
    use droppedneedle_library::tags::lyrics::{parse_lyrics, read_ttml_file};

    let fixture_root =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/library");
    let ttml_path = fixture_root.join("lyrics_words.ttml");
    let ttml_lyrics = read_ttml_file(TrackFile::new(&fixture_root, &ttml_path))
        .expect("committed lyrics_words.ttml parses");

    let plain_lrc = parse_lyrics(
        None,
        Some("[00:01.00]Plain line one\n[00:04.50]Plain line two"),
    )
    .expect("plain lrc parses")
    .expect("plain lrc has lines");

    let unicode_lyrics = Lyrics::from_lines(vec![LineInput {
        start_ms: Some(1_000),
        end_ms: Some(3_000),
        pieces: vec![
            Piece::plain("(intro) "),
            Piece::timed("東京", 1_000, Some(1_800)),
            Piece::plain(" "),
            Piece::timed("🎵", 2_000, Some(2_600)),
            Piece::plain("!"),
        ],
    }])
    .expect("unicode line builds");

    let fixture = sqlite_fixture().await;
    let beside = AuthRig::new("reads-library-word-lyrics").await;

    let scripted = ScriptedLyrics(HashMap::from([
        ("t1".to_owned(), ttml_lyrics),
        ("t2".to_owned(), plain_lrc),
    ]));
    let router = app(
        deps(&beside, fixture.runtime.db(), Some(Arc::new(scripted))),
        Some(ADA),
    );

    // 1. Rich TTML track: word cues, duet agents, background vocals, and French translation layer.
    let (status, body) = get(router.clone(), "/api/v3/library/tracks/t1/lyrics").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["is_synced"], true);

    let agents = body["agents"].as_array().expect("agents present");
    assert_eq!(agents.len(), 3, "{body}");
    assert_eq!(agents[0]["role"], "main");
    assert_eq!(agents[0]["name"], "Singer One");
    assert_eq!(agents[1]["role"], "voice");
    assert_eq!(agents[1]["name"], "Singer Two");
    assert_eq!(agents[2]["role"], "bg");
    assert!(
        agents[2].get("name").is_none(),
        "unnamed bg agent omits name"
    );

    let lines = body["lines"].as_array().expect("lines array");
    assert_eq!(lines.len(), 3, "{body}");

    // Line 0 (L1): multi-byte UTF-8 ("Wörd" + "ing" + " " + "two") plus bg "(echo)".
    assert_eq!(lines[0]["start_seconds"], 1.0);
    assert_eq!(lines[0]["end_seconds"], 4.0);
    let cue_lines0 = lines[0]["cue_lines"].as_array().expect("L1 cue_lines");
    assert_eq!(cue_lines0.len(), 2, "L1 has main + bg cue lines: {body}");
    assert_eq!(cue_lines0[0]["agent"], 0);
    assert_eq!(cue_lines0[0]["text"], "Wörding two");
    let words0: Vec<(&str, f64, f64)> = cue_lines0[0]["words"]
        .as_array()
        .expect("L1 main words")
        .iter()
        .map(|w| {
            (
                w["text"].as_str().expect("word text"),
                w["start_seconds"].as_f64().expect("start"),
                w["end_seconds"].as_f64().expect("end"),
            )
        })
        .collect();
    assert_eq!(
        words0,
        vec![
            ("Wörd", 1.0, 1.5),
            ("ing", 1.5, 2.0),
            (" ", 2.0, 2.0),
            ("two", 2.0, 2.5),
        ]
    );
    let rejoined0: String = words0.iter().map(|(text, _, _)| *text).collect();
    assert_eq!(rejoined0, "Wörding two");

    assert_eq!(cue_lines0[1]["agent"], 2);
    assert_eq!(cue_lines0[1]["text"], "(echo)");
    assert_eq!(cue_lines0[1]["words"][0]["text"], "(echo)");
    assert_eq!(cue_lines0[1]["words"][0]["start_seconds"], 3.0);
    assert_eq!(cue_lines0[1]["words"][0]["end_seconds"], 4.5);

    // Line 1 (L2): secondary singer v2 ("Rock" + " " + "& roll").
    assert_eq!(lines[1]["start_seconds"], 5.0);
    assert_eq!(lines[1]["end_seconds"], 6.5);
    assert_eq!(lines[1]["cue_lines"][0]["agent"], 1);
    let rejoined1: String = lines[1]["cue_lines"][0]["words"]
        .as_array()
        .expect("L2 words")
        .iter()
        .map(|w| w["text"].as_str().expect("text"))
        .collect();
    assert_eq!(rejoined1, "Rock & roll");

    // Translation layer (fr).
    let layers = body["layers"].as_array().expect("layers present");
    assert_eq!(layers.len(), 1, "{body}");
    assert_eq!(layers[0]["kind"], "translation");
    assert_eq!(layers[0]["lang"], "fr");
    let layer_texts: Vec<&str> = layers[0]["lines"]
        .as_array()
        .expect("layer lines")
        .iter()
        .map(|l| l["text"].as_str().expect("text"))
        .collect();
    assert_eq!(layer_texts, vec!["Un", "Deux mots", "Exacte"]);

    // 2. Plain line-synced LRC: empty word/agent/layer/end fields are omitted (0 extra bytes).
    let (plain_status, plain_body) = get(router, "/api/v3/library/tracks/t2/lyrics").await;
    assert_eq!(plain_status, StatusCode::OK, "{plain_body}");
    let plain_obj = plain_body.as_object().expect("lyrics json object");
    assert!(
        plain_obj.get("agents").is_none(),
        "plain LRC omits agents: {plain_body}"
    );
    assert!(
        plain_obj.get("layers").is_none(),
        "plain LRC omits layers: {plain_body}"
    );
    for line in plain_body["lines"].as_array().expect("plain lines") {
        let line_obj = line.as_object().expect("line object");
        assert!(
            line_obj.get("end_seconds").is_none(),
            "plain LRC omits end_seconds: {line}"
        );
        assert!(
            line_obj.get("cue_lines").is_none(),
            "plain LRC omits cue_lines: {line}"
        );
    }

    // 3. Leading, inter-cue, and trailing multi-byte UTF-8 (CJK + emoji) segments survive intact.
    let unicode_router = app(
        deps(
            &beside,
            fixture.runtime.db(),
            Some(Arc::new(ScriptedLyrics(HashMap::from([(
                "t1".to_owned(),
                unicode_lyrics,
            )])))),
        ),
        Some(ADA),
    );
    let (u_status, u_body) = get(unicode_router, "/api/v3/library/tracks/t1/lyrics").await;
    assert_eq!(u_status, StatusCode::OK, "{u_body}");
    let u_words: Vec<&str> = u_body["lines"][0]["cue_lines"][0]["words"]
        .as_array()
        .expect("unicode words")
        .iter()
        .map(|w| w["text"].as_str().expect("text"))
        .collect();
    assert_eq!(u_words, vec!["(intro) ", "東京", " ", "🎵", "!"]);
    assert_eq!(u_words.concat(), "(intro) 東京 🎵!");
}

/// Verifies:
/// 1. `mine_track_count` is `Some(k)` for own-mode partial albums and whole-mode
///    albums with single-track removals, and `None` when the user holds every
///    indexed track of the album.
/// 2. When a whole-mode user removes `t1` of a 2-track album and `t2` leaves the
///    server, `stats`, `genres`, `albums/formats`, and `decades` agree (both via
///    defense-in-depth song-delta queries and after `drop_emptied`), and no album
///    appears with `mine_track_count: Some(0)`.
/// 3. Switching a whole-mode user to restricted `own` mode via the production
///    `PUT /api/v3/admin/users/{id}/library` route seeds mixed approved and
///    unapproved songs on the same album and >500 total written track marks cleanly.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mine_track_count_whole_emptied_and_switch_chunking() {
    let rig = TestApp::start("reads-mine-count-whole-empty").await;
    let admin = rig.login_admin().await;
    let ada = rig.login_user("ada").await;
    let bob = rig.login_user("bob").await;
    let admin_hdr = [("authorization", admin.as_str())];
    let ada_hdr = [("authorization", ada.authorization.as_str())];
    let bob_hdr = [("authorization", bob.authorization.as_str())];

    rig.seed(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
           VALUES ('ar-a', 'Artist A', 'artist a', 'group', 1, 1), \
                  ('ar-b', 'Artist B', 'artist b', 'group', 1, 1); \
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
           album_artist_name, album_artist_name_folded, album_artist_id, year, primary_format, \
           grouping_source, created_at, updated_at) VALUES \
           ('al-1', 'root', 'k1', 'Album One', 'album one', 'Artist A', 'artist a', 'ar-a', \
            1994, 'flac', 'automatic', 10, 10), \
           ('al-2', 'root', 'k2', 'Album Two', 'album two', 'Artist B', 'artist b', 'ar-b', \
            2005, 'mp3', 'automatic', 20, 20); \
         INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) \
           VALUES ('al-1', 0, 'ar-a', 'main'), ('al-2', 0, 'ar-b', 'main'); \
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, \
           file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, artist_name, \
           artist_name_folded, album_title, album_title_folded, album_artist_name, \
           album_artist_name_folded, track_number, duration_seconds, file_format, availability, \
           ingest_source, imported_at, membership_source) VALUES \
           ('t1', 'al-1', 'root', '/m/1.flac', '1.flac', 'h1', 1000, 1, 's1', 'One', 'one', \
            'Artist A', 'artist a', 'Album One', 'album one', 'Artist A', 'artist a', 1, 180.0, \
            'flac', 'indexed', 'scan', 1, 'automatic'), \
           ('t2', 'al-1', 'root', '/m/2.flac', '2.flac', 'h2', 2000, 1, 's2', 'Two', 'two', \
            'Artist A', 'artist a', 'Album One', 'album one', 'Artist A', 'artist a', 2, 180.0, \
            'flac', 'indexed', 'scan', 1, 'automatic'), \
           ('t3', 'al-2', 'root', '/m/3.mp3', '3.mp3', 'h3', 3000, 1, 's3', 'Three', 'three', \
            'Artist B', 'artist b', 'Album Two', 'album two', 'Artist B', 'artist b', 1, 200.0, \
            'mp3', 'indexed', 'scan', 1, 'automatic'); \
         INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
           VALUES ('t1', 0, 'ar-a', 'main'), ('t2', 0, 'ar-a', 'main'), ('t3', 0, 'ar-b', 'main'); \
         INSERT INTO local_track_genres (local_track_id, position, name, folded_name, source) \
           VALUES ('t1', 0, 'Shoegaze', 'shoegaze', 'local'), \
                  ('t2', 0, 'Shoegaze', 'shoegaze', 'local'), \
                  ('t3', 0, 'Ambient', 'ambient', 'local');",
    )
    .await;

    // 1. Verify mine_track_count for:
    // - own-mode Ada holding partial al-1 (1 of 2) and complete al-2 (1 of 1)
    // - whole-mode Bob after removing t1 of al-1 (1 of 2) while holding complete al-2
    rig.seed(format!(
        "UPDATE auth_users SET library_mode = 'own' WHERE id = '{ada_id}'; \
         INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) VALUES \
           ('{ada_id}', 'al-1', 'added', 100), ('{ada_id}', 'al-2', 'added', 100); \
         INSERT INTO library_user_partial_albums (user_id, local_album_id) \
           VALUES ('{ada_id}', 'al-1'); \
         INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) \
           VALUES ('{ada_id}', 't2', 'absent', 100), \
                  ('{bob_id}', 't1', 'removed', 100);",
        ada_id = ada.user_id,
        bob_id = bob.user_id,
    ))
    .await;

    for (who, hdr) in [
        ("ada (own partial)", &ada_hdr),
        ("bob (whole single-track removal)", &bob_hdr),
    ] {
        let (st, list) = rig
            .call("GET", "/api/v3/library/albums?limit=20", hdr, None)
            .await;
        assert_eq!(st, StatusCode::OK, "{who}: {list}");
        let by_id: HashMap<String, Value> = list["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|a| (a["id"].as_str().unwrap().to_owned(), a.clone()))
            .collect();
        assert_eq!(
            by_id["al-1"]["mine_track_count"],
            serde_json::json!(1),
            "{who}: partial/trimmed al-1 must expose mine_track_count = 1"
        );
        assert!(
            by_id["al-2"].get("mine_track_count").is_none()
                || by_id["al-2"]["mine_track_count"].is_null(),
            "{who}: complete al-2 must omit/null mine_track_count: {}",
            by_id["al-2"]
        );
    }

    // 2. Whole-mode Bob removed t1 of al-1; now t2 leaves disk (marked missing).
    // First test defense-in-depth song-delta tallies even BEFORE drop_emptied runs,
    // then run drop_emptied and verify al-1 is gone (no mine_track_count: 0 ghost)
    // and stats/genres/formats/decades all agree!
    rig.seed(
        "UPDATE local_tracks SET availability = 'missing' WHERE id = 't2'; \
         UPDATE library_catalog_revision SET value = value + 1 WHERE singleton = 1;",
    )
    .await;
    for phase in [
        "before drop_emptied (song-delta defense)",
        "after drop_emptied (root cause)",
    ] {
        if phase.starts_with("after") {
            rig.seed_tx(|tx| {
                droppedneedle_library::holdings::drop_emptied(tx, "al-1")?;
                tx.execute(
                    "UPDATE library_catalog_revision SET value = value + 1 WHERE singleton = 1",
                    [],
                )?;
                Ok::<_, rusqlite::Error>(())
            })
            .await
            .expect("drop_emptied");
        }
        let (st, stats) = rig
            .call("GET", "/api/v3/library/stats", &bob_hdr, None)
            .await;
        assert_eq!(st, StatusCode::OK, "{phase}: {stats}");
        assert_eq!(
            stats["total_albums"], 1,
            "{phase}: stats total_albums: {stats}"
        );
        assert_eq!(
            stats["total_artists"], 1,
            "{phase}: stats total_artists: {stats}"
        );
        assert_eq!(
            stats["total_tracks"], 1,
            "{phase}: stats total_tracks: {stats}"
        );

        let (st, genres) = rig
            .call("GET", "/api/v3/library/genres", &bob_hdr, None)
            .await;
        assert_eq!(st, StatusCode::OK, "{phase}: {genres}");
        assert_eq!(
            genres["items"].as_array().expect("genres").len(),
            1,
            "{phase}: only Ambient remains: {genres}"
        );
        assert_eq!(genres["items"][0]["name"], "Ambient");

        let (st, formats) = rig
            .call("GET", "/api/v3/library/albums/formats", &bob_hdr, None)
            .await;
        assert_eq!(st, StatusCode::OK, "{phase}: {formats}");
        let fmt_items = formats["items"].as_array().expect("formats");
        assert_eq!(
            fmt_items.len(),
            1,
            "{phase}: only mp3 album format remains: {formats}"
        );
        assert_eq!(fmt_items[0]["format"], "mp3");
        assert_eq!(fmt_items[0]["album_count"], 1);

        let (st, decades) = rig
            .call("GET", "/api/v3/library/decades", &bob_hdr, None)
            .await;
        assert_eq!(st, StatusCode::OK, "{phase}: {decades}");
        let dec_items = decades["items"].as_array().expect("decades");
        assert_eq!(
            dec_items.len(),
            1,
            "{phase}: only 2000s decade remains: {decades}"
        );
        assert_eq!(dec_items[0]["decade"], 2000);
        assert_eq!(dec_items[0]["album_count"], 1);
    }
    let (st, bob_albums) = rig
        .call("GET", "/api/v3/library/albums?limit=20", &bob_hdr, None)
        .await;
    assert_eq!(st, StatusCode::OK, "{bob_albums}");
    assert_eq!(
        bob_albums["total"], 1,
        "no 0-track ghost album: {bob_albums}"
    );
    assert_eq!(bob_albums["items"][0]["id"], "al-2");

    // 3. Real production switch seeding (`PUT /api/v3/admin/users/{id}/library`)
    // with mixed approved + unapproved songs on the same album AND >500 total
    // written track marks across albums (including non-indexed tracks).
    let carol = rig.login_user("carol").await;
    let carol_id = carol.user_id.clone();
    {
        let mut sql = String::from(
            "INSERT INTO catalog_playlists (id, user_id, name, created_at, updated_at) \
               VALUES ('pl-carol', '__CAROL__', 'Carol Mix', 100, 100);",
        )
        .replace("__CAROL__", &carol_id);
        let mut pos = 0;
        // 30 albums x 20 tracks each = 600 total tracks (>500 written track marks).
        // Album 0 has BOTH an approved track request (t0-0) and an unapproved playlist
        // track (t0-1), plus 18 unseeded tracks (including 5 missing tracks counted in
        // total local_tracks by MARK_OTHERS).
        for a in 0..30usize {
            let aid = format!("sw-al-{a:02}");
            sql.push_str(&format!(
                "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                   album_artist_name, album_artist_name_folded, album_artist_id, grouping_source, \
                   created_at, updated_at) VALUES \
                   ('{aid}', 'root', '{aid}', '{aid}', '{aid}', 'Artist A', 'artist a', 'ar-a', \
                    'automatic', 100, 100);"
            ));
            for t in 0..20usize {
                let tid = format!("sw-t-{a:02}-{t:02}");
                let avail = if t >= 15 { "missing" } else { "indexed" };
                sql.push_str(&format!(
                    "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
                       path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
                       artist_name, artist_name_folded, album_title, album_title_folded, \
                       album_artist_name, album_artist_name_folded, track_number, duration_seconds, \
                       file_format, availability, ingest_source, imported_at, membership_source) VALUES \
                       ('{tid}', '{aid}', 'root', '/m/{tid}.flac', '{tid}.flac', '{tid}', 1000, 1, \
                        's', '{tid}', '{tid}', 'Artist A', 'artist a', '{aid}', '{aid}', 'Artist A', \
                        'artist a', {}, 180.0, 'flac', '{avail}', 'scan', 1, 'automatic');",
                    t + 1
                ));
            }
            // Seed track 0 as an approved song request (dispatch_authorized = 1).
            let rec = format!("rec-approved-{a:02}");
            sql.push_str(&format!(
                "INSERT INTO local_track_external_identities (local_track_id, provider, recording_mbid, \
                   decision_source, selected_at) VALUES ('sw-t-{a:02}-00', 'musicbrainz', '{rec}', 'manual', 1); \
                 INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, request_kind, \
                   artist_name, album_title, requested_at, status, user_id, dispatch_authorized) VALUES \
                   ('{rec}', '{rec}', 'track', 'Artist A', '{aid}', 100, 'imported', '{carol_id}', 1); \
                 INSERT INTO request_history_requesters (user_id, musicbrainz_id_lower, requested_at) \
                   VALUES ('{carol_id}', '{rec}', 100);"
            ));
            // Also seed track 1 on album 0 as an UNAPPROVED playlist track (mixed approval on same album!).
            if a == 0 {
                pos += 1;
                sql.push_str(&format!(
                    "INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, \
                       artist_name, album_name, source_type, created_at, library_file_id) VALUES \
                       ('pe-{pos}', 'pl-carol', {pos}, 'sw-t-00-01', 'Artist A', '{aid}', 'local', \
                        100, 'sw-t-00-01');"
                ));
            }
        }
        rig.seed(sql).await;
    }

    let (st, switched) = rig
        .call(
            "PUT",
            &format!("/api/v3/admin/users/{carol_id}/library"),
            &admin_hdr,
            Some(serde_json::json!({
                "library_mode": "own",
                "adds_need_approval": true,
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{switched}");
    assert_eq!(switched["library_mode"], "own");
    assert_eq!(switched["adds_need_approval"], true);

    let db = rig.db();
    let partials: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_user_partial_albums WHERE user_id = ?1",
            [&carol_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(partials, 30, "all 30 albums seeded in part across chunks");
    let total_marks: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_user_track_marks WHERE user_id = ?1",
            [&carol_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        total_marks,
        30 * 19,
        "all 570 non-approved tracks marked (including missing tracks and mixed-approval asked mark)"
    );
    let mixed_asked_state: String = db
        .query_row(
            "SELECT state FROM library_user_track_marks \
             WHERE user_id = ?1 AND local_track_id = 'sw-t-00-01'",
            [&carol_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        mixed_asked_state, "asked",
        "unapproved song on same album as approved song must wait as asked"
    );
    let approved_mark: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_user_track_marks \
             WHERE user_id = ?1 AND local_track_id = 'sw-t-00-00'",
            [&carol_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        approved_mark, 0,
        "approved song on mixed album is owned immediately"
    );
}
