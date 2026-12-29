//! Compat over the real catalog: Subsonic and Jellyfin read the scanned
//! library from SQLite, and playlists and favorites are one set of rows
//! shared with the native routes and the Navidrome m3u export.

use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use droppedneedle_auth::users::roles::Role;
use droppedneedle_catalog::collections::CollectionsState;
use droppedneedle_catalog::collections::db::CollectionsDb;
use droppedneedle_catalog::collections::models::{AddTracksBody, CreatePlaylistBody, TrackInput};
use droppedneedle_catalog::collections::service::CollectionsService;
use droppedneedle_catalog::wiring::CatalogSetup;
use droppedneedle_compat::audio::GatewayAudio;
use droppedneedle_compat::jellyfin::builders::LIBRARY_INTERNAL_ID;
use droppedneedle_compat::jellyfin::ids::JellyfinIds;
use droppedneedle_compat::jellyfin::library::{CatalogIds, JellyfinLibrary};
use droppedneedle_compat::jellyfin::{JellyfinState, routes};
use droppedneedle_compat::library::CompatLibrary;
use droppedneedle_compat::playback::CompatPlayback;
use droppedneedle_compat::settings::LiveSettings;
use droppedneedle_compat::shared::address::ListenerConfig;
use droppedneedle_kernel::config::TrustedProxies;
use droppedneedle_kernel::db::{DbRuntime, Lane};
use droppedneedle_kernel::platform::Platform;
use droppedneedle_kernel::runtime_config::Crypto;
use droppedneedle_kernel::runtime_config::sections::ConnectApps;
use droppedneedle_library::wiring::LibrarySetup;
use serde_json::{Value, json};
use tower::ServiceExt as _;

use crate::common::ScratchDir;
use crate::common::auth::AuthRig;
use crate::common::compat::{CompatApp, rest};

/// One album by Portishead with one track, as a scan writes them.
pub(crate) const LIBRARY: &str = "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
    VALUES ('art-1', 'Portishead', 'portishead', 'group', 1, 1); \
    INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_name, \
    album_artist_name_folded, album_artist_id, year, grouping_source, created_at, updated_at) \
    VALUES ('alb-1', 'root', 'k1', 'Dummy', 'dummy', 'Portishead', 'portishead', 'art-1', 1994, \
    'automatic', 1, 1); \
    INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, \
    file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, artist_name, \
    artist_name_folded, album_title, album_title_folded, album_artist_name, \
    album_artist_name_folded, track_number, genre, genre_folded, duration_seconds, \
    file_format, ingest_source, imported_at, membership_source) \
    VALUES ('trk-1', 'alb-1', 'root', '/music/dummy/01.flac', 'dummy/01.flac', 'h1', 1000, 1, \
    'r1', 'Mysterons', 'mysterons', 'Portishead', 'portishead', 'Dummy', 'dummy', 'Portishead', \
    'portishead', 1, 'Trip Hop', 'trip hop', 305.0, 'flac', 'scan', 1, 'automatic'); \
    INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
    VALUES ('trk-1', 0, 'art-1', 'main'); \
    INSERT INTO local_track_genres (local_track_id, position, name, folded_name, source) \
    VALUES ('trk-1', 0, 'Trip Hop', 'trip hop', 'local');";

/// The whole app with both protocols on, over the seeded catalog.
async fn app(tag: &str) -> CompatApp {
    let rig = CompatApp::unscanned(tag).await;
    rig.app.seed(LIBRARY).await;
    rig
}

/// The JSON answer of a Subsonic app signed in as the player.
async fn subsonic(rig: &CompatApp, endpoint: &str, pairs: &[(&str, &str)]) -> String {
    subsonic_as(rig, &rig.subsonic_auth("catalog"), endpoint, pairs).await
}

/// The JSON answer of a Subsonic app signed in with `auth`.
async fn subsonic_as(
    rig: &CompatApp,
    auth: &str,
    endpoint: &str,
    pairs: &[(&str, &str)],
) -> String {
    let mut url = reqwest::Url::parse("http://test.local/").expect("base parses");
    url.query_pairs_mut().extend_pairs(pairs);
    let call = format!("{endpoint}?{}", url.query().unwrap_or(""));
    let uri = rest(&call, auth);
    let (status, _, body) =
        crate::common::through_busy(|| rig.app.raw("GET", &uri, &[], None)).await;
    assert_eq!(status, StatusCode::OK, "{endpoint}");
    String::from_utf8(body).expect("utf-8 answer")
}

