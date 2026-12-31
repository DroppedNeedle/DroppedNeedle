//! Lists on rotation over the production builder: a refresh at a chosen
//! time makes up to five playlists from the person's own library, the two
//! always-on ones first; nobody edits them, on the web or in an app; a
//! Monday picks the rotating ones again and keeps a pinned one; a re-run
//! in the week writes nothing; turning them off deletes them; a saved
//! copy is an ordinary playlist; the lists drawn from the whole library
//! put each person's taste first; and Needle Drop keeps the year's most
//! played songs beside the five, last year's staying with its owner.

use axum::http::StatusCode;
use serde_json::{Value, json};

use droppedneedle_catalog::collections::rotation::{self, DAY_MS};

use crate::common::TestApp;

/// Wednesday 2030-01-09 12:00 UTC.
const WEDNESDAY: i64 = 1_894_190_400_000;
/// The Monday after it, 01:00 UTC.
const NEXT_MONDAY: i64 = 1_894_582_800_000;

/// A library of 30 flac songs on three albums: songs 0 to 24 from the
/// 1990s, 0 to 21 seven minutes long or more, songs 0 to 20 rated five
/// stars by `user`, and songs 0 to 11 played by them twice two days before
/// `WEDNESDAY`. So lossless (30), long ones (22), the 1990s (25) and five
/// stars (21) qualify to rotate; never played (18), forgotten favourites
/// (9) and deep cuts (8) are too thin.
fn library(user: &str) -> String {
    let mut seed = "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
         updated_at) VALUES ('art-1', 'Someone', 'someone', 'person', 0, 0);"
        .to_owned();
    for album in 0..3 {
        seed += &format!(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) \
             VALUES ('alb-{album}', 'root-1', 'g-{album}', 'Album {album}', 'album {album}', \
             'art-1', 'manual', 0, 0);"
        );
    }
    for n in 0..30 {
        let year = if n < 25 { 1990 + n % 10 } else { 2015 };
        let seconds = if n < 22 { 480 } else { 200 };
        seed += &format!(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, ingest_source, imported_at, \
             membership_source, availability, duration_seconds, year) VALUES ('trk-{n:02}', \
             'alb-{album}', 'root-1', '/music/{n}.flac', '{n}.flac', 'h-{n}', 4096, 0, 's', \
             'Song {n}', 'song {n}', 'Album {album}', 'album {album}', 'flac', 'scan', {n}, \
             'automatic', 'indexed', {seconds}, {year});",
            album = n / 10
        );
    }
    for n in 0..21 {
        seed += &format!(
            "INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at) \
             VALUES ('{user}', 'track', 'trk-{n:02}', 5, 1);"
        );
    }
    for n in 0..12 {
        for play in 0..2 {
            seed += &format!(
                "INSERT INTO library_play_history (id, user_id, local_track_id, local_album_id, \
                 local_artist_id, track_name, artist_name, duration_ms, played_at) VALUES \
                 ('play-{n}-{play}', '{user}', 'trk-{n:02}', 'alb-{album}', 'art-1', 'Song {n}', \
                 'Someone', 480000, {at});",
                album = n / 10,
                at = WEDNESDAY - 2 * DAY_MS + play
            );
        }
    }
    seed
}

async fn call(
    app: &TestApp,
    auth: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    app.call(method, uri, &[("authorization", auth)], body)
        .await
}

