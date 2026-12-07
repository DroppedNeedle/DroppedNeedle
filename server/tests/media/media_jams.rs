//! Jams: a host shares their queue with the people they invite. Members
//! add songs and remove their own; only the host moves songs, approves,
//! says what plays and ends it. Strangers see nothing, and someone who
//! leaves or is removed is cut off at once and told on their stream.

use std::time::Duration;

use axum::http::StatusCode;
use droppedneedle_kernel::events::Subscription;
use serde_json::{Value, json};

use crate::common::TestApp;

/// Three library songs on one album.
const SONGS: &str = "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
     updated_at) VALUES ('j-artist', 'Someone', 'someone', 'person', 0, 0); \
     INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id, \
     grouping_source, created_at, updated_at) VALUES ('j-album', 'root-1', 'g-j', 'Something', \
     'something', 'j-artist', 'manual', 0, 0); \
     INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, \
     file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title, \
     album_title_folded, file_format, ingest_source, imported_at, membership_source, availability) \
     VALUES \
     ('song-1', 'j-album', 'root-1', '/m/1.flac', 'S/1.flac', 'h1', 1, 0, 's', 'One', 'one', \
      'Something', 'something', 'flac', 'scan', 0, 'automatic', 'indexed'), \
     ('song-2', 'j-album', 'root-1', '/m/2.flac', 'S/2.flac', 'h2', 1, 0, 's', 'Two', 'two', \
      'Something', 'something', 'flac', 'scan', 0, 'automatic', 'indexed'), \
     ('song-3', 'j-album', 'root-1', '/m/3.flac', 'S/3.flac', 'h3', 1, 0, 's', 'Three', 'three', \
      'Something', 'something', 'flac', 'scan', 0, 'automatic', 'indexed');";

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