/// A Jellyfin `Items` page for the player: the item names and the total.
async fn jellyfin_items(rig: &CompatApp, query: &str) -> (Vec<Value>, u64) {
    let token = rig.jellyfin_auth();
    let (status, body) = rig
        .app
        .call_through_busy(
            "GET",
            &format!("/jellyfin/Items?Recursive=true&{query}"),
            &[("X-Emby-Authorization", token.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    (
        body["Items"].as_array().expect("items").clone(),
        body["TotalRecordCount"].as_u64().expect("total"),
    )
}

/// The `authorization` header value of a new account called `name`.
async fn native(rig: &CompatApp, name: &str) -> String {
    rig.app.login_user(name).await.authorization
}

/// The player's `authorization` header value.
async fn player(rig: &CompatApp) -> String {
    let (status, body) = rig
        .app
        .call(
            "POST",
            "/api/v3/auth/login",
            &[],
            Some(json!({
                "username": crate::common::compat::PLAYER,
                "password": format!("{}-password-1234", crate::common::compat::PLAYER),
                "transport": "bearer",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    format!("Bearer {}", body["token"].as_str().expect("session token"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subsonic_and_jellyfin_read_the_scanned_library() {
    let rig = app("compat-catalog-read").await;

    let album = subsonic(&rig, "getAlbum", &[("id", "al-alb-1")]).await;
    assert!(album.contains("\"title\":\"Mysterons\""), "{album}");
    assert!(album.contains("\"id\":\"tr-trk-1\""), "{album}");
    let artists = subsonic(&rig, "getArtists", &[]).await;
    assert!(artists.contains("Portishead"), "{artists}");
    let found = subsonic(&rig, "search3", &[("query", "myster")]).await;
    assert!(found.contains("tr-trk-1"), "{found}");
    let genre = subsonic(&rig, "getSongsByGenre", &[("genre", "Trip Hop")]).await;
    assert!(genre.contains("tr-trk-1"), "{genre}");

    let (tracks, total) =
        jellyfin_items(&rig, "IncludeItemTypes=Audio&SearchTerm=myster&Limit=10").await;
    assert_eq!((total, tracks[0]["Name"].as_str()), (1, Some("Mysterons")));
    let (albums, total) = jellyfin_items(
        &rig,
        "IncludeItemTypes=MusicAlbum&SortBy=DateCreated&SortOrder=Descending&Limit=1",
    )
    .await;
    assert_eq!((total, albums[0]["Name"].as_str()), (1, Some("Dummy")));
    let (played, total) = jellyfin_items(
        &rig,
        "IncludeItemTypes=Audio&SortBy=PlayCount&SortOrder=Descending&Limit=10",
    )
    .await;
    assert_eq!((played.len(), total), (1, 1), "history sorts keep unplayed");
    rig.stop().await;
}

/// The MusicBrainz release the seeded Portishead album is matched to:
/// one CD of two tracks.
const RELEASE_CD: &str = "6b1c7d8a-5f0e-4cd3-8e8f-0c1d3a7b9f65";

/// Beside [`LIBRARY`]: the Portishead album matched to [`RELEASE_CD`],
/// its one file tagged as one of ten; a two-disc album whose files are
/// tagged three and four tracks per disc; and an album whose files carry
/// no total.
const RELEASE_COUNTS: &str = "INSERT INTO local_album_external_identities \
    (local_album_id, provider, release_group_mbid, release_mbid, decision_source, selected_at) \
    VALUES ('alb-1', 'musicbrainz', '0d5b0aa2-4e5d-4a54-8a3d-8a7a8f0e0e01', \
    '6b1c7d8a-5f0e-4cd3-8e8f-0c1d3a7b9f65', 'manual', 1); \
    INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_name, \
    album_artist_name_folded, album_artist_id, year, grouping_source, created_at, updated_at) \
    VALUES ('alb-2', 'root', 'k2', 'Third', 'third', 'Portishead', 'portishead', 'art-1', 2008, \
    'automatic', 2, 2), \
    ('alb-3', 'root', 'k3', 'Roseland', 'roseland', 'Portishead', 'portishead', 'art-1', 1998, \
    'automatic', 3, 3); \
    INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, \
    file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, artist_name, \
    artist_name_folded, album_title, album_title_folded, album_artist_name, \
    album_artist_name_folded, disc_number, track_number, genre, genre_folded, duration_seconds, \
    file_format, ingest_source, imported_at, membership_source) VALUES \
    ('trk-2', 'alb-2', 'root', '/music/third/1-01.flac', 'third/1-01.flac', 'h2', 1000, 1, \
    'r2', 'Silence', 'silence', 'Portishead', 'portishead', 'Third', 'third', 'Portishead', \
    'portishead', 1, 1, 'Trip Hop', 'trip hop', 299.0, 'flac', 'scan', 1, 'automatic'), \
    ('trk-3', 'alb-2', 'root', '/music/third/2-01.flac', 'third/2-01.flac', 'h3', 1000, 1, \
    'r3', 'Machine Gun', 'machine gun', 'Portishead', 'portishead', 'Third', 'third', \
    'Portishead', 'portishead', 2, 1, 'Trip Hop', 'trip hop', 286.0, 'flac', 'scan', 1, \
    'automatic'), \
    ('trk-4', 'alb-3', 'root', '/music/roseland/01.flac', 'roseland/01.flac', 'h4', 1000, 1, \
    'r4', 'Humming', 'humming', 'Portishead', 'portishead', 'Roseland', 'roseland', \
    'Portishead', 'portishead', 1, 1, 'Trip Hop', 'trip hop', 380.0, 'flac', 'scan', 1, \
    'automatic'); \
    INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
    VALUES ('trk-2', 0, 'art-1', 'main'), ('trk-3', 0, 'art-1', 'main'), \
    ('trk-4', 0, 'art-1', 'main'); \
    INSERT INTO local_track_genres (local_track_id, position, name, folded_name, source) \
    VALUES ('trk-2', 0, 'Trip Hop', 'trip hop', 'local'), \
    ('trk-3', 0, 'Trip Hop', 'trip hop', 'local'), \
    ('trk-4', 0, 'Trip Hop', 'trip hop', 'local'); \
    INSERT INTO local_track_edition_tags (local_track_id, total_discs, total_tracks) VALUES \
    ('trk-1', NULL, 10), ('trk-2', 2, 3), ('trk-3', 2, 4), ('trk-4', NULL, NULL);";

/// A MusicBrainz stand-in serving [`RELEASE_CD`] and counting the
/// requests it gets.
async fn musicbrainz_stand_in() -> (
    String,
    tokio::task::JoinHandle<()>,
    Arc<std::sync::atomic::AtomicUsize>,
) {
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = asked.clone();
    let mut release: Value = serde_json::from_str(
        &std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/catalog/mb_release_cd.json"
        ))
        .expect("release fixture reads"),
    )
    .expect("release fixture parses");
    // The CD's bonus DVD: three videos no download ever fetches.
    release["media"].as_array_mut().expect("media").push(json!({
        "position": 2,
        "format": "DVD-Video",
        "track-count": 3,
        "track-offset": 0,
        "tracks": (1..=3).map(|position| json!({
            "id": format!("d1b2c3d4-000{position}-4e5f-8a9b-0c1d2e3f4a5b"),
            "position": position,
            "number": position.to_string(),
            "title": format!("Video {position}"),
        })).collect::<Vec<_>>(),
    }));
    let release = release.to_string();
    let answer = axum::routing::get(move || {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let release = release.clone();
        async move { ([("content-type", "application/json")], release) }
    });
    // Either source the settings may name: MusicBrainz itself or its mirror.
    let app = axum::Router::new()
        .route(
            &format!("/musicbrainz/release/{RELEASE_CD}"),
            answer.clone(),
        )
        .route(&format!("/brainzmash/release/{RELEASE_CD}"), answer);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("stand-in binds");
    let base = format!("http://{}", listener.local_addr().expect("address"));
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("stand-in serves");
    });
    (base, server, asked)
}

/// The XML `getAlbum` answer for album `id`.
async fn album_xml(rig: &CompatApp, id: &str) -> String {
    let uri = rest(
        &format!("getAlbum?id={id}"),
        &rig.subsonic_auth("catalog").replace("f=json", "f=xml"),
    );
    let (status, _, body) =
        crate::common::through_busy(|| rig.app.raw("GET", &uri, &[], None)).await;
    assert_eq!(status, StatusCode::OK, "{id}");
    String::from_utf8(body).expect("utf-8 answer")
}

/// Each album's `releaseSongCount` in a Subsonic JSON album list, by name;
/// `None` where the field is left out.
fn release_song_counts(list: &Value) -> Vec<(String, Option<i64>)> {
    let mut counts: Vec<(String, Option<i64>)> = list
        .as_array()
        .expect("albums")
        .iter()
        .map(|album| {
            assert!(
                album.get("releaseSongCount").is_none_or(Value::is_i64),
                "{album}"
            );
            (
                album["name"].as_str().expect("name").to_owned(),
                album["releaseSongCount"].as_i64(),
            )
        })
        .collect();
    counts.sort();
    counts
}

/// Player apps learn how many songs an album should have, so they can
/// show "1 of 2" for an incomplete one. The count is the matched
/// MusicBrainz release's audio tracks (a bonus DVD's videos never count,
/// on the album card or in the edition's tracks either) while the server
/// holds its tracklist, else what
/// the files' tags say summed over every disc, and left out when neither
/// tells. Every album answer carries it, in JSON and XML, and reading it
/// never asks MusicBrainz.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn albums_tell_how_many_songs_their_release_has() {
    let (musicbrainz, server, asked) = musicbrainz_stand_in().await;
    let rig = CompatApp::unscanned_with(
        "compat-catalog-release-songs",
        crate::common::outbound_at(&musicbrainz),
    )
    .await;
    rig.app.seed(LIBRARY).await;
    rig.app.seed(RELEASE_COUNTS).await;
    let list = || async {
        let body = subsonic(&rig, "getAlbumList2", &[("type", "alphabeticalByName")]).await;
        let parsed: Value = serde_json::from_str(&body).expect("json answer");
        release_song_counts(&parsed["subsonic-response"]["albumList2"]["album"])
    };
    let named = |name: &str, count: Option<i64>| (name.to_owned(), count);

    // Nothing of the release is held yet: the tags count.
    assert_eq!(
        list().await,
        [
            named("Dummy", Some(10)),
            named("Roseland", None),
            named("Third", Some(7)),
        ]
    );
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 0);

    // An album page reads the release once; from then on it counts.
    let admin = rig.app.login_admin().await;
    let (status, tracks) = rig
        .app
        .call_through_busy(
            "GET",
            &format!("/api/v3/albums/alb-1/editions/{RELEASE_CD}/tracks"),
            &[("authorization", admin.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{tracks}");
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        (
            tracks["tracks"].as_array().map(Vec::len),
            &tracks["total_tracks"]
        ),
        (Some(5), &json!(2)),
        "the DVD's videos are listed, not counted: {tracks}"
    );
    let (status, cards) = rig
        .app
        .call_through_busy(
            "GET",
            "/api/v3/library/albums?limit=50",
            &[("authorization", admin.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{cards}");
    let card = cards["items"]
        .as_array()
        .and_then(|items| items.iter().find(|album| album["id"] == "alb-1"))
        .expect("the matched album's card");
    assert_eq!(card["expected_track_count"], json!(2), "{card}");
    assert_eq!(
        list().await,
        [
            named("Dummy", Some(2)),
            named("Roseland", None),
            named("Third", Some(7)),
        ]
    );
    let album = subsonic_json(&rig, "getAlbum", "al-alb-1", "album").await;
    assert_eq!(
        (&album["songCount"], &album["releaseSongCount"]),
        (&json!(1), &json!(2)),
        "{album}"
    );
    let found = subsonic(&rig, "search3", &[("query", "dummy")]).await;
    let found: Value = serde_json::from_str(&found).expect("json answer");
    assert_eq!(
        found["subsonic-response"]["searchResult3"]["album"][0]["releaseSongCount"],
        json!(2),
        "{found}"
    );
    let artist = subsonic_json(&rig, "getArtist", "ar-art-1", "artist").await;
    assert_eq!(
        release_song_counts(&artist["album"]),
        [
            named("Dummy", Some(2)),
            named("Roseland", None),
            named("Third", Some(7)),
        ]
    );
    let matched = album_xml(&rig, "al-alb-1").await;
    assert!(matched.contains("releaseSongCount=\"2\""), "{matched}");
    let untold = album_xml(&rig, "al-alb-3").await;
    assert!(
        untold.contains("<album ") && !untold.contains("releaseSongCount"),
        "{untold}"
    );

    // A guess its files' tags contradict never lends its release: the
    // tags count again.
    rig.app
        .seed(
            "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
             candidates_json, updated_at) VALUES \
             ('alb-1', 'unconfirmed', 'NAMED_GROUP_DIFFERS', '[]', 0)",
        )
        .await;
    let body = subsonic(&rig, "getAlbumList2", &[("type", "alphabeticalByName")]).await;
    let parsed: Value = serde_json::from_str(&body).expect("json answer");
    assert_eq!(
        release_song_counts(&parsed["subsonic-response"]["albumList2"]["album"]),
        [
            named("Dummy", Some(10)),
            named("Roseland", None),
            named("Third", Some(7)),
        ]
    );
    crate::common::compat::assert_golden("subsonic_release_song_count.json", &parsed);

    assert_eq!(
        asked.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the Subsonic reads asked MusicBrainz nothing"
    );
    rig.stop().await;
    server.abort();
}

/// The seeded album's folder picture: a square PNG of one colour.
fn paint_cover(path: &std::path::Path, side: u32, colour: [u8; 3]) {
    image::RgbImage::from_pixel(side, side, image::Rgb(colour))
        .save(path)
        .expect("cover writes");
}

/// The colour of the top left pixel of a served picture.
fn colour_of(body: &[u8]) -> [u8; 3] {
    image::load_from_memory(body)
        .expect("a picture")
        .to_rgb8()
        .get_pixel(0, 0)
        .0
}

/// A Subsonic JSON answer's payload under `key`.
async fn subsonic_json(rig: &CompatApp, endpoint: &str, id: &str, key: &str) -> Value {
    let body = subsonic(rig, endpoint, &[("id", id)]).await;
    let parsed: Value = serde_json::from_str(&body).expect("json answer");
    parsed["subsonic-response"][key].clone()
}

/// A GET with no credentials: the cache rule and the picture's colour.
async fn open(rig: &CompatApp, uri: &str) -> (String, [u8; 3]) {
    let (status, headers, body) =
        crate::common::through_busy(|| rig.app.raw("GET", uri, &[], None)).await;
    assert_eq!(status, StatusCode::OK, "{uri}");
    let cache = headers
        .get("cache-control")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    (cache, colour_of(&body))
}

/// Run `sql` as one catalog write through the app's writer, bumping the
/// catalog revision as a scan does, so the loops that follow the catalog
/// see it.
async fn write(rig: &CompatApp, sql: String) {
    rig.app
        .state()
        .library
        .db
        .write(Lane::Foreground, "seed", move |tx| {
            tx.execute_batch(&sql)?;
            tx.execute_batch(
                "INSERT INTO library_catalog_revision (singleton, value) VALUES (1, 1) \
                 ON CONFLICT (singleton) DO UPDATE SET value = value + 1;",
            )?;
            Ok::<_, droppedneedle_kernel::db::DbError>(())
        })
        .await
        .expect("catalog writes");
}

/// The seeded album's Jellyfin album item and its track item.
async fn jellyfin_album_and_track(rig: &CompatApp) -> (Value, Value) {
    let (albums, _) = jellyfin_items(rig, "IncludeItemTypes=MusicAlbum&Limit=10").await;
    let (tracks, _) = jellyfin_items(rig, "IncludeItemTypes=Audio&Limit=10").await;
    (albums[0].clone(), tracks[0].clone())
}

/// When a scan finds new art for an album, both protocols name its cover
/// anew, so apps fetch the new picture instead of keeping the old one for
/// a year. The album's own ids never change, and every cover id and link
/// an app stored before still opens the album's current picture.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_cover_gets_a_new_cover_id_and_old_ids_still_open() {
    let rig = CompatApp::unscanned("compat-catalog-cover-version").await;
    let music = rig.app.config.root_app_dir.join("music");
    let folder = music.join("dummy");
    std::fs::create_dir_all(&folder).expect("album folder");
    let cover = folder.join("cover.png");
    paint_cover(&cover, 2, [200, 10, 10]);
    let cover_path = cover.to_str().expect("utf-8 path").to_owned();
    let track_path = folder.join("01.flac");
    write(
        &rig,
        format!(
            "{LIBRARY} UPDATE local_tracks SET file_path = '{}' WHERE id = 'trk-1'; \
             INSERT INTO local_album_artwork (local_album_id, source, source_locator, \
             content_hash, version, updated_at) VALUES ('alb-1', 'folder', '{cover_path}', \
             'red', 1, 1); \
             INSERT INTO local_album_aliases (alias, local_album_id, kind, created_at) \
             VALUES ('my_album', 'alb-1', 'compat_migration', 1);",
            track_path.to_str().expect("utf-8 path")
        ),
    )
    .await;
    rig.jellyfin_ids_caught_up().await;

    let album = subsonic_json(&rig, "getAlbum", "al-alb-1", "album").await;
    let old_cover = album["coverArt"].as_str().expect("cover id").to_owned();
    let info = subsonic_json(&rig, "getAlbumInfo2", "al-alb-1", "albumInfo").await;
    let old_link = info["mediumImageUrl"].as_str().expect("link").to_owned();
    let (jf_album, jf_track) = jellyfin_album_and_track(&rig).await;
    let old_tag = jf_album["ImageTags"]["Primary"].clone();
    let old_track_tag = jf_track["AlbumPrimaryImageTag"].clone();
    assert!(
        old_tag.is_string() && old_track_tag.is_string(),
        "{jf_album}"
    );

    // A rescan finds a different picture in the folder and bumps the row.
    paint_cover(&cover, 3, [10, 10, 200]);
    write(
        &rig,
        "UPDATE local_album_artwork SET version = 2, content_hash = 'blue' \
         WHERE local_album_id = 'alb-1';"
            .to_owned(),
    )
    .await;
    let blue = [10, 10, 200];

    let album = subsonic_json(&rig, "getAlbum", "al-alb-1", "album").await;
    let new_cover = album["coverArt"].as_str().expect("cover id").to_owned();
    assert_ne!(new_cover, old_cover, "a new cover id");
    assert!(new_cover.starts_with("al-alb-1_"), "{new_cover}");
    assert_eq!(album["id"], "al-alb-1", "the album id stays");
    let song = &album["song"][0];
    assert_eq!(song["coverArt"], new_cover.as_str(), "{song}");
    assert_eq!(
        (&song["parent"], &song["albumId"]),
        (&json!("al-alb-1"), &json!("al-alb-1"))
    );
    let directory = subsonic_json(&rig, "getMusicDirectory", "al-alb-1", "directory").await;
    assert_eq!(directory["coverArt"], new_cover.as_str(), "{directory}");
    // An id v2 handed out for the album, free text with an underscore,
    // still names it.
    let legacy = subsonic_json(&rig, "getAlbum", "al-my_album", "album").await;
    assert_eq!(legacy["id"], "al-alb-1", "{legacy}");
    let auth = rig.subsonic_auth("catalog");
    for id in [
        &new_cover,
        &old_cover,
        &"al-alb-1".to_owned(),
        &"al-my_album".to_owned(),
    ] {
        let uri = rest(&format!("getCoverArt?id={id}"), &auth);
        let (cache, colour) = open(&rig, &uri).await;
        assert_eq!(colour, blue, "{id} opens the new picture");
        assert_eq!(cache, "public, max-age=31536000, immutable", "{id}");
    }

    let info = subsonic_json(&rig, "getAlbumInfo2", "al-alb-1", "albumInfo").await;
    let new_link = info["mediumImageUrl"].as_str().expect("link").to_owned();
    assert_ne!(new_link, old_link, "the link changes with the cover");
    let version = new_cover.rsplit_once('_').expect("a version").1;
    assert!(new_link.ends_with(&format!("&cv={version}")), "{new_link}");
    let path = |link: &str| link[link.find("/subsonic/img").expect("picture link")..].to_owned();
    let unversioned = path(&new_link[..new_link.find("&cv=").expect("version")]);
    for link in [path(&new_link), path(&old_link), unversioned] {
        let (cache, colour) = open(&rig, &link).await;
        assert_eq!(colour, blue, "{link} opens the new picture");
        assert_eq!(cache, "public, max-age=86400", "{link}");
    }

    let (jf_album, jf_track) = jellyfin_album_and_track(&rig).await;
    let new_tag = jf_album["ImageTags"]["Primary"]
        .as_str()
        .expect("album tag")
        .to_owned();
    assert_ne!(json!(new_tag), old_tag, "the album's tag changes");
    assert_ne!(jf_track["AlbumPrimaryImageTag"], old_track_tag);
    assert_eq!(jf_track["AlbumPrimaryImageTag"], new_tag.as_str());
    let item = jf_album["Id"].as_str().expect("album item id");
    let untagged = format!("/jellyfin/Items/{item}/Images/Primary?format=jpg&quality=90");
    let (cache, colour) = open(&rig, &untagged).await;
    assert_eq!((colour, cache.as_str()), (blue, "public, max-age=86400"));
    let tagged = format!("/jellyfin/Items/{item}/Images/Primary?tag={new_tag}");
    let (cache, colour) = open(&rig, &tagged).await;
    assert_eq!(
        (colour, cache.as_str()),
        (blue, "public, max-age=31536000, immutable")
    );
    rig.stop().await;
}

/// One more streamable track on the seeded album, by Portishead.
fn track_row(id: &str, title: &str, number: i64) -> String {
    track_by(id, title, "Portishead", number)
}

/// One more streamable track on the seeded album, by `artist`.
fn track_by(id: &str, title: &str, artist: &str, number: i64) -> String {
    let folded = title.to_lowercase();
    let artist_folded = artist.to_lowercase();
    format!(
        "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
         path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
         artist_name, artist_name_folded, album_title, album_title_folded, album_artist_name, \
         album_artist_name_folded, track_number, duration_seconds, file_format, ingest_source, \
         imported_at, membership_source) \
         VALUES ('{id}', 'alb-1', 'root', '/music/dummy/{id}.flac', 'dummy/{id}.flac', 'h-{id}', \
         1000, 1, 'r-{id}', '{title}', '{folded}', '{artist}', '{artist_folded}', 'Dummy', \
         'dummy', 'Portishead', 'portishead', {number}, 200.0, 'flac', 'scan', 1, 'automatic');"
    )
}

/// Words under 3 characters still narrow a search that has a longer word:
/// "the xx" finds The xx, not every track with "the" in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn short_words_narrow_a_search() {
    let rig = app("compat-catalog-short").await;
    rig.app
        .seed(
            [
                track_by("trk-a", "The Rip", "Portishead", 2),
                track_by("trk-b", "Over The Hill", "Portishead", 3),
                track_by("trk-c", "Intro", "The xx", 4),
            ]
            .concat(),
        )
        .await;
    let found = subsonic(
        &rig,
        "search3",
        &[
            ("query", "the xx"),
            ("songCount", "1"),
            ("artistCount", "0"),
            ("albumCount", "0"),
        ],
    )
    .await;
    assert!(found.contains("tr-trk-c"), "{found}");
    // A query with no word of 3+ characters keeps the substring match.
    let short = subsonic(
        &rig,
        "search3",
        &[("query", "xx"), ("artistCount", "0"), ("albumCount", "0")],
    )
    .await;
    assert!(short.contains("tr-trk-c"), "{short}");
    assert!(!short.contains("tr-trk-a"), "{short}");
    rig.stop().await;
}

/// The search3 empty-query sync (Symfonium, Tempo) pages in insertion
/// order, so pages already read stay put while a scan adds tracks; words
/// match across artist and title; random pages share one shuffle.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn search3_sync_pages_are_stable_and_words_match_across_columns() {
    let rig = app("compat-catalog-pages").await;
    rig.app
        .seed(
            [
                track_row("trk-2", "Roads", 2),
                track_row("trk-3", "Glory Box", 3),
            ]
            .concat(),
        )
        .await;
    async fn page(rig: &CompatApp, offset: &str) -> String {
        let body = subsonic(
            rig,
            "search3",
            &[
                ("query", "\"\""),
                ("songCount", "1"),
                ("songOffset", offset),
                ("artistCount", "0"),
                ("albumCount", "0"),
            ],
        )
        .await;
        let value: Value = serde_json::from_str(&body).expect("json answer");
        value["subsonic-response"]["searchResult3"]["song"][0]["id"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }
    let before = [
        page(&rig, "0").await,
        page(&rig, "1").await,
        page(&rig, "2").await,
    ];
    assert_eq!(before, ["tr-trk-1", "tr-trk-2", "tr-trk-3"]);
    rig.app.seed(track_row("trk-0", "Sour Times", 4)).await;
    let after = [
        page(&rig, "0").await,
        page(&rig, "1").await,
        page(&rig, "2").await,
    ];
    assert_eq!(after, before, "a new track lands after the pages read");
    assert_eq!(page(&rig, "3").await, "tr-trk-0");

    let found = subsonic(&rig, "search3", &[("query", "portishead roads")]).await;
    assert!(found.contains("tr-trk-2"), "{found}");
    assert!(!found.contains("tr-trk-3"), "{found}");
    let dashed = subsonic(&rig, "search3", &[("query", "Portishead - Roads")]).await;
    assert!(dashed.contains("tr-trk-2"), "{dashed}");

    let (all, _) = jellyfin_items(&rig, "IncludeItemTypes=Audio&Limit=10").await;
    let mut every: Vec<&str> = all.iter().filter_map(|item| item["Id"].as_str()).collect();
    every.sort();
    let mut shuffled = Vec::new();
    for start in 0..4 {
        let (tracks, total) = jellyfin_items(
            &rig,
            &format!("IncludeItemTypes=Audio&SortBy=Random&StartIndex={start}&Limit=1"),
        )
        .await;
        assert_eq!(total, 4);
        shuffled.extend(
            tracks
                .iter()
                .filter_map(|track| track["Id"].as_str().map(str::to_owned)),
        );
    }
    shuffled.sort();
    assert_eq!(shuffled, every, "no repeats");
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn playlists_and_stars_are_shared_with_the_native_routes() {
    let rig = app("compat-catalog-shared").await;
    let web = player(&rig).await;
    let web = [("authorization", web.as_str())];

    // A playlist made in a Subsonic client shows in the web UI.
    let created = subsonic(
        &rig,
        "createPlaylist",
        &[("name", "From Symfonium"), ("songId", "tr-trk-1")],
    )
    .await;
    assert!(created.contains("tr-trk-1"), "{created}");
    let (status, listed) = rig.app.call("GET", "/api/v3/playlists", &web, None).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["playlists"][0]["name"], "From Symfonium");
    assert_eq!(listed["playlists"][0]["track_count"], 1);

    // A playlist made in the web UI with a local track streams in Subsonic.
    let (status, made) = rig
        .app
        .call(
            "POST",
            "/api/v3/playlists",
            &web,
            Some(json!({"name": "From the web"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let made = made["id"].as_str().expect("playlist id").to_owned();
    let (status, added) = rig
        .app
        .call(
            "POST",
            &format!("/api/v3/playlists/{made}/tracks"),
            &web,
            Some(json!({"tracks": [{
                "track_name": "Mysterons",
                "artist_name": "Portishead",
                "album_name": "Dummy",
                "track_source_id": "trk-1",
                "source_type": "local",
            }]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{added}");
    let listed = subsonic(&rig, "getPlaylist", &[("id", &format!("pl-{made}"))]).await;
    assert!(listed.contains("\"songCount\":1"), "{listed}");

    // A star from a client is a heart in the web UI.
    subsonic(&rig, "star", &[("id", "al-alb-1")]).await;
    let (status, hearts) = rig
        .app
        .call("GET", "/api/v3/library/albums?favorites=true", &web, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{hearts}");
    assert_eq!(hearts["items"][0]["id"], "alb-1");
    let starred = subsonic(&rig, "getStarred2", &[]).await;
    assert!(starred.contains("al-alb-1"), "{starred}");

    // Queues persist in the database.
    subsonic(
        &rig,
        "savePlayQueue",
        &[("id", "tr-trk-1"), ("current", "tr-trk-1")],
    )
    .await;
    let saved: i64 = rig
        .app
        .db()
        .query_row("SELECT COUNT(*) FROM compat_play_queue_items", [], |row| {
            row.get(0)
        })
        .expect("queue rows count");
    assert_eq!(saved, 1);
    rig.stop().await;
}

/// A playlist song whose album the library didn't hold reaches Subsonic
/// apps once the album is in, with no one opening the playlist in the web
/// UI: here the album already on disk is identified as the one it names
/// (#788).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_playlist_song_reaches_apps_once_its_album_is_in() {
    const GROUP: &str = "0a0b0c0d-0002-4000-8000-000000000001";
    let rig = app("compat-catalog-landing").await;
    let web = player(&rig).await;
    let web = [("authorization", web.as_str())];
    let (status, made) = rig
        .app
        .call(
            "POST",
            "/api/v3/playlists",
            &web,
            Some(json!({"name": "Wanted"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let made = made["id"].as_str().expect("playlist id").to_owned();
    let (status, added) = rig
        .app
        .call(
            "POST",
            &format!("/api/v3/playlists/{made}/tracks"),
            &web,
            Some(json!({"tracks": [{
                "track_name": "Mysterons",
                "artist_name": "Portishead",
                "album_name": "Dummy",
                "album_id": GROUP,
                "source_type": "",
                "track_number": 1,
            }]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{added}");
    let playlist = format!("pl-{made}");
    let listed = subsonic(&rig, "getPlaylist", &[("id", &playlist)]).await;
    assert!(listed.contains("\"songCount\":0"), "{listed}");

    write(
        &rig,
        format!(
            "INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, decision_source, selected_at) \
             VALUES ('alb-1', 'musicbrainz', '{GROUP}', 'automatic', 1);"
        ),
    )
    .await;
    rig.app
        .until("the song in the playlist", || async {
            let listed = subsonic(&rig, "getPlaylist", &[("id", &playlist)]).await;
            listed.contains("tr-trk-1").then_some(())
        })
        .await;
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn playlist_refusals_keep_their_codes_and_repeats_stay() {
    let rig = app("compat-catalog-refusals").await;
    let other = native(&rig, "other").await;
    let other = [("authorization", other.as_str())];
    let (status, theirs) = rig
        .app
        .call(
            "POST",
            "/api/v3/playlists",
            &other,
            Some(json!({"name": "Theirs"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{theirs}");
    let theirs = theirs["id"].as_str().expect("playlist id").to_owned();
    let id = format!("pl-{theirs}");

    // Private to someone else: not found (70), never a server fault.
    let hidden = subsonic(&rig, "getPlaylist", &[("id", &id)]).await;
    assert!(hidden.contains("\"code\":70"), "{hidden}");
    // Removing past its end is refused the same, so the answer never tells
    // how long someone else's private playlist is.
    let past_end = subsonic(
        &rig,
        "updatePlaylist",
        &[("playlistId", &id), ("songIndexToRemove", "5")],
    )
    .await;
    assert!(past_end.contains("\"code\":70"), "{past_end}");
    // Public but not ours to change: not authorized (50).
    let (status, shown) = rig
        .app
        .call(
            "PATCH",
            &format!("/api/v3/playlists/{theirs}/visibility"),
            &other,
            Some(json!({"is_public": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{shown}");
    let refused = subsonic(
        &rig,
        "updatePlaylist",
        &[("playlistId", &id), ("name", "Mine")],
    )
    .await;
    assert!(refused.contains("\"code\":50"), "{refused}");

    // Quirk (v2): the same song asked twice is added twice.
    let created = subsonic(&rig, "createPlaylist", &[("name", "Twice")]).await;
    let ours: Value = serde_json::from_str(&created).expect("json answer");
    let ours = ours["subsonic-response"]["playlist"]["id"]
        .as_str()
        .expect("playlist id")
        .to_owned();
    subsonic(
        &rig,
        "updatePlaylist",
        &[
            ("playlistId", &ours),
            ("songIdToAdd", "tr-trk-1"),
            ("songIdToAdd", "tr-trk-1"),
        ],
    )
    .await;
    let listed = subsonic(&rig, "getPlaylist", &[("id", &ours)]).await;
    assert!(listed.contains("\"songCount\":2"), "{listed}");
    rig.stop().await;
}

/// A person's Subsonic app, and their page on the web.
struct Person {
    web: String,
    app: String,
}

impl Person {
    async fn new(rig: &CompatApp, username: &str, web: String) -> Self {
        let secret = rig.app_password(&web).await;
        let app = format!("u={username}&p={secret}&v=1.16.1&c=jam&f=json");
        Self { web, app }
    }

    /// What their app is answered.
    async fn ask(&self, rig: &CompatApp, endpoint: &str, pairs: &[(&str, &str)]) -> Value {
        let answer = subsonic_as(rig, &self.app, endpoint, pairs).await;
        let answer: Value = serde_json::from_str(&answer).expect("json answer");
        answer["subsonic-response"].clone()
    }

    /// One call below `/api/v3/jam` that goes through.
    async fn jam(&self, rig: &CompatApp, method: &str, path: &str, body: Value) -> Value {
        let uri = format!("/api/v3/jam{path}");
        let auth = [("authorization", self.web.as_str())];
        let body = (!body.is_null()).then_some(body);
        let (status, answer) = rig.app.call(method, &uri, &auth, body).await;
        assert!(status.is_success(), "{method} {uri}: {status} {answer}");
        answer
    }

    /// The Jam in their app: its row in the list of playlists, and the songs
    /// it opens with, which the row must count and add up as they are.
    async fn playlist(&self, rig: &CompatApp, id: &str) -> (Value, Vec<String>) {
        let list = self.ask(rig, "getPlaylists", &[]).await;
        let row = crate::common::compat::named(&list["playlists"]["playlist"], "id", id).clone();
        let mut open = self.ask(rig, "getPlaylist", &[("id", id)]).await;
        let songs = open["playlist"]["entry"].take();
        let songs = songs.as_array().expect("songs").iter();
        open["playlist"]
            .as_object_mut()
            .expect("a playlist")
            .remove("entry");
        assert_eq!(open["playlist"], row, "the list says what opening it shows");
        let id = |song: &Value| song["id"].as_str().expect("id").to_owned();
        (row, songs.map(id).collect())
    }
}

/// The Jam someone is in is a playlist in their Subsonic app: it starts at
/// the song playing, they add to it as they would on the web, and an app may
/// do nothing else to it. To anyone not in it, invited or not, there is no
/// such playlist.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_jam_is_a_playlist_that_apps_add_to() {
    let rig = app("compat-catalog-jam").await;
    rig.app
        .seed(
            ["trk-2", "trk-3", "trk-4", "trk-5", "trk-6", "trk-7"]
                .map(|id| track_row(id, id, 2))
                .concat(),
        )
        .await;
    let ada = Person::new(&rig, "ada", native(&rig, "ada").await).await;
    let login = rig.app.login_user("sam").await;
    let sam = Person::new(&rig, "sam", login.authorization).await;
    let admin = Person::new(&rig, "admin", rig.app.login_admin().await).await;
    // Two halves of a second: each song's length is rounded, then added up.
    rig.app
        .seed(
            "UPDATE auth_users SET display_name = 'Ada L', display_name_chosen = 1 \
             WHERE username = 'ada'; \
             UPDATE auth_users SET display_name_chosen = 1 WHERE username = 'sam'; \
             UPDATE local_tracks SET duration_seconds = 200.5 WHERE id IN ('trk-2', 'trk-5');",
        )
        .await;

    // Nobody but the people in it can tell there is a Jam, also not by
    // asking for a change. Being invited is not being in it.
    let start = json!({
        "track_ids": ["trk-1", "trk-2", "trk-2", "trk-3", "trk-4"], "player": "desk",
        "position_ms": 0, "is_playing": true, "user_ids": [login.user_id],
    });
    let jam = ada.jam(&rig, "POST", "", start).await;
    let jam_id = jam["id"].as_str().expect("id");
    let id = format!("jm-{jam_id}");
    let absent = json!({"code": 70, "message": "Playlist not found"});
    for person in [&sam, &admin] {
        let list = person.ask(&rig, "getPlaylists", &[]).await;
        assert!(!list.to_string().contains(jam_id), "{list}");
        for named in [id.as_str(), "jm-none"] {
            for (endpoint, pairs) in [
                ("getPlaylist", vec![("id", named)]),
                (
                    "updatePlaylist",
                    vec![("playlistId", named), ("songIdToAdd", "tr-trk-5")],
                ),
                (
                    "updatePlaylist",
                    vec![("playlistId", named), ("name", "Mine")],
                ),
                (
                    "createPlaylist",
                    vec![("playlistId", named), ("songId", "tr-trk-5")],
                ),
                ("deletePlaylist", vec![("id", named)]),
            ] {
                let answer = person.ask(&rig, endpoint, &pairs).await;
                assert_eq!(answer["error"], absent, "{endpoint} {pairs:?}");
            }
        }
    }
    sam.jam(&rig, "POST", &format!("/invites/{jam_id}"), Value::Null)
        .await;

    // Both see it, the host as their own. A song that was replaced is the
    // one that took its place, and one whose file has gone is not there.
    rig.app
        .seed(
            "UPDATE local_tracks SET availability = 'missing' WHERE id IN ('trk-3', 'trk-4'); \
             INSERT INTO local_track_aliases (alias, local_track_id, created_at) \
             VALUES ('trk-3', 'trk-5', 1);",
        )
        .await;
    for (person, owner) in [(&ada, "ada"), (&sam, "Ada L")] {
        let (row, songs) = person.playlist(&rig, &id).await;
        assert_eq!(songs, ["tr-trk-1", "tr-trk-2", "tr-trk-2", "tr-trk-5"]);
        let shown = json!({
            "id": id, "name": "Ada L's Jam", "owner": owner, "public": false,
            "readonly": false, "songCount": 4, "duration": 305 + 3 * 201,
            "created": row["created"], "changed": row["changed"],
        });
        assert_eq!(row, shown);
    }

    // What Sam adds waits for the host's OK, also when his app sends the
    // rest of the form along. Let in, it takes its turn.
    let add = [
        ("playlistId", id.as_str()),
        ("name", "Ada L's Jam"),
        ("comment", ""),
        ("public", "false"),
        ("songIdToAdd", "tr-trk-6"),
        ("songIdToAdd", "tr-trk-6"),
    ];
    let added = sam.ask(&rig, "updatePlaylist", &add).await;
    assert_eq!(added["status"], json!("ok"), "{added}");
    let (_, songs) = sam.playlist(&rig, &id).await;
    assert_eq!(songs, ["tr-trk-1", "tr-trk-2", "tr-trk-2", "tr-trk-5"]);
    let waiting = ada.jam(&rig, "GET", "", Value::Null).await["jam"]["waiting"].take();
    assert_eq!(waiting.as_array().map(Vec::len), Some(2));
    ada.jam(&rig, "POST", "/songs/place", json!({"song_ids": waiting}))
        .await;
    let add = [("playlistId", id.as_str()), ("songIdToAdd", "tr-trk-7")];
    ada.ask(&rig, "updatePlaylist", &add).await;
    let (_, songs) = sam.playlist(&rig, &id).await;
    let order = [
        "tr-trk-1", "tr-trk-6", "tr-trk-6", "tr-trk-2", "tr-trk-2", "tr-trk-5", "tr-trk-7",
    ];
    assert_eq!(songs, order);

    // The host moves on, and the list starts at the song playing.
    let word = json!({
        "player": "desk", "song_id": waiting[0], "position_ms": 0, "is_playing": true,
    });
    ada.jam(&rig, "PUT", "/playing", word).await;
    assert_eq!(ada.playlist(&rig, &id).await.1, order[1..]);

    // Anything but adding is refused whole: the add it comes with too.
    let read = || async {
        let mut jam = ada.jam(&rig, "GET", "", Value::Null).await;
        jam["jam"]["now_ms"].take();
        jam
    };
    let before = read().await;
    let song = ("songIdToAdd", "tr-trk-1");
    let named = ("playlistId", id.as_str());
    for person in [&ada, &sam] {
        for (endpoint, pairs, why) in [
            (
                "updatePlaylist",
                vec![named, song, ("name", "Mine")],
                "The host can rename the Jam in DroppedNeedle",
            ),
            (
                "updatePlaylist",
                vec![named, song, ("public", "true")],
                "The host can invite people in DroppedNeedle",
            ),
            (
                "updatePlaylist",
                vec![named, song, ("songIndexToRemove", "0")],
                "Take songs out of the Jam in DroppedNeedle",
            ),
            (
                "createPlaylist",
                vec![named, ("songId", "tr-trk-1")],
                "Change the Jam's songs in DroppedNeedle",
            ),
            (
                "deletePlaylist",
                vec![("id", id.as_str())],
                "Leave or end the Jam in DroppedNeedle",
            ),
        ] {
            let answer = person.ask(&rig, endpoint, &pairs).await;
            let refused = json!({"code": 50, "message": why});
            assert_eq!(answer["error"], refused, "{endpoint} {pairs:?}");
        }
    }
    // An id an app kept of another Jam does not reach this one.
    let stale = [("playlistId", "jm-none"), song];
    let answer = sam.ask(&rig, "updatePlaylist", &stale).await;
    assert_eq!(answer["error"], absent);
    // A full Jam says so, and not as a code 0: an app may take that for a
    // success.
    let many = [vec![named], vec![song; 500]].concat();
    let answer = sam.ask(&rig, "updatePlaylist", &many).await;
    let full = json!({"code": 10, "message": "The Jam is full (500 songs)"});
    assert_eq!(answer["error"], full);
    // What takes other kinds of id takes a Jam's for none of them.
    for (endpoint, code) in [
        ("getCoverArt", 70),
        ("getMusicDirectory", 70),
        ("getSimilarSongs2", 70),
        ("star", 10),
        ("setRating", 70),
    ] {
        let pairs = [("id", id.as_str()), ("rating", "5")];
        let answer = sam.ask(&rig, endpoint, &pairs).await;
        assert_eq!(answer["error"]["code"], json!(code), "{endpoint}: {answer}");
    }
    assert_eq!(read().await, before, "nothing changed");

    sam.jam(&rig, "DELETE", "", Value::Null).await;
    let gone = sam.ask(&rig, "getPlaylist", &[("id", &id)]).await;
    assert_eq!(gone["error"], absent);
    rig.stop().await;
}

/// The host can run a Jam from a Subsonic app that sends `reportPlayback`
/// once that app opens the Jam's playlist; everything else (unopened app,
/// member, playing page, Play here, scrobble, saved queue, `stopped`, ended
/// Jam) leaves the Jam untouched while still answering `"ok"`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_runs_a_jam_from_a_subsonic_app() {
    use droppedneedle_kernel::events::{PlayQueueChanged, UserNotice, new_event_id};

    let rig = app("compat-catalog-jam-app").await;
    rig.app
        .seed(
            ["trk-2", "trk-3", "trk-4", "trk-5", "trk-6"]
                .map(|id| track_row(id, id, 2))
                .concat(),
        )
        .await;
    let ada_web = native(&rig, "ada").await;
    let ada_secret = rig.app_password(&ada_web).await;
    let ada = Person {
        web: ada_web,
        app: format!("u=ada&p={ada_secret}&v=1.16.1&c=Feishin&f=json"),
    };
    let ada_other = Person {
        web: ada.web.clone(),
        app: format!("u=ada&p={ada_secret}&v=1.16.1&c=OtherApp&f=json"),
    };
    let sam_login = rig.app.login_user("sam").await;
    let sam = Person::new(&rig, "sam", sam_login.authorization).await;
    rig.app
        .seed(
            "UPDATE auth_users SET display_name_chosen = 1 WHERE username IN ('ada', 'sam'); \
             UPDATE local_tracks SET duration_seconds = 200.0 \
             WHERE id IN ('trk-1', 'trk-2', 'trk-3', 'trk-4', 'trk-5', 'trk-6');",
        )
        .await;

    let mut sub = rig.app.state().events.subscribe(&sam_login.user_id);
    async fn drain(
        rig: &CompatApp,
        uid: &str,
        sub: &mut droppedneedle_kernel::events::Subscription,
    ) -> Vec<(&'static str, Value)> {
        let mark = new_event_id();
        rig.app.state().events.notify(
            uid,
            UserNotice::PlayQueueChanged(PlayQueueChanged {
                changed_at: 0,
                changed_by: mark.clone(),
            }),
        );
        let mut heard = Vec::new();
        loop {
            let frame = sub.next().await.expect("stream stays open");
            let data: Value = serde_json::from_str(frame.data()).expect("json");
            if data["changed_by"] == mark.as_str() {
                return heard;
            }
            if frame.name().starts_with("jam_") {
                heard.push((frame.name(), data));
            }
        }
    }
    async fn report(rig: &CompatApp, who: &Person, track: &str, state: &str, pos: i64) {
        let pos = pos.to_string();
        let ans = who
            .ask(
                rig,
                "reportPlayback",
                &[
                    ("mediaType", "song"),
                    ("mediaId", track),
                    ("state", state),
                    ("positionMs", &pos),
                ],
            )
            .await;
        assert_eq!(ans["status"], json!("ok"), "{state} {track}: {ans}");
    }
    let uid = sam_login.user_id.as_str();
    let read_jam = || async { ada.jam(&rig, "GET", "", Value::Null).await["jam"].take() };

    // Start Jam on web player `desk`; Sam joins and adds a request (`trk-5`).
    let start = json!({
        "track_ids": ["trk-1", "trk-3", "trk-2", "trk-2", "trk-4"],
        "player": "desk", "position_ms": 0, "is_playing": true,
        "user_ids": [sam_login.user_id],
    });
    let jam = ada.jam(&rig, "POST", "", start).await;
    let jam_id = jam["id"].as_str().expect("id").to_owned();
    let pl_id = format!("jm-{jam_id}");
    sam.jam(&rig, "POST", &format!("/invites/{jam_id}"), Value::Null)
        .await;
    sam.jam(
        &rig,
        "POST",
        "/songs",
        json!({"track_ids": ["trk-5"], "next": false}),
    )
    .await;
    let waiting = read_jam().await["waiting"].take();
    let req_id = waiting[0].as_i64().expect("req id");
    ada.jam(&rig, "POST", "/songs/place", json!({"song_ids": [req_id]}))
        .await;
    let initial = read_jam().await;
    let queue: Vec<i64> = initial["queue"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_i64().unwrap())
        .collect();
    // [trk-1, trk-5(req), trk-3, trk-2(1), trk-2(2), trk-4]
    let (s1, s_req, s3, s2a, s2b) = (queue[0], queue[1], queue[2], queue[3], queue[4]);
    assert_eq!(s_req, req_id);
    drain(&rig, uid, &mut sub).await;

    // While a web page plays, reports do nothing; non-Jam music shuts an open app.
    let rev = read_jam().await["revision"].as_i64().unwrap();
    ada.ask(&rig, "getPlaylist", &[("id", &pl_id)]).await;
    report(&rig, &ada, "tr-trk-1", "starting", 0).await;
    report(&rig, &ada, "tr-trk-1", "playing", 500).await;
    report(&rig, &ada, "tr-trk-6", "playing", 0).await;
    assert_eq!(read_jam().await["revision"].as_i64().unwrap(), rev);
    assert!(drain(&rig, uid, &mut sub).await.is_empty());

    // Pause desk; the shut app, an unopened app, a member app, scrobbles and saved queue do nothing.
    ada.jam(
        &rig,
        "PUT",
        "/playing",
        json!({"player": "desk", "song_id": s1, "position_ms": 10_000, "is_playing": false}),
    )
    .await;
    drain(&rig, uid, &mut sub).await;
    let rev = read_jam().await["revision"].as_i64().unwrap();
    report(&rig, &ada, "tr-trk-1", "playing", 500).await;
    report(&rig, &ada_other, "tr-trk-1", "playing", 0).await;
    sam.ask(&rig, "getPlaylist", &[("id", &pl_id)]).await;
    report(&rig, &sam, "tr-trk-1", "playing", 0).await;
    for pairs in [
        vec![("id", "tr-trk-1"), ("submission", "false")],
        vec![("id", "tr-trk-1"), ("submission", "true")],
        vec![
            ("id", "tr-trk-1"),
            ("id", "tr-trk-3"),
            ("submission", "true"),
        ],
    ] {
        let ans = ada.ask(&rig, "scrobble", &pairs).await;
        assert_eq!(ans["status"], json!("ok"), "{ans}");
    }
    let saved = ada
        .ask(
            &rig,
            "savePlayQueue",
            &[("id", "tr-trk-1"), ("current", "tr-trk-1")],
        )
        .await;
    assert_eq!(saved["status"], json!("ok"), "{saved}");
    assert_eq!(read_jam().await["revision"].as_i64().unwrap(), rev);
    assert!(drain(&rig, uid, &mut sub).await.is_empty());

    // Reopen playlist; Feishin's three reports with `stopped` last: one message, spot 0, opaque `app:<16hex>`.
    ada.ask(&rig, "getPlaylist", &[("id", &pl_id)]).await;
    report(&rig, &ada, "tr-trk-1", "starting", 12_345).await;
    report(&rig, &ada, "tr-trk-1", "playing", 500).await;
    report(&rig, &ada, "tr-trk-1", "stopped", 500).await;
    let msgs = drain(&rig, uid, &mut sub).await;
    assert_eq!(msgs.len(), 1, "expected 1 message: {msgs:?}");
    let line = &msgs[0].1["playing"];
    let player = line["player"].as_str().expect("player");
    assert!(
        player.starts_with("app:")
            && player.len() == 20
            && player[4..]
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            && !player.to_lowercase().contains("feishin"),
        "opaque player id expected: {player}"
    );
    assert_eq!(
        (
            line["song_id"].as_i64(),
            line["position_ms"].as_i64(),
            line["is_playing"].as_bool()
        ),
        (Some(s1), Some(0), Some(true))
    );

    // Pause with spot, then resume.
    report(&rig, &ada, "tr-trk-1", "paused", 42_000).await;
    let msgs = drain(&rig, uid, &mut sub).await;
    assert_eq!(msgs.len(), 1);
    assert_eq!(
        (
            msgs[0].1["playing"]["position_ms"].as_i64(),
            msgs[0].1["playing"]["is_playing"].as_bool()
        ),
        (Some(42_000), Some(false))
    );
    report(&rig, &ada, "tr-trk-1", "playing", 42_500).await;
    assert_eq!(drain(&rig, uid, &mut sub).await.len(), 1);

    // Jumping past Sam's request keeps it right after the new song.
    report(&rig, &ada, "tr-trk-3", "starting", 0).await;
    let msgs = drain(&rig, uid, &mut sub).await;
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].1["playing"]["song_id"].as_i64(), Some(s3));
    let moved_q: Vec<i64> = msgs[0].1["queue"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_i64().unwrap())
        .collect();
    let s3_at = moved_q.iter().position(|id| *id == s3).unwrap();
    assert_eq!(moved_q[s3_at + 1], s_req, "request stays next: {moved_q:?}");

    // Previous song (`steps == -1`) is found in the real database.
    report(&rig, &ada, "tr-trk-1", "playing", 5_000).await;
    let msgs = drain(&rig, uid, &mut sub).await;
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].1["playing"]["song_id"].as_i64(), Some(s1));

    // Play Sam's request, then duplicate `[trk-2, trk-2]` with `playing` before `starting`.
    report(&rig, &ada, "tr-trk-5", "starting", 0).await;
    report(&rig, &ada, "tr-trk-2", "starting", 0).await;
    report(&rig, &ada, "tr-trk-2", "playing", 198_500).await;
    drain(&rig, uid, &mut sub).await;
    report(&rig, &ada, "tr-trk-2", "playing", 500).await;
    report(&rig, &ada, "tr-trk-2", "starting", 0).await;
    let msgs = drain(&rig, uid, &mut sub).await;
    assert_eq!(
        msgs.len(),
        1,
        "playing+starting on copy 2 sends 1 word: {msgs:?}"
    );
    assert_eq!(msgs[0].1["playing"]["song_id"].as_i64(), Some(s2b));
    assert_ne!(s2a, s2b);

    // Non-Jam song pauses and shuts; pausing a Jam song while shut stays shut until reopened.
    report(&rig, &ada, "tr-trk-6", "playing", 0).await;
    let msgs = drain(&rig, uid, &mut sub).await;
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].1["playing"]["is_playing"].as_bool(), Some(false));
    let rev = read_jam().await["revision"].as_i64().unwrap();
    report(&rig, &ada, "tr-trk-2", "paused", 10_000).await;
    report(&rig, &ada, "tr-trk-2", "playing", 10_000).await;
    assert_eq!(read_jam().await["revision"].as_i64().unwrap(), rev);
    assert!(drain(&rig, uid, &mut sub).await.is_empty());

    // Reopening the playlist lets the app take back over.
    ada.ask(&rig, "getPlaylist", &[("id", &pl_id)]).await;
    report(&rig, &ada, "tr-trk-2", "playing", 10_000).await;
    let msgs = drain(&rig, uid, &mut sub).await;
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].1["playing"]["is_playing"].as_bool(), Some(true));

    // Play here shuts the app; pausing the app right after Play here does not reopen it.
    ada.jam(
        &rig,
        "PUT",
        "/playing",
        json!({"player": "desk", "song_id": s2b, "position_ms": 12_000, "is_playing": true, "take": true}),
    )
    .await;
    drain(&rig, uid, &mut sub).await;
    let rev = read_jam().await["revision"].as_i64().unwrap();
    report(&rig, &ada, "tr-trk-2", "paused", 12_500).await;
    assert_eq!(read_jam().await["revision"].as_i64().unwrap(), rev);
    ada.jam(
        &rig,
        "PUT",
        "/playing",
        json!({"player": "desk", "song_id": s2b, "position_ms": 13_000, "is_playing": false}),
    )
    .await;
    drain(&rig, uid, &mut sub).await;
    let rev = read_jam().await["revision"].as_i64().unwrap();
    report(&rig, &ada, "tr-trk-2", "playing", 13_000).await;
    assert_eq!(read_jam().await["revision"].as_i64().unwrap(), rev);
    assert!(drain(&rig, uid, &mut sub).await.is_empty());

    // Play on a paused page (without `take`) also shuts open apps.
    ada.ask(&rig, "getPlaylist", &[("id", &pl_id)]).await;
    for is_playing in [true, false] {
        ada.jam(
            &rig,
            "PUT",
            "/playing",
            json!({"player": "desk", "song_id": s2b, "position_ms": 13_500, "is_playing": is_playing}),
        )
        .await;
    }
    drain(&rig, uid, &mut sub).await;
    let rev = read_jam().await["revision"].as_i64().unwrap();
    report(&rig, &ada, "tr-trk-2", "playing", 13_500).await;
    assert_eq!(read_jam().await["revision"].as_i64().unwrap(), rev);
    assert!(drain(&rig, uid, &mut sub).await.is_empty());

    // Ended Jam: report still answers "ok" with no messages.
    ada.jam(&rig, "DELETE", "", Value::Null).await;
    drain(&rig, uid, &mut sub).await;
    report(&rig, &ada, "tr-trk-2", "playing", 20_000).await;
    assert!(drain(&rig, uid, &mut sub).await.is_empty());

    rig.stop().await;
}

/// The user the catalog rig seeds.
const USER_ID: &str = "u1";

/// The seeded catalog read through the native catalog bundle alone, for the
/// export and the Jellyfin id map.
struct Rig {
    _dir: ScratchDir,
    runtime: DbRuntime,
    platform: Platform,
    library: LibrarySetup,
    catalog_setup: CatalogSetup,
    playback: std::sync::Arc<droppedneedle_media::playback::sqlite::PlaybackStore>,
    auth: AuthRig,
}

impl Rig {
    async fn open() -> Self {
        let dir = ScratchDir::new("compat-catalog");
        let runtime = crate::common::scratch_runtime(&dir.join("app.db")).await;
        Self::over(dir, runtime).await
    }

    /// As [`Rig::open`], with a read that waits `read_wait` for a pooled
    /// connection answering busy after it.
    async fn open_with_read_wait(read_wait: Duration) -> Self {
        use droppedneedle_kernel::db::{DbConfig, LaneLimits};
        let dir = ScratchDir::new("compat-catalog");
        let path = dir.join("app.db");
        crate::common::migrated_db(&path);
        let config = DbConfig::new(
            &path,
            std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
        )
        .with_lane_limits(LaneLimits::patient())
        .with_read_wait(read_wait);
        let runtime = crate::common::open_runtime_patient(&config).await;
        Self::over(dir, runtime).await
    }

    async fn over(dir: ScratchDir, runtime: DbRuntime) -> Self {
        runtime
            .db()
            .write(Lane::Foreground, "seed", |tx| {
                tx.execute_batch(
                    "INSERT INTO auth_users (id, display_name, role, created_at) \
                     VALUES ('u1', 'User', 'user', 0);",
                )?;
                tx.execute_batch(LIBRARY)?;
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            })
            .await
            .unwrap();
        let platform = crate::common::TestPlatform::on(runtime.db(), &dir)
            .build()
            .await;
        let auth = AuthRig::on(&platform);
        let (library, _) = crate::common::library::library_at(&platform);
        let playback = crate::common::playback_store(&platform);
        let catalog_setup = crate::common::bundles::catalog_setup_at(
            &platform,
            auth.deps.clone(),
            crate::common::catalog_inputs(&platform),
            &library,
            CollectionsState::new(
                CollectionsDb::new(runtime.db().clone(), platform.clock.clone()),
                droppedneedle_catalog::local::store::LocalCatalog::new(runtime.db().clone()),
                droppedneedle_kernel::jobs::queue::JobQueue::new(
                    runtime.db().clone(),
                    platform.clock.clone(),
                ),
                platform.settings.live(),
                platform.settings.live(),
            ),
            None,
            playback.clone(),
        );
        Self {
            _dir: dir,
            runtime,
            platform,
            library,
            catalog_setup,
            playback,
            auth,
        }
    }
}

/// The Navidrome m3u export reads the playlists the web UI saves: a local
/// entry resolves to its file, and a fractional duration (the web player
/// sends float seconds) does not make the playlist read fail.
#[tokio::test]
async fn native_playlists_export_to_m3u_with_their_files() {
    use droppedneedle_kernel::jobs::playlist_export::M3uPlaylistExporter;
    use droppedneedle_kernel::jobs::playlist_sync::PlaylistSyncConfig;

    let rig = Rig::open().await;
    let native = CollectionsService::new(&rig.catalog_setup.collections);
    let made = native
        .create_playlist(
            &crate::common::auth::test_principal(
                USER_ID,
                droppedneedle_auth::Role::User,
                "s1",
                droppedneedle_auth::session::store::SessionKind::Standard,
            ),
            &CreatePlaylistBody {
                name: "Export me".to_owned(),
                source_ref: None,
            },
        )
        .await
        .unwrap();
    native
        .add_tracks(
            USER_ID,
            &made.id,
            &AddTracksBody {
                tracks: vec![TrackInput {
                    track_name: "Mysterons".to_owned(),
                    artist_name: "Portishead".to_owned(),
                    album_name: "Dummy".to_owned(),
                    album_id: None,
                    artist_id: None,
                    track_source_id: Some("trk-1".to_owned()),
                    cover_url: None,
                    source_type: "local".to_owned(),
                    available_sources: None,
                    format: None,
                    track_number: None,
                    disc_number: None,
                    duration: Some(305.6),
                    plex_rating_key: None,
                    recording_mbid: None,
                }],
                position: None,
            },
        )
        .await
        .unwrap();

    let out = ScratchDir::new("m3u-export");
    let folder = out.join("playlists");
    let report = M3uPlaylistExporter::new(rig.runtime.db().clone())
        .sync(PlaylistSyncConfig {
            target_dir: folder.display().to_string(),
            scope: "all".to_owned(),
            remove_deleted: true,
        })
        .await;
    assert!(report.success, "{}", report.message);
    assert_eq!(report.written, 1, "{}", report.message);
    let file = std::fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "m3u8"))
        .unwrap();
    let text = std::fs::read_to_string(file).unwrap();
    assert!(
        text.contains("#EXTINF:305,Portishead - Mysterons"),
        "{text}"
    );
    assert!(text.contains("music/dummy/01.flac"), "{text}");
}

/// Move the catalog revision, as every catalog write does.
const BUMP_REVISION: &str = "INSERT INTO library_catalog_revision (singleton, value) \
    VALUES (1, 1) ON CONFLICT (singleton) DO UPDATE SET value = value + 1;";

/// A second album by Portishead with one track.
const SECOND_ALBUM: &str = "INSERT INTO local_albums (id, root_id, grouping_key, title, \
    title_folded, album_artist_name, album_artist_name_folded, album_artist_id, year, \
    grouping_source, created_at, updated_at) VALUES ('alb-2', 'root', 'k2', 'Portishead', \
    'portishead', 'Portishead', 'portishead', 'art-1', 1997, 'automatic', 1, 1); \
    INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
    path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
    album_title, album_title_folded, file_format, ingest_source, imported_at, \
    membership_source) VALUES ('trk-2', 'alb-2', 'root', '/music/portishead/01.flac', \
    'portishead/01.flac', 'h2', 1000, 1, 'r2', 'Cowboys', 'cowboys', 'Portishead', \
    'portishead', 'flac', 'scan', 1, 'automatic');";

/// Write `sql` and move the catalog revision in one transaction through
/// the rig's writer, as a scan writes the catalog.
async fn write_catalog(rig: &Rig, sql: &'static str) {
    rig.runtime
        .db()
        .write(Lane::Foreground, "seed", move |tx| {
            tx.execute_batch(sql)?;
            tx.execute_batch(BUMP_REVISION)?;
            droppedneedle_kernel::db::notify_on_commit(droppedneedle_kernel::db::topics::CATALOG);
            Ok::<_, droppedneedle_kernel::db::DbError>(())
        })
        .await
        .unwrap();
}

/// The stored Jellyfin ids over the rig's database under the data key
/// `[key; 32]`, as one process holds them. A signed-in miss waits `wait`.
fn jellyfin_ids(rig: &Rig, key: u8, wait: Duration) -> JellyfinIds {
    let crypto = Arc::new(Crypto::from_key_bytes(&[key; 32]).unwrap());
    JellyfinIds::new(rig.runtime.db().clone(), crypto, wait)
}

/// A process started under `key`: its id map once its first fill pass
/// has committed.
async fn booted(rig: &Rig, key: u8) -> (CatalogIds, JellyfinIds) {
    let ids = jellyfin_ids(rig, key, Duration::from_secs(1));
    ids.fill().pass().await.unwrap();
    (
        CatalogIds::new(ids.clone(), rig.catalog_setup.local.catalog.clone()),
        ids,
    )
}

fn named(kind: &str, internal: &str) -> Option<(String, String)> {
    Some((kind.to_owned(), internal.to_owned()))
}

/// Ids handed out before a restart resolve after it straight from the
/// stored table, before the new process has run a fill pass and with the
/// catalog impossible to list (its genre table is gone, so any read of
/// every item fails): an album, a track, a playlist and an album's old
/// unkeyed id for a signed-in caller, the album for a caller without
/// sign-in. An id never handed out answers at once, with a commit the
/// fill has not seen yet, rather than waiting for a pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jellyfin_ids_resolve_after_a_restart_without_reading_the_catalog() {
    let rig = Rig::open().await;
    write_catalog(
        &rig,
        "INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id) \
         VALUES ('pl-1', 'Mix', 1704067200000, 1704067200000, 'u1');",
    )
    .await;
    let (before, _) = booted(&rig, 7).await;
    let handed = [
        before.to_jf("album", "alb-1"),
        before.to_jf("track", "trk-1"),
        before.to_jf("playlist", "pl-1"),
        CatalogIds::derive("album", "alb-1"),
    ];
    drop(before);
    write_catalog(&rig, "DROP TABLE local_track_genres;").await;

    let wait = Duration::from_secs(2);
    let ids = CatalogIds::new(
        jellyfin_ids(&rig, 7, wait),
        rig.catalog_setup.local.catalog.clone(),
    );
    assert_eq!(
        ids.from_jf_anonymous(&handed[0]).await,
        Ok(named("album", "alb-1"))
    );
    let mut found = Vec::new();
    for id in &handed {
        found.push(ids.from_jf(id).await);
    }
    assert_eq!(
        found,
        [
            Ok(named("album", "alb-1")),
            Ok(named("track", "trk-1")),
            Ok(named("playlist", "pl-1")),
            Ok(named("album", "alb-1")),
        ]
    );
    let started = std::time::Instant::now();
    assert_eq!(
        ids.from_jf_anonymous("0123456789abcdef0123456789abcdef")
            .await,
        Ok(None)
    );
    assert!(started.elapsed() < wait, "an anonymous miss never waits");
}

/// A stored album or artist id survives a new data key: the server keeps
/// handing it out and both lookups answer it. An album added afterwards
/// gets its id under the new key. Track, playlist, genre and library ids
/// never depend on the key. The derivation is pinned here, since the
/// golden traces mask ids.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stored_jellyfin_ids_survive_a_new_data_key() {
    let rig = Rig::open().await;
    let (seven, _) = booted(&rig, 7).await;
    let album = seven.to_jf("album", "alb-1");
    let artist = seven.to_jf("artist", "art-1");
    assert_eq!(album, "99b1c37e25c6afcbaa3b4632f29459bd");
    assert_eq!(
        CatalogIds::derive("album", "alb-1"),
        "e14c88410632f4de1c3da5b07ae1f34d"
    );

    let (eight, ids) = booted(&rig, 8).await;
    assert_ne!(eight.id_for("album", "alb-1"), album);
    assert_eq!(eight.to_jf("album", "alb-1"), album);
    assert_eq!(eight.to_jf("artist", "art-1"), artist);
    assert_eq!(eight.from_jf(&album).await, Ok(named("album", "alb-1")));
    assert_eq!(
        eight.from_jf_anonymous(&artist).await,
        Ok(named("artist", "art-1"))
    );

    write_catalog(&rig, SECOND_ALBUM).await;
    ids.fill().pass().await.unwrap();
    let added = eight.to_jf("album", "alb-2");
    assert_eq!(added, eight.id_for("album", "alb-2"));
    assert_ne!(added, seven.id_for("album", "alb-2"));
    assert_eq!(
        eight.from_jf_anonymous(&added).await,
        Ok(named("album", "alb-2"))
    );

    for (kind, internal) in [
        ("track", "trk-1"),
        ("playlist", "pl-1"),
        ("genre", "trip-hop"),
        ("library", LIBRARY_INTERNAL_ID),
    ] {
        assert_eq!(seven.id_for(kind, internal), eight.id_for(kind, internal));
        assert_eq!(
            eight.to_jf(kind, internal),
            CatalogIds::derive(kind, internal)
        );
    }
}

/// The fill loop's entry as the supervisor holds it: heartbeat and failure
/// code. Read from memory, so a test can hold every pooled reader the fill
/// uses.
async fn fill_row(rig: &Rig) -> Option<(Option<i64>, Option<String>)> {
    rig.platform
        .supervisor
        .loops()
        .into_iter()
        .find(|row| row.name == droppedneedle_compat::jellyfin::ids::JOB_NAME)
        .map(|row| (row.last_heartbeat_at, row.last_error))
}

/// Poll `check` until it holds, for at most the shared patience.
async fn eventually<F: std::future::Future<Output = bool>>(
    what: &str,
    mut check: impl FnMut() -> F,
) {
    let deadline = std::time::Instant::now() + crate::common::PATIENCE;
    while !check().await {
        assert!(std::time::Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Every reader checked out, as on a host too busy to hand one over. Each
/// holder keeps its reader until its release sender is dropped, on purpose
/// or by a failing assert, or the patience runs out: a panic never leaves a
/// reader parked for the runtime to wait on.
async fn hold_every_reader(
    rig: &Rig,
) -> (
    Vec<std::sync::mpsc::Sender<()>>,
    Vec<tokio::task::JoinHandle<Result<(), droppedneedle_kernel::db::DbError>>>,
) {
    let readers = droppedneedle_kernel::db::MAX_READERS as usize;
    let (started_tx, started) = std::sync::mpsc::channel();
    let mut releases = Vec::new();
    let mut holders = Vec::new();
    for _ in 0..readers {
        let (release, held) = std::sync::mpsc::channel::<()>();
        releases.push(release);
        let held = Arc::new(std::sync::Mutex::new(held));
        let started_tx = started_tx.clone();
        let db = rig.runtime.db().clone();
        holders.push(tokio::spawn(async move {
            let deadline = std::time::Instant::now() + crate::common::PATIENCE;
            loop {
                let (held, started_tx) = (Arc::clone(&held), started_tx.clone());
                let outcome = db
                    .read("test.hold", move |_| {
                        let _ = started_tx.send(());
                        let _ = held.lock().unwrap().recv_timeout(crate::common::PATIENCE);
                        Ok::<_, droppedneedle_kernel::db::DbError>(())
                    })
                    .await;
                match outcome {
                    Err(droppedneedle_kernel::db::DbError::Busy { .. })
                        if std::time::Instant::now() < deadline =>
                    {
                        continue;
                    }
                    outcome => return outcome,
                }
            }
        }));
    }
    drop(started_tx);
    tokio::task::spawn_blocking(move || {
        for _ in 0..readers {
            started
                .recv_timeout(crate::common::PATIENCE)
                .expect("every reader checks out");
        }
    })
    .await
    .unwrap();
    (releases, holders)
}

/// Save the Jellyfin API's switch, as the settings route does.
fn switch_jellyfin(rig: &Rig, on: bool) {
    rig.platform
        .settings
        .save_blocking(ConnectApps {
            jellyfin_enabled: on,
            ..ConnectApps::default()
        })
        .expect("connect apps save");
}

/// The fill loop of `ids` on the rig's supervisor, reading the switch as
/// the router does.
fn start_fill(rig: &Rig, ids: &JellyfinIds) {
    ids.start(
        &rig.platform.supervisor,
        LiveSettings::from_config(&rig.platform.settings, false),
    )
    .unwrap();
}

/// A fill pass the database is too busy for is no failure: the loop tries
/// again with no failure on its row, so its backoff never grows, and an album
/// added while every reader was taken gets its id on the next pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_fill_pass_runs_again_without_backing_off() {
    let rig = Rig::open_with_read_wait(Duration::from_millis(200)).await;
    let ids = jellyfin_ids(&rig, 7, Duration::ZERO);
    switch_jellyfin(&rig, true);
    start_fill(&rig, &ids);
    eventually("the first pass is on the row", || async {
        ids.ready() && matches!(fill_row(&rig).await, Some((Some(_), None)))
    })
    .await;

    let (releases, holders) = hold_every_reader(&rig).await;
    write_catalog(&rig, SECOND_ALBUM).await;
    // The fill queues for a reader, hears busy, and queues again. A failed
    // turn is on the row at once, long before that second try.
    let activity = rig.runtime.read_activity();
    for attempt in ["first", "second"] {
        eventually(
            &format!("the {attempt} pass waits for a reader"),
            || async { activity.waiting() > 0 },
        )
        .await;
        eventually(&format!("the {attempt} pass hears busy"), || async {
            activity.waiting() == 0
        })
        .await;
    }
    assert_eq!(
        fill_row(&rig).await.and_then(|row| row.1),
        None,
        "a busy pass is not a failure"
    );

    drop(releases);
    for holder in holders {
        holder.await.unwrap().unwrap();
    }
    let catalog = CatalogIds::new(ids.clone(), rig.catalog_setup.local.catalog.clone());
    let added = ids.computed("album", "alb-2");
    eventually("the added album's id resolves", || async {
        catalog.from_jf(&added).await == Ok(named("album", "alb-2"))
    })
    .await;
    assert_eq!(fill_row(&rig).await.and_then(|row| row.1), None);
}

/// The Jellyfin router over the production adapters and `ids`, which
/// fill only when a test runs their passes.
fn jellyfin_router(rig: &Rig, ids: &JellyfinIds) -> axum::Router {
    let collections = crate::common::bundles::collections_at(&rig.platform);
    let acquire = crate::common::bundles::acquire_at(
        &rig.platform,
        rig.auth.deps.clone(),
        &rig.library,
        &collections.stores,
    );
    let media = crate::common::bundles::media_at(
        &rig.platform,
        rig.auth.deps.clone(),
        &rig.library,
        &rig.catalog_setup,
        &acquire,
        rig.playback.clone(),
    );
    let library =
        CompatLibrary::from_catalog(&rig.catalog_setup, &rig.platform, rig.library.sound.clone());
    rig.platform
        .settings
        .save_blocking(ConnectApps {
            jellyfin_enabled: true,
            ..ConnectApps::default()
        })
        .expect("connect apps save");
    let engine = media.stream.engine.clone();
    let settings = LiveSettings::from_config(&rig.platform.settings, engine.can_transcode());
    routes(JellyfinState::new(
        rig.auth.compat_passwords(),
        JellyfinLibrary::new(library.clone()),
        GatewayAudio::new(engine),
        CompatPlayback::new(media.playback.clone()),
        CatalogIds::new(ids.clone(), library.catalog.clone()),
        settings,
        ListenerConfig {
            port: 8096,
            trusted_proxies: TrustedProxies::default(),
            base_path: String::new(),
        },
    ))
    .into_parts()
    .0
}

async fn jellyfin_get(
    router: axum::Router,
    uri: &str,
    token: Option<&str>,
) -> (StatusCode, Value, bool) {
    let mut request = axum::http::Request::builder().uri(uri);
    if let Some(token) = token {
        request = request.header(
            "authorization",
            format!("MediaBrowser Client=\"Test\", Token=\"{token}\""),
        );
    }
    let response = router
        .oneshot(request.body(axum::body::Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let retry = response.headers().contains_key("retry-after");
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        retry,
    )
}

/// Until this process's first fill pass has committed, every Jellyfin
/// route answers 503 server busy with `Retry-After`, the picture address
/// with no sign-in included, so no app is told an item it holds is gone.
/// After it, an `Ids=` list of ids the store has not seen since the last
/// commit waits once for the fill, not once per id.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jellyfin_answers_busy_until_its_ids_load_and_waits_once_per_request() {
    const SECRET: &str = "alice-app-secret";
    let rig = Rig::open().await;
    let user = rig.auth.seed_user("alice", Role::User).await;
    rig.auth.seed_app_password(&user.id, SECRET).await;
    let wait = Duration::from_secs(3);
    let ids = jellyfin_ids(&rig, 7, wait);
    let album = ids.computed("album", "alb-1");
    let picture = format!("/jellyfin/Items/{album}/Images/Primary");
    let listed = format!("/jellyfin/Items?Ids={album}");
    let router = jellyfin_router(&rig, &ids);
    for (uri, token) in [
        (picture.as_str(), None),
        (listed.as_str(), Some(SECRET)),
        ("/jellyfin/System/Info/Public", None),
    ] {
        let (status, _, retry) = jellyfin_get(router.clone(), uri, token).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}");
        assert!(retry, "{uri} says when to try again");
    }

    ids.fill().pass().await.unwrap();
    let (status, _, _) = jellyfin_get(router.clone(), &picture, None).await;
    assert_ne!(status, StatusCode::SERVICE_UNAVAILABLE);

    write_catalog(&rig, "").await;
    const MISSES: u32 = 10;
    let unseen = (1..=MISSES)
        .map(|n| format!("{n:032x}"))
        .collect::<Vec<_>>()
        .join(",");
    let started = std::time::Instant::now();
    let (status, body, _) = jellyfin_get(
        router,
        &format!("/jellyfin/Items?Ids={unseen}"),
        Some(SECRET),
    )
    .await;
    let took = started.elapsed();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["TotalRecordCount"], 0, "{body}");
    assert!(took >= wait, "the misses waited for the fill: {took:?}");
    // One wait for all the misses; a wait per miss would take at least ten
    // times as long, which leaves a loaded host most of that to answer in.
    assert!(took < wait * MISSES, "the misses waited once: {took:?}");
}

/// Rows in the stored id table.
async fn stored_ids(rig: &Rig) -> i64 {
    rig.runtime
        .db()
        .read("test.count", |conn| {
            conn.query_row("SELECT COUNT(*) FROM compat_jellyfin_ids", [], |row| {
                row.get(0)
            })
            .map_err(droppedneedle_kernel::db::DbError::from)
        })
        .await
        .unwrap()
}

/// While the Jellyfin API is off, the fill loop keeps ticking and stores
/// nothing for albums added meanwhile. Saved on, every Jellyfin route
/// answers busy until a full pass commits, and then an album added while
/// the API was off resolves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_fill_rests_while_jellyfin_is_off_and_catches_up_when_turned_on() {
    const SECRET: &str = "alice-app-secret";
    let rig = Rig::open_with_read_wait(Duration::from_millis(200)).await;
    let user = rig.auth.seed_user("alice", Role::User).await;
    rig.auth.seed_app_password(&user.id, SECRET).await;
    let ids = jellyfin_ids(&rig, 7, Duration::ZERO);
    let router = jellyfin_router(&rig, &ids);
    switch_jellyfin(&rig, false);
    start_fill(&rig, &ids);

    let beat = || async { fill_row(&rig).await.and_then(|row| row.0) };
    eventually("the loop's first turn", || async { beat().await.is_some() }).await;
    let first = beat().await;
    let before = stored_ids(&rig).await;
    // The write wakes the loop; its turns are at least 250 ms apart, so a
    // newer heartbeat is a turn that began after the write.
    write_catalog(&rig, SECOND_ALBUM).await;
    eventually("a turn after the write", || async { beat().await > first }).await;
    assert_eq!(stored_ids(&rig).await, before, "nothing stored while off");
    assert!(!ids.ready());

    let (releases, holders) = hold_every_reader(&rig).await;
    switch_jellyfin(&rig, true);
    let (status, _, retry) =
        jellyfin_get(router.clone(), "/jellyfin/System/Info/Public", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(retry, "busy says when to try again");
    drop(releases);
    for holder in holders {
        holder.await.unwrap().unwrap();
    }
    eventually("the routes answer once the pass commits", || async {
        jellyfin_get(router.clone(), "/jellyfin/System/Info/Public", None)
            .await
            .0
            == StatusCode::OK
    })
    .await;
    let added = ids.computed("album", "alb-2");
    let (status, body, _) = jellyfin_get(
        router,
        &format!("/jellyfin/Items?Ids={added}"),
        Some(SECRET),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["TotalRecordCount"], 1, "{body}");
}

/// An album's id handed out while the Jellyfin API was on is stored by the
/// last pass after it is turned off, so after a new data key and the API
/// on again it is still the same id.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_id_handed_out_before_turning_off_survives_a_new_data_key() {
    let rig = Rig::open().await;
    let ids = jellyfin_ids(&rig, 7, Duration::from_secs(1));
    switch_jellyfin(&rig, true);
    start_fill(&rig, &ids);
    eventually("the first pass commits", || async { ids.ready() }).await;

    write_catalog(&rig, SECOND_ALBUM).await;
    let seven = CatalogIds::new(ids.clone(), rig.catalog_setup.local.catalog.clone());
    let handed = seven.to_jf("album", "alb-2");
    switch_jellyfin(&rig, false);
    eventually("the last pass commits and the fill rests", || async {
        !ids.ready()
    })
    .await;

    let (eight, _) = booted(&rig, 8).await;
    assert_ne!(eight.id_for("album", "alb-2"), handed);
    assert_eq!(eight.to_jf("album", "alb-2"), handed);
    assert_eq!(eight.from_jf(&handed).await, Ok(named("album", "alb-2")));
}

/// Unrelated database commits (outside catalog and playlists) neither wake the
/// Jellyfin id fill loop nor stall signed-in unknown-ID lookups in `caught_up()`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unrelated_commits_do_not_stall_caught_up_or_wake_fill() {
    let rig = Rig::open().await;
    let wait = Duration::from_secs(2);
    let ids = jellyfin_ids(&rig, 7, wait);
    switch_jellyfin(&rig, true);
    start_fill(&rig, &ids);
    eventually("first fill pass commits", || async { ids.ready() }).await;

    let beat = || async { fill_row(&rig).await.and_then(|row| row.0) };
    let beat_before = beat().await;
    let commits_before = *rig.runtime.db().commits().borrow();

    // Commit a row to an unrelated table (user account) without touching
    // catalog_revision or playlists.
    rig.auth.seed_user("unrelated", Role::User).await;
    assert!(
        *rig.runtime.db().commits().borrow() > commits_before,
        "unrelated write moved global db.commits()"
    );

    // Unknown-ID lookup must answer immediately (well under the 2s RESOLVE_WAIT).
    let started = std::time::Instant::now();
    let unknown = "0123456789abcdef0123456789abcdef".to_owned();
    let resolved = ids.resolve(&[unknown], true).await.unwrap();
    assert_eq!(resolved, vec![None]);
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "caught_up stalled on unrelated commit: {:?}",
        started.elapsed()
    );
    assert_eq!(
        beat().await,
        beat_before,
        "unrelated commit must not wake compat-jellyfin-ids"
    );
}