/// The caller's lists on rotation, by name.
async fn rotation_lists(app: &TestApp, auth: &str) -> Vec<Value> {
    let (status, list) = call(app, auth, "GET", "/api/v3/playlists", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let mut lists: Vec<Value> = list["playlists"]
        .as_array()
        .expect("playlists")
        .iter()
        .filter(|playlist| playlist["kind"] == "rotation")
        .cloned()
        .collect();
    lists.sort_by_key(|list| list["name"].as_str().unwrap_or_default().to_owned());
    lists
}

fn names(lists: &[Value]) -> Vec<String> {
    lists
        .iter()
        .map(|list| list["name"].as_str().unwrap_or_default().to_owned())
        .collect()
}

fn rotating(lists: &[Value]) -> Vec<String> {
    lists
        .iter()
        .filter(|list| list["rotation"]["always_on"] == json!(false))
        .map(|list| list["name"].as_str().unwrap_or_default().to_owned())
        .collect()
}

async fn refresh(app: &TestApp, user_id: &str, at: i64) -> rotation::Written {
    let state = app.state().catalog.collections.clone();
    rotation::refresh(&state, user_id, at, |_| Ok(()))
        .await
        .expect("the refresh runs")
}

async fn clear_rotation_tables(app: &TestApp) {
    app.seed(
        "DELETE FROM catalog_playlist_tracks;
         DELETE FROM catalog_playlists;
         DELETE FROM library_play_history;
         DELETE FROM catalog_user_ratings;
         DELETE FROM local_track_external_identities;
         DELETE FROM local_album_external_identities;
         DELETE FROM local_tracks;
         DELETE FROM local_albums;
         DELETE FROM local_artists;"
            .to_owned(),
    )
    .await;
}

/// Rotation lifecycle phases (five lists + read-only web/Subsonic, Monday
/// rotation + pinning, turning off + saved copies) share one boot using
/// distinct users and clean seeded tables between phases.
#[tokio::test]
async fn rotation_lists_lifecycle_pinning_and_turn_off() {
    let app = TestApp::start("rotation-lists-lifecycle").await;

    phase_five_lists_nobody_can_edit(&app).await;
    clear_rotation_tables(&app).await;
    phase_monday_rotates_and_keeps_pinned(&app).await;
    clear_rotation_tables(&app).await;
    phase_off_deletes_lists_and_copy_is_own(&app).await;
    clear_rotation_tables(&app).await;
    phase_lists_follow_each_persons_taste(&app).await;

    app.stop().await;
}

/// Needle Drop year-rollover and mid-week handoff phases share one boot.
#[tokio::test]
async fn rotation_needle_drop_rollover_and_midweek_handoff() {
    let app = TestApp::start("rotation-needle-drop").await;

    phase_needle_drop_keeps_most_played_and_hands_on(&app).await;
    clear_rotation_tables(&app).await;
    phase_mid_week_new_year_handoff(&app).await;

    app.stop().await;
}

/// A person with plays, ratings and a 30-song library gets the two
/// always-on lists and three rotating ones from what qualifies, each an
/// ordinary playlist that says it is on rotation. Nobody may change one:
/// adding a song, renaming it or making it public is refused on the web
/// and through Subsonic, which lists it read-only. Another person reads
/// none of it. Songs 13 and 20 are copies of one verified recording, so
/// Five stars and Forgotten favourites count them once.
async fn phase_five_lists_nobody_can_edit(app: &TestApp) {
    let ada = app.login_user("ada").await;
    let bob = app.login_user("bob").await;
    app.seed(library(&ada.user_id)).await;
    app.seed(
        "INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
         ('alb-1', 'musicbrainz', 'g1', 'rel-1', 'manual', 1), \
         ('alb-2', 'musicbrainz', 'g2', 'rel-2', 'manual', 1); \
         INSERT INTO local_track_external_identities (local_track_id, provider, recording_mbid, \
         release_mbid, release_track_mbid, decision_source, selected_at) VALUES \
         ('trk-13', 'musicbrainz', 'cccccccc-0000-4000-8000-000000000001', 'rel-1', 'rt-13', \
         'manual', 1), \
         ('trk-20', 'musicbrainz', 'cccccccc-0000-4000-8000-000000000001', 'rel-2', 'rt-20', \
         'manual', 1);",
    )
    .await;
    let auth = ada.authorization.as_str();

    let written = refresh(app, &ada.user_id, WEDNESDAY).await;
    assert_eq!(written.created, 6, "{written:?}");
    let held: i64 = app
        .db()
        .query_row("SELECT COUNT(*) FROM library_user_albums", [], |row| {
            row.get(0)
        })
        .expect("library rows count");
    assert_eq!(held, 0, "a list the app made puts nothing in her library");
    let lists = rotation_lists(app, auth).await;
    assert_eq!(
        lists.len(),
        6,
        "five and Needle Drop beside them: {lists:?}"
    );
    let names = names(&lists);
    assert!(
        names.contains(&"Added recently".to_owned())
            && names.contains(&"On repeat".to_owned())
            && names.contains(&"Needle Drop 2030".to_owned()),
        "{names:?}"
    );
    let rotating = rotating(&lists);
    assert_eq!(rotating.len(), 3, "{names:?}");
    for name in &rotating {
        assert!(
            ["Lossless", "Long ones", "The 1990s", "Five stars"].contains(&name.as_str()),
            "{name} does not qualify"
        );
    }
    for list in &lists {
        assert_eq!(list["can_edit"], false, "{list}");
        assert_eq!(list["can_delete"], true, "{list}");
        assert_eq!(list["is_public"], false, "{list}");
    }
    let on_repeat = lists
        .iter()
        .find(|list| list["name"] == "On repeat")
        .expect("on repeat");
    assert_eq!(on_repeat["track_count"], 12, "{on_repeat}");
    assert_eq!(on_repeat["rotation"]["idea"], "on_repeat");
    assert_eq!(on_repeat["rotation"]["always_on"], true);

    let (status, mine) = call(app, auth, "GET", "/api/v3/me/rotation", None).await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    assert_eq!(mine["enabled"], true, "{mine}");
    assert_eq!(mine["waiting"].as_array().map(Vec::len), Some(1), "{mine}");
    assert_eq!(
        mine["thin"],
        json!(["forgotten_favourites", "deep_cuts", "never_played"]),
        "{mine}"
    );
    let counted: Vec<(String, i64)> = app
        .db()
        .prepare(
            "SELECT idea, match_count FROM catalog_rotation_lists WHERE user_id = ?1 \
             AND idea IN ('five_stars', 'forgotten_favourites') ORDER BY idea",
        )
        .and_then(|mut read| {
            read.query_map([&ada.user_id], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect()
        })
        .expect("match counts");
    assert_eq!(
        counted,
        [
            ("five_stars".to_owned(), 20),
            ("forgotten_favourites".to_owned(), 8)
        ]
    );
    // Nobody else's list shows them, not even as a private stub, an
    // admin's included.
    let ada_ids: Vec<Value> = lists.iter().map(|list| list["id"].clone()).collect();
    let admin = app.login_admin().await;
    for (who, auth) in [
        ("bob", bob.authorization.as_str()),
        ("admin", admin.as_str()),
    ] {
        let (status, theirs) = call(app, auth, "GET", "/api/v3/playlists", None).await;
        assert_eq!(status, StatusCode::OK, "{theirs}");
        let shown: Vec<&Value> = theirs["playlists"]
            .as_array()
            .expect("playlists")
            .iter()
            .filter(|item| ada_ids.contains(&item["id"]))
            .collect();
        assert!(shown.is_empty(), "{who} sees ada's lists: {shown:?}");
    }

    let id = on_repeat["id"].as_str().expect("id").to_owned();
    let track = json!({"track_name": "One", "artist_name": "Someone", "album_name": "Album"});
    for (method, uri, body) in [
        (
            "POST",
            format!("/api/v3/playlists/{id}/tracks"),
            json!({"tracks": [track]}),
        ),
        (
            "PUT",
            format!("/api/v3/playlists/{id}"),
            json!({"name": "Mine now"}),
        ),
        (
            "PATCH",
            format!("/api/v3/playlists/{id}/visibility"),
            json!({"is_public": true}),
        ),
    ] {
        let (status, body) = call(app, auth, method, &uri, Some(body)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {body}");
    }

    app.set_compat(true, false).await;
    let (status, password) = call(
        app,
        auth,
        "POST",
        "/api/v3/me/app-passwords",
        Some(json!({"name": "Phone"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{password}");
    let subsonic = |call: &str| {
        let sep = if call.contains('?') { '&' } else { '?' };
        format!(
            "/subsonic/rest/{call}{sep}u=ada&p={}&v=1.16.1&c=journey&f=json",
            password["secret"].as_str().expect("secret")
        )
    };
    let (status, listed) = app.call("GET", &subsonic("getPlaylists"), &[], None).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let listed = listed["subsonic-response"]["playlists"]["playlist"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let in_app = listed
        .iter()
        .find(|playlist| playlist["name"] == "On repeat")
        .expect("the app lists it");
    assert_eq!(in_app["readonly"], true, "{in_app}");
    let app_id = in_app["id"].as_str().expect("app id").to_owned();
    let (status, opened) = app
        .call(
            "GET",
            &subsonic(&format!("getPlaylist?id={app_id}")),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    let song = opened["subsonic-response"]["playlist"]["entry"][0]["id"]
        .as_str()
        .expect("a song id")
        .to_owned();
    for call_name in [
        format!("updatePlaylist?playlistId={app_id}&name=Mine"),
        format!("updatePlaylist?playlistId={app_id}&songIdToAdd={song}"),
        format!("createPlaylist?playlistId={app_id}&songId={song}"),
    ] {
        let (_, answer) = app.call("GET", &subsonic(&call_name), &[], None).await;
        assert_eq!(
            answer["subsonic-response"]["status"], "failed",
            "{call_name}: {answer}"
        );
    }
    let after = rotation_lists(app, auth).await;
    let still = after
        .iter()
        .find(|list| list["id"] == json!(id))
        .expect("still there");
    assert_eq!(
        (still["name"].clone(), still["track_count"].clone()),
        (json!("On repeat"), json!(12)),
        "{still}"
    );
}

/// Across a Monday the rotating lists are picked again: the one that waited
/// comes on, a pinned one stays as it was, and an unpinned one goes. A
/// second run in the same week writes nothing, and no list's time moves.
/// The always-on lists cannot be pinned.
async fn phase_monday_rotates_and_keeps_pinned(app: &TestApp) {
    let ada = app.login_user("monday-ada").await;
    app.seed(library(&ada.user_id)).await;
    let auth = ada.authorization.as_str();

    refresh(app, &ada.user_id, WEDNESDAY).await;
    let before = rotation_lists(app, auth).await;
    let again = refresh(app, &ada.user_id, WEDNESDAY + DAY_MS).await;
    assert_eq!(
        again,
        rotation::Written::default(),
        "a re-run writes nothing"
    );
    let unchanged = rotation_lists(app, auth).await;
    let stamps = |lists: &[Value]| {
        lists
            .iter()
            .map(|list| (list["id"].clone(), list["updated_at"].clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(stamps(&unchanged), stamps(&before));

    let always = before
        .iter()
        .find(|list| list["name"] == "Added recently")
        .expect("added recently");
    let (status, body) = call(
        app,
        auth,
        "PUT",
        &format!(
            "/api/v3/playlists/{}/rotation",
            always["id"].as_str().expect("id")
        ),
        Some(json!({"pinned": true})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    let rotating_before = rotating(&before);
    let kept = before
        .iter()
        .find(|list| list["name"] == json!(rotating_before[0]))
        .expect("a rotating list");
    let (status, pinned) = call(
        app,
        auth,
        "PUT",
        &format!(
            "/api/v3/playlists/{}/rotation",
            kept["id"].as_str().expect("id")
        ),
        Some(json!({"pinned": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pinned}");
    assert_eq!(pinned["rotation"]["pinned"], true, "{pinned}");

    let monday = refresh(app, &ada.user_id, NEXT_MONDAY).await;
    assert_eq!((monday.created, monday.dropped), (1, 1), "{monday:?}");
    let after = rotation_lists(app, auth).await;
    let rotating_after = rotating(&after);
    assert_eq!(rotating_after.len(), 3, "{rotating_after:?}");
    assert!(
        rotating_after.contains(&rotating_before[0]),
        "the pinned one stays"
    );
    let kept_after = after
        .iter()
        .find(|list| list["id"] == kept["id"])
        .expect("the pinned list keeps its playlist");
    assert_eq!(kept_after["rotation"]["pinned"], true);
    let came_on: Vec<&String> = rotating_after
        .iter()
        .filter(|name| !rotating_before.contains(name))
        .collect();
    assert_eq!(
        came_on.len(),
        1,
        "the one that waited comes on: {rotating_after:?}"
    );
}

/// Turning lists on rotation off deletes them and says so; a copy saved
/// before is the person's own playlist, which they may change.
async fn phase_off_deletes_lists_and_copy_is_own(app: &TestApp) {
    let ada = app.login_user("off-ada").await;
    app.seed(library(&ada.user_id)).await;
    let auth = ada.authorization.as_str();
    refresh(app, &ada.user_id, WEDNESDAY).await;
    let lists = rotation_lists(app, auth).await;
    let added = lists
        .iter()
        .find(|list| list["name"] == "Added recently")
        .expect("added recently");

    let (status, copy) = call(
        app,
        auth,
        "POST",
        &format!(
            "/api/v3/playlists/{}/rotation/copy",
            added["id"].as_str().expect("id")
        ),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{copy}");
    assert_eq!(copy["kind"], "own", "{copy}");
    assert_eq!(copy["can_edit"], true, "{copy}");
    assert_eq!(copy["track_count"], added["track_count"], "{copy}");
    assert!(
        copy["name"]
            .as_str()
            .is_some_and(|name| name.starts_with("Added recently (")),
        "{copy}"
    );
    let copy_id = copy["id"].as_str().expect("id").to_owned();
    let (status, renamed) = call(
        app,
        auth,
        "PUT",
        &format!("/api/v3/playlists/{copy_id}"),
        Some(json!({"name": "Keepers"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{renamed}");

    let (status, off) = call(
        app,
        auth,
        "PUT",
        "/api/v3/me/rotation",
        Some(json!({"enabled": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{off}");
    assert_eq!(off["enabled"], false, "{off}");
    assert!(rotation_lists(app, auth).await.is_empty());
    let (status, kept) = call(
        app,
        auth,
        "GET",
        &format!("/api/v3/playlists/{copy_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the copy stays: {kept}");
    let quiet = refresh(app, &ada.user_id, WEDNESDAY + DAY_MS).await;
    assert_eq!(quiet, rotation::Written::default(), "off makes nothing");
    assert!(rotation_lists(app, auth).await.is_empty());
}

/// A library two people share: 30 songs by Willow Fen ("Fen 0" to "Fen
/// 29") and 30 by Harbour Gale ("Gale 0" to "Gale 29"), all flac, seven
/// minutes long, from the 1990s and never played. `fen` has Willow Fen in
/// their taste and `gale` Harbour Gale.
fn shared_library(fen: &str, gale: &str) -> String {
    let mut seed = String::new();
    for (n, (artist, name, user)) in [("fen", "Willow Fen", fen), ("gale", "Harbour Gale", gale)]
        .into_iter()
        .enumerate()
    {
        let mbid = format!("aaaaaaaa-0000-4000-8000-00000000000{n}");
        seed += &format!(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
             updated_at, converged_mbid) VALUES ('art-{artist}', '{name}', '{artist}', \
             'person', 0, 0, '{mbid}'); \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) VALUES ('alb-{artist}', \
             'root-1', 'g-{artist}', '{name}', '{artist}', 'art-{artist}', 'manual', 0, 0); \
             INSERT INTO catalog_taste_artists (user_id, artist_mbid_lower, artist_mbid, name, \
             plays, imported_listens, months_active, weight, is_seed, group_no) VALUES \
             ('{user}', '{mbid}', '{mbid}', '{name}', 12, 0, 3, 1.0, 1, 0);"
        );
        let title = if artist == "fen" { "Fen" } else { "Gale" };
        for track in 0..30 {
            seed += &format!(
                "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
                 path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
                 album_title, album_title_folded, file_format, ingest_source, imported_at, \
                 membership_source, availability, duration_seconds, year) VALUES \
                 ('trk-{artist}-{track}', 'alb-{artist}', 'root-1', '/music/{artist}/{track}.flac', \
                 '{artist}/{track}.flac', 'h-{artist}-{track}', 4096, 0, 's', '{title} {track}', \
                 '{artist} {track}', '{name}', '{artist}', 'flac', 'scan', {track}, 'automatic', \
                 'indexed', 480, 1995); \
                 INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
                 VALUES ('trk-{artist}-{track}', 0, 'art-{artist}', 'primary');"
            );
        }
    }
    seed
}

/// How many of the first 30 songs of each of the caller's lists that draw
/// from the whole library start with `title`, by list name.
async fn leading(app: &TestApp, auth: &str, title: &str) -> Vec<(String, usize)> {
    let mut found = Vec::new();
    for list in rotation_lists(app, auth).await {
        let name = list["name"].as_str().unwrap_or_default().to_owned();
        if ["Never played", "Lossless", "Long ones", "The 1990s"].contains(&name.as_str()) {
            let songs = song_names(app, auth, &list["id"]).await;
            assert_eq!(songs.len(), 50, "{name}: {songs:?}");
            let mine = songs
                .iter()
                .take(30)
                .filter(|song| song.starts_with(title))
                .count();
            found.push((name, mine));
        }
    }
    found
}

/// On a library two people share, the lists drawn from all of it put each
/// person's own artists first: Never played, Lossless, Long ones and the
/// decade list fill with their 30 songs, then 20 of the other's. Turning
/// "Lists follow my taste" off gives the plain shuffle again, for them
/// alone.
async fn phase_lists_follow_each_persons_taste(app: &TestApp) {
    let fen = app.login_user("taste-fen").await;
    let gale = app.login_user("taste-gale").await;
    app.seed(shared_library(&fen.user_id, &gale.user_id)).await;
    refresh(app, &fen.user_id, WEDNESDAY).await;
    refresh(app, &gale.user_id, WEDNESDAY).await;

    let all_first =
        |lists: &[(String, usize)]| lists.len() == 4 && lists.iter().all(|(_, mine)| *mine == 30);
    let fens = leading(app, &fen.authorization, "Fen").await;
    assert!(all_first(&fens), "{fens:?}");
    let gales = leading(app, &gale.authorization, "Gale").await;
    assert!(all_first(&gales), "{gales:?}");

    let (status, off) = call(
        app,
        &fen.authorization,
        "PUT",
        "/api/v3/me/rotation",
        Some(json!({"follow_taste": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{off}");
    assert_eq!(
        (&off["enabled"], &off["follow_taste"]),
        (&json!(true), &json!(false))
    );
    refresh(app, &fen.user_id, WEDNESDAY + 1).await;
    let fens = leading(app, &fen.authorization, "Fen").await;
    assert_eq!(fens.len(), 4, "{fens:?}");
    assert!(fens.iter().all(|(_, mine)| *mine < 30), "{fens:?}");
    let (_, theirs) = call(app, &gale.authorization, "GET", "/api/v3/me/rotation", None).await;
    assert_eq!(theirs["follow_taste"], true, "{theirs}");
    assert!(all_first(&leading(app, &gale.authorization, "Gale").await));
}

/// One play of `track` by `user` at `at`, as `id`.
fn play(id: &str, user: &str, track: &str, at: i64) -> String {
    format!(
        "INSERT INTO library_play_history (id, user_id, local_track_id, local_album_id, \
         local_artist_id, track_name, artist_name, duration_ms, played_at) VALUES \
         ('{id}', '{user}', '{track}', 'alb-0', 'art-1', 'Song', 'Someone', 480000, {at});"
    )
}

/// The song names of the caller's playlist `id`, in order.
async fn song_names(app: &TestApp, auth: &str, id: &Value) -> Vec<String> {
    let id = id.as_str().expect("id");
    let (status, detail) = call(app, auth, "GET", &format!("/api/v3/playlists/{id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    detail["tracks"]
        .as_array()
        .expect("tracks")
        .iter()
        .map(|track| track["track_name"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// Needle Drop holds the songs played most this year, most played first,
/// and leaves out last year's plays. It is on beside the five, always on,
/// and read-only. In a new year last year's list becomes an ordinary
/// playlist its owner may change, and the new year's starts once it has
/// ten songs.
async fn phase_needle_drop_keeps_most_played_and_hands_on(app: &TestApp) {
    let ada = app.login_user("nd-ada").await;
    let auth = ada.authorization.as_str();
    let mut seed = library(&ada.user_id);
    for n in 0..5 {
        seed += &play(
            &format!("top-{n}"),
            &ada.user_id,
            "trk-12",
            WEDNESDAY - DAY_MS + n,
        );
    }
    // 2029-12-31: last year, so it counts for nothing this year.
    for n in 0..9 {
        seed += &play(
            &format!("old-{n}"),
            &ada.user_id,
            "trk-13",
            WEDNESDAY - 9 * DAY_MS + n,
        );
    }
    app.seed(seed).await;

    refresh(app, &ada.user_id, WEDNESDAY).await;
    let lists = rotation_lists(app, auth).await;
    let needle = lists
        .iter()
        .find(|list| list["name"] == "Needle Drop 2030")
        .expect("needle drop");
    assert_eq!(needle["rotation"]["idea"], "needle_drop", "{needle}");
    assert_eq!(needle["rotation"]["always_on"], true, "{needle}");
    assert_eq!(needle["can_edit"], false, "{needle}");
    assert_eq!(
        rotating(&lists).len(),
        3,
        "it takes none of the five: {lists:?}"
    );
    let songs = song_names(app, auth, &needle["id"]).await;
    assert_eq!(songs.len(), 13, "{songs:?}");
    assert_eq!(songs[0], "Song 12", "most played first: {songs:?}");
    assert!(
        !songs.contains(&"Song 13".to_owned()),
        "last year's plays: {songs:?}"
    );
    let last_year = needle["id"].clone();

    // A Wednesday in 2031, with ten songs played that year.
    let next_year = WEDNESDAY + 364 * DAY_MS;
    let mut plays = String::new();
    for n in 0..10 {
        plays += &play(
            &format!("new-{n}"),
            &ada.user_id,
            &format!("trk-{:02}", 20 + n),
            next_year - DAY_MS,
        );
    }
    app.seed(plays).await;
    refresh(app, &ada.user_id, next_year).await;

    let lists = rotation_lists(app, auth).await;
    let names = names(&lists);
    assert!(names.contains(&"Needle Drop 2031".to_owned()), "{names:?}");
    assert!(!names.contains(&"Needle Drop 2030".to_owned()), "{names:?}");
    let (status, kept) = call(
        app,
        auth,
        "GET",
        &format!("/api/v3/playlists/{}", last_year.as_str().expect("id")),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "last year's list stays: {kept}");
    assert_eq!(kept["name"], "Needle Drop 2030", "{kept}");
    let (status, mine) = call(app, auth, "GET", "/api/v3/playlists", None).await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    let summary = mine["playlists"]
        .as_array()
        .expect("playlists")
        .iter()
        .find(|list| list["id"] == last_year)
        .cloned()
        .expect("listed");
    assert_eq!(
        (summary["kind"].clone(), summary["can_edit"].clone()),
        (json!("own"), json!(true)),
        "an ordinary playlist of hers now: {summary}"
    );
    assert_eq!(song_names(app, auth, &last_year).await.len(), 13);
}

/// When a new year starts mid-week (Tuesday 2030-12-31 -> Wednesday
/// 2031-01-01 -> Thursday 2031-01-02), handing off last year's Needle Drop
/// on Jan 1 must not look like a mid-week deletion and block the new year's
/// Needle Drop when the person reaches 10 plays on Jan 2. Turning rotation
/// off deletes the live year's Needle Drop while keeping the handed-off
/// past year's list. `rotation.year` names the year only for Needle Drop.
async fn phase_mid_week_new_year_handoff(app: &TestApp) {
    let ada = app.login_user("midweek-ada").await;
    let auth = ada.authorization.as_str();
    // 2030-12-31 12:00 UTC (Tuesday), 2031-01-01 12:00 UTC (Wednesday),
    // 2031-01-02 12:00 UTC (Thursday): all inside the same Mon-Sun week.
    let dec_31 = WEDNESDAY + 356 * DAY_MS;
    let jan_01 = WEDNESDAY + 357 * DAY_MS;
    let jan_02 = WEDNESDAY + 358 * DAY_MS;

    let mut seed = library(&ada.user_id);
    for n in 0..10 {
        seed += &play(
            &format!("y2030-{n}"),
            &ada.user_id,
            &format!("trk-{n:02}"),
            dec_31 - DAY_MS + n,
        );
    }
    app.seed(seed).await;

    refresh(app, &ada.user_id, dec_31).await;
    let lists = rotation_lists(app, auth).await;
    let needle_2030 = lists
        .iter()
        .find(|list| list["name"] == "Needle Drop 2030")
        .expect("needle drop 2030 live");
    assert_eq!(
        needle_2030["rotation"]["year"],
        json!(2030),
        "{needle_2030}"
    );
    let added = lists
        .iter()
        .find(|list| list["name"] == "Added recently")
        .expect("added recently live");
    assert_eq!(added["rotation"]["year"], Value::Null, "{added}");
    let id_2030 = needle_2030["id"].as_str().expect("id").to_owned();

    // Jan 1 with no 2031 plays yet hands off 2030 as an ordinary playlist.
    refresh(app, &ada.user_id, jan_01).await;
    let lists_jan1 = rotation_lists(app, auth).await;
    assert!(
        !lists_jan1
            .iter()
            .any(|list| list["rotation"]["idea"] == "needle_drop"),
        "no live needle drop before 10 plays in 2031: {lists_jan1:?}"
    );

    // Reaching 10 plays on Jan 2 (same week) brings Needle Drop 2031 live at once.
    let mut jan2_plays = String::new();
    for n in 0..10 {
        jan2_plays += &play(
            &format!("y2031-{n}"),
            &ada.user_id,
            &format!("trk-{:02}", 10 + n),
            jan_02 - 6 * 3_600_000 + n,
        );
    }
    app.seed(jan2_plays).await;
    refresh(app, &ada.user_id, jan_02).await;

    let lists_jan2 = rotation_lists(app, auth).await;
    let needle_2031 = lists_jan2
        .iter()
        .find(|list| list["name"] == "Needle Drop 2031")
        .expect("needle drop 2031 goes live in the same partial week");
    assert_eq!(
        needle_2031["rotation"]["year"],
        json!(2031),
        "{needle_2031}"
    );
    let id_2031 = needle_2031["id"].as_str().expect("id").to_owned();

    // Turning rotation off deletes live Needle Drop 2031 but keeps handed-off 2030.
    let (status, off) = call(
        app,
        auth,
        "PUT",
        "/api/v3/me/rotation",
        Some(json!({"enabled": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{off}");
    let (status_2031, _) = call(
        app,
        auth,
        "GET",
        &format!("/api/v3/playlists/{id_2031}"),
        None,
    )
    .await;
    assert_eq!(status_2031, StatusCode::NOT_FOUND, "live 2031 deleted");
    let (status_2030, kept_2030) = call(
        app,
        auth,
        "GET",
        &format!("/api/v3/playlists/{id_2030}"),
        None,
    )
    .await;
    assert_eq!(
        status_2030,
        StatusCode::OK,
        "handed-off 2030 kept: {kept_2030}"
    );
    assert_eq!(kept_2030["kind"], "own", "{kept_2030}");
}