/// The songs' track ids in play order, with each one's state.
fn order(jam: &Value) -> Vec<(String, String)> {
    jam["songs"]
        .as_array()
        .expect("songs")
        .iter()
        .map(|song| {
            (
                song["track_id"].as_str().unwrap_or_default().to_owned(),
                song["state"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

/// The next `name` frame on `stream`, within a few seconds.
async fn heard(stream: &mut Subscription, name: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let frame = stream.next().await.expect("the stream stays open");
            if frame.name() == name {
                return serde_json::from_str::<Value>(frame.data()).expect("json");
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {name} frame"))
}

#[tokio::test]
async fn a_jam_is_shared_with_the_people_invited_and_cut_off_when_they_go() {
    let app = TestApp::start("media-jams").await;
    app.seed(SONGS).await;
    let host = app.login_user("host").await;
    let guest = app.login_user("guest").await;
    let stranger = app.login_user("stranger").await;
    let (h, g, s) = (
        host.authorization.as_str(),
        guest.authorization.as_str(),
        stranger.authorization.as_str(),
    );
    let mut guest_stream = app.state().events.subscribe(&guest.user_id);

    // The host starts a Jam from their queue, the first song playing.
    let (status, jam) = call(
        &app,
        h,
        "POST",
        "/api/v3/jams",
        Some(json!({"track_ids": ["song-1", "song-2"], "playing_index": 0})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{jam}");
    let id = jam["id"].as_str().expect("id").to_owned();
    let at = |rest: &str| format!("/api/v3/jams/{id}{rest}");
    assert_eq!(jam["name"], json!("host's Jam"));
    assert_eq!(jam["you_host"], json!(true));
    assert_eq!(jam["approval"], json!("host_approves"));
    let first_song = &jam["songs"][0];
    assert_eq!(
        (
            &first_song["album_id"],
            &first_song["format"],
            &first_song["art_missing"]
        ),
        (&json!("j-album"), &json!("flac"), &json!(true)),
        "a song carries what a player needs: {first_song}"
    );
    let first = first_song["item_id"].clone();
    assert_eq!(jam["playing_item_id"], first);
    let (status, body) = call(
        &app,
        h,
        "POST",
        "/api/v3/jams",
        Some(json!({"track_ids": []})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "one Jam at a time: {body}");

    // Only the people in it see it; a stranger can't even tell it exists.
    for (method, rest, body) in [
        ("GET", "", None),
        ("POST", "/songs", Some(json!({"track_ids": ["song-3"]}))),
        ("POST", "/join", None),
        ("POST", "/end", None),
    ] {
        let (status, answer) = call(&app, s, method, &at(rest), body).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "stranger {method} {rest}: {answer}"
        );
    }
    let (status, body) = call(&app, g, "POST", &at("/join"), None).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "joining needs an invite: {body}"
    );

    // The invite reaches the guest's stream; an invitee sees the Jam.
    let (status, body) = call(
        &app,
        h,
        "POST",
        &at("/invites"),
        Some(json!({"user_ids": [guest.user_id]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let invited = heard(&mut guest_stream, "jam_invited").await;
    assert_eq!(invited["jam_id"], json!(id));
    assert_eq!(invited["host_name"], json!("host"));
    let (status, mine) = call(&app, g, "GET", "/api/v3/jams/mine", None).await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    assert_eq!(mine["jam"], Value::Null, "invited is not in it yet");
    assert_eq!(mine["invites"][0]["jam_id"], json!(id));

    // The guest joins and adds a song to play next. It waits for the
    // host's OK, and only the host can give it.
    let (status, body) = call(&app, g, "POST", &at("/join"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, jam) = call(
        &app,
        g,
        "POST",
        &at("/songs"),
        Some(json!({"track_ids": ["song-3"], "next": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{jam}");
    assert_eq!(
        order(&jam),
        [
            ("song-1", "queued"),
            ("song-3", "suggested"),
            ("song-2", "queued")
        ]
        .map(|(track, state)| (track.to_owned(), state.to_owned())),
        "Play next lands right after the song playing"
    );
    assert_eq!(jam["songs"][1]["added_by"], json!(guest.user_id));
    let changed = heard(&mut guest_stream, "jam_changed").await;
    assert_eq!(changed["ended"], json!(false));
    let waiting_id = jam["songs"][1]["item_id"].as_i64().expect("item");
    let approve = at(&format!("/songs/{waiting_id}/approve"));
    let (status, body) = call(&app, g, "POST", &approve, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, jam) = call(&app, h, "POST", &approve, None).await;
    assert_eq!(status, StatusCode::OK, "{jam}");
    assert_eq!(jam["songs"][1]["state"], json!("queued"));

    // Only the host moves songs, says what plays and changes settings;
    // a member removes only their own song.
    let host_song = jam["songs"][2]["item_id"].as_i64().expect("item");
    for (method, rest, body) in [
        (
            "POST",
            format!("/songs/{host_song}/move"),
            Some(json!({"after_item_id": null})),
        ),
        ("PUT", "/playing".to_owned(), Some(json!({"item_id": null}))),
        (
            "PUT",
            "/settings".to_owned(),
            Some(json!({"name": "Mine now", "approval": "direct", "members_control": false})),
        ),
        ("DELETE", format!("/songs/{host_song}"), None),
        ("POST", "/clear".to_owned(), None),
    ] {
        let (status, answer) = call(&app, g, method, &at(&rest), body).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "guest {method} {rest}: {answer}"
        );
    }

    // With approval switched off, the guest's songs go straight in.
    let (status, body) = call(
        &app,
        h,
        "PUT",
        &at("/settings"),
        Some(json!({"name": "Road Trip", "approval": "direct", "members_control": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, jam) = call(
        &app,
        g,
        "POST",
        &at("/songs"),
        Some(json!({"track_ids": ["song-1"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{jam}");
    let late = jam["songs"][3].clone();
    assert_eq!(late["state"], json!("queued"), "{jam}");
    assert_eq!(late["added_by"], json!(guest.user_id));
    let late_id = late["item_id"].as_i64().expect("item");

    // The host moves the last song to the top of what's next, and the
    // guest takes their own first song back out.
    let (status, jam) = call(
        &app,
        h,
        "POST",
        &at(&format!("/songs/{late_id}/move")),
        Some(json!({"after_item_id": null})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{jam}");
    assert_eq!(
        order(&jam)
            .iter()
            .map(|(track, _)| track.as_str())
            .collect::<Vec<_>>(),
        ["song-1", "song-1", "song-3", "song-2"]
    );
    let guest_song = jam["songs"][2]["item_id"].as_i64().expect("item");
    let (status, jam) = call(
        &app,
        g,
        "DELETE",
        &at(&format!("/songs/{guest_song}")),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{jam}");
    assert_eq!(jam["songs"].as_array().map(Vec::len), Some(3));

    // Removed means cut off: the next call fails and the stream says so.
    let (status, body) = call(
        &app,
        h,
        "DELETE",
        &at(&format!("/members/{}", guest.user_id)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    loop {
        let changed = heard(&mut guest_stream, "jam_changed").await;
        if changed["ended"] == json!(true) {
            break;
        }
    }
    let (status, body) = call(
        &app,
        g,
        "POST",
        &at("/songs"),
        Some(json!({"track_ids": ["song-2"]})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // The host can't leave their own Jam; ending it removes it for good.
    let (status, body) = call(&app, h, "POST", &at("/leave"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, body) = call(&app, h, "POST", &at("/end"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = call(&app, h, "GET", &at(""), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let rows: i64 = app
        .db()
        .query_row(
            "SELECT (SELECT COUNT(*) FROM media_jams) + (SELECT COUNT(*) FROM media_jam_items) \
             + (SELECT COUNT(*) FROM media_jam_members)",
            [],
            |row| row.get(0),
        )
        .expect("count");
    assert_eq!(rows, 0, "an ended Jam leaves nothing behind");
}

#[tokio::test]
async fn a_member_hears_where_the_host_device_plays_the_jam() {
    let app = TestApp::start("media-jam-timeline").await;
    app.seed(SONGS).await;
    let host = app.login_user("host").await;
    let guest = app.login_user("guest").await;
    let (h, g) = (host.authorization.as_str(), guest.authorization.as_str());
    let (status, jam) = call(
        &app,
        h,
        "POST",
        "/api/v3/jams",
        Some(json!({"track_ids": ["song-1", "song-2"], "playing_index": 0})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{jam}");
    let id = jam["id"].as_str().expect("id").to_owned();
    let first = jam["songs"][0]["item_id"].clone();
    for (who, rest, body) in [
        (h, "/invites", Some(json!({"user_ids": [guest.user_id]}))),
        (g, "/join", None),
    ] {
        let (status, answer) =
            call(&app, who, "POST", &format!("/api/v3/jams/{id}{rest}"), body).await;
        assert_eq!(status, StatusCode::OK, "{rest}: {answer}");
    }
    let mut guest_stream = app.state().events.subscribe(&guest.user_id);
    let beat = |track: &str, at: i64, paused: bool| {
        json!({"track_name": "One", "artist_name": "Someone", "device": "web",
               "track_id": track, "progress_ms": at, "is_paused": paused})
    };

    // The host's device says where the song playing is; the guest hears it.
    let (status, body) = call(
        &app,
        h,
        "POST",
        "/api/v3/now-playing",
        Some(beat("song-1", 30_000, false)),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let timeline = heard(&mut guest_stream, "jam_timeline").await;
    assert_eq!(
        (
            &timeline["item_id"],
            &timeline["position_ms"],
            &timeline["playing"]
        ),
        (&first, &json!(30_000), &json!(true))
    );
    let (_, clock) = call(&app, g, "GET", "/api/v3/jams/clock", None).await;
    let since = clock["now_ms"].as_i64().expect("clock") - timeline["at_ms"].as_i64().expect("at");
    assert!(
        (0..5_000).contains(&since),
        "stamped by the server's clock: {since} ms"
    );

    // A pause is heard; a song that is not the Jam's song playing moves nothing,
    // and neither does a guest's device.
    let (status, body) = call(
        &app,
        g,
        "POST",
        "/api/v3/now-playing",
        Some(beat("song-1", 5_000, true)),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = call(
        &app,
        h,
        "POST",
        "/api/v3/now-playing",
        Some(beat("song-2", 1_000, true)),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = call(
        &app,
        h,
        "POST",
        "/api/v3/now-playing",
        Some(beat("song-1", 31_000, true)),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let paused = heard(&mut guest_stream, "jam_timeline").await;
    assert_eq!(
        (&paused["position_ms"], &paused["playing"]),
        (&json!(31_000), &json!(false))
    );
    let (_, jam) = call(&app, g, "GET", &format!("/api/v3/jams/{id}"), None).await;
    assert_eq!(
        jam["timeline"], paused,
        "a member who opens the Jam finds it too"
    );
}

#[tokio::test]
async fn members_skip_and_move_songs_only_while_the_host_lets_them() {
    let app = TestApp::start("media-jam-control").await;
    app.seed(SONGS).await;
    let host = app.login_user("host").await;
    let guest = app.login_user("guest").await;
    let (h, g) = (host.authorization.as_str(), guest.authorization.as_str());
    let (status, jam) = call(
        &app,
        h,
        "POST",
        "/api/v3/jams",
        Some(json!({"track_ids": ["song-1", "song-2", "song-3"], "playing_index": 0})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{jam}");
    assert_eq!(jam["members_control"], false, "off to start with");
    let id = jam["id"].as_str().expect("id").to_owned();
    let at = |rest: &str| format!("/api/v3/jams/{id}{rest}");
    let last = jam["songs"][2]["item_id"].clone();
    for (who, rest, body) in [
        (h, "/invites", Some(json!({"user_ids": [guest.user_id]}))),
        (g, "/join", None),
    ] {
        let (status, answer) = call(&app, who, "POST", &at(rest), body).await;
        assert_eq!(status, StatusCode::OK, "{rest}: {answer}");
    }
    let mut host_stream = app.state().events.subscribe(&host.user_id);
    let skip = json!({"action": "next"});
    let move_up = json!({"after_item_id": null});

    // While the switch is off, a member neither skips nor moves.
    let (status, _) = call(&app, g, "POST", &at("/control"), Some(skip.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(
        &app,
        g,
        "POST",
        &at(&format!("/songs/{last}/move")),
        Some(move_up.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // With it on, a member's skip reaches the host's device, and they move songs.
    let (status, jam) = call(
        &app,
        h,
        "PUT",
        &at("/settings"),
        Some(json!({"name": "Ours", "approval": "direct", "members_control": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{jam}");
    assert_eq!(jam["members_control"], true);
    let (status, body) = call(&app, g, "POST", &at("/control"), Some(skip)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let control = heard(&mut host_stream, "jam_control").await;
    assert_eq!(
        control,
        json!({"jam_id": id, "action": "next", "position_ms": null})
    );
    let (status, body) = call(
        &app,
        g,
        "POST",
        &at("/control"),
        Some(json!({"action": "seek"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a seek needs a place: {body}"
    );
    let (status, jam) = call(
        &app,
        g,
        "POST",
        &at(&format!("/songs/{last}/move")),
        Some(move_up),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{jam}");
    assert_eq!(
        order(&jam)
            .into_iter()
            .map(|(track, _)| track)
            .collect::<Vec<_>>(),
        ["song-1", "song-3", "song-2"],
        "moved up next"
    );

    // A skip is never replayed to a device that opens later.
    let mut later = app.state().events.subscribe(&host.user_id);
    let replayed = tokio::time::timeout(Duration::from_millis(300), async {
        loop {
            match later.next().await {
                Some(frame) if frame.name() == "jam_control" => return true,
                Some(_) => {}
                None => return false,
            }
        }
    })
    .await;
    assert!(!replayed.unwrap_or(false), "no skip replayed");
}
