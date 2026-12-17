//! The media journey through the whole app against the in-repo mock Plex
//! server: save a Plex connection, browse its albums, stream whole bytes,
//! seek a range, then start, progress and stop the play of a library track and
//! find it in history.

use axum::http::StatusCode;
use droppedneedle_testkit::remotes::{PLEX_TOKEN, canned_stream_bytes};
use serde_json::json;

use crate::common::TestApp;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn media_connect_browse_play_seek_stop() {
    let app = TestApp::start("media-plex").await;
    let auth = app.login_admin().await;

    // Seed one four-minute catalog track behind the playback lifecycle.
    seed_track(&app).await;

    // Connect: the admin saves the Plex server; the mock accepts its token.
    let (status, body) = app
        .call(
            "PUT",
            "/api/v3/settings/plex",
            &[("authorization", auth.as_str())],
            Some(json!({
                "plex_url": app.plex().await.base_url,
                "plex_token": PLEX_TOKEN,
                "enabled": true,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = app
        .call(
            "GET",
            "/api/v3/remotes/plex/connection",
            &[("authorization", auth.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["connected"], true);
    assert_eq!(body["source"], "plex");

    // Browse: the mock catalog answers through the unified adapter.
    let (status, body) = app
        .call(
            "GET",
            "/api/v3/remotes/plex/albums",
            &[("authorization", auth.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["total"], 3,
        "mock sections hold exactly three albums: {body}"
    );
    assert_eq!(body["items"][0]["source"], "plex");

    // Play: whole canned bytes with the upstream content type.
    let expected = canned_stream_bytes(b'P');
    let (status, headers, bytes) = app
        .raw(
            "GET",
            "/api/v3/stream/plex/library/parts/1/file.mp3",
            &[("authorization", auth.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get("content-type").and_then(|v| v.to_str().ok()),
        Some("audio/mpeg")
    );
    assert_eq!(bytes, expected);

    // Seek: an exact 100-byte slice with byte-exact framing.
    let (status, headers, bytes) = app
        .raw(
            "GET",
            "/api/v3/stream/plex/library/parts/1/file.mp3",
            &[("authorization", auth.as_str()), ("range", "bytes=100-199")],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        headers.get("content-range").and_then(|v| v.to_str().ok()),
        Some("bytes 100-199/1024")
    );
    assert_eq!(bytes, expected[100..200]);

    // Start: the session opens and presence shows one listener.
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/playback/start",
            &[("authorization", auth.as_str())],
            Some(json!({
                "track_id": "journey-track-1",
                "source": "local",
                "device": "web",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accepted"], true);
    let (status, body) = app
        .call(
            "GET",
            "/api/v3/now-playing",
            &[("authorization", auth.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["sessions"].as_array().expect("sessions").len(), 1);

    // Progress then stop past threshold: the play counts and clears.
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/playback/progress",
            &[("authorization", auth.as_str())],
            Some(json!({
                "track_id": "journey-track-1",
                "source": "local",
                "device": "web",
                "position_ms": 120_000,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/playback/stop",
            &[("authorization", auth.as_str())],
            Some(json!({
                "track_id": "journey-track-1",
                "source": "local",
                "device": "web",
                "position_ms": 240_000,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["scrobbled"], true);
    let (status, body) = app
        .call(
            "GET",
            "/api/v3/now-playing",
            &[("authorization", auth.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["sessions"].as_array().expect("sessions").len(), 0);

    // Reported: exactly one play-history row for the journey track.
    let count: i64 = app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM library_play_history WHERE track_name = 'Meridian Dawn'",
            [],
            |row| row.get(0),
        )
        .expect("history counts");
    assert_eq!(count, 1);
    app.stop().await;
}

/// A part the server relays under a type the compression rules do not list is
/// still sent raw to a client that accepts gzip and br, because its answer
/// advertises Accept-Ranges.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plex_part_relayed_under_an_unlisted_type_is_not_encoded() {
    let app = TestApp::start("media-plex-encoding").await;
    let auth = app.login_admin().await;
    let (status, body) = app
        .call(
            "PUT",
            "/api/v3/settings/plex",
            &[("authorization", auth.as_str())],
            Some(json!({
                "plex_url": app.plex().await.base_url,
                "plex_token": PLEX_TOKEN,
                "enabled": true,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, headers, bytes) = app
        .raw(
            "GET",
            "/api/v3/stream/plex/library/parts/1/file.m4a",
            &[
                ("authorization", auth.as_str()),
                ("accept-encoding", "gzip, br"),
            ],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get("content-type").and_then(|v| v.to_str().ok()),
        Some("application/mp4")
    );
    assert!(headers.get("content-encoding").is_none());
    assert_eq!(
        headers.get("accept-ranges").and_then(|v| v.to_str().ok()),
        Some("bytes")
    );
    assert_eq!(bytes, canned_stream_bytes(b'P'));
}

/// A media server that refuses connections answers the closed-list
/// `REMOTE_UNAVAILABLE` through the whole app, not the generic internal
/// error, on browse and on stream alike: the session gate and the rate
/// limiter pass the cause on to the request boundary, which writes the body.
#[tokio::test]
async fn a_server_that_is_down_answers_remote_unavailable() {
    let app = TestApp::start("media-plex-down").await;
    let auth = app.login_admin().await;
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback binds");
    let plex_url = format!("http://{}", closed.local_addr().expect("has an address"));
    drop(closed);
    let (status, body) = app
        .call(
            "PUT",
            "/api/v3/settings/plex",
            &[("authorization", auth.as_str())],
            Some(json!({
                "plex_url": plex_url,
                "plex_token": PLEX_TOKEN,
                "enabled": true,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, headers, bytes) = app
        .raw(
            "GET",
            "/api/v3/remotes/plex/albums",
            &[
                ("authorization", auth.as_str()),
                ("x-request-id", "remote-down-1"),
            ],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "browse");
    assert_eq!(
        headers.get("x-request-id").unwrap(),
        "remote-down-1",
        "browse"
    );
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("body is json");
    assert_eq!(
        body,
        json!({"error": {
            "code": "REMOTE_UNAVAILABLE",
            "message": "Your media server did not answer or returned an error.",
            "details": {"error_id": "remote-down-1"},
        }}),
        "browse"
    );

    let (status, _, bytes) = app
        .raw(
            "GET",
            "/api/v3/stream/plex/library/parts/1/file.mp3",
            &[
                ("authorization", auth.as_str()),
                ("x-request-id", "stream-down-1"),
            ],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "stream");
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("body is json");
    assert_eq!(
        body,
        json!({"error": {
            "code": "REMOTE_UNAVAILABLE",
            "message": "Your media server did not answer or returned an error.",
            "details": {"error_id": "stream-down-1"},
        }}),
        "stream"
    );
    app.stop().await;
}

/// A media server refusing a person's saved link answers 409
/// `REMOTE_AUTH_FAILED` with no sign-in challenge, never a 401: the person
/// is still signed in, and the same session goes on reading the app. The
/// plain status still reads linked; the checked one asks for a reconnect,
/// and reads linked again while the server does not answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_saved_link_is_a_conflict_and_the_session_stays() {
    use droppedneedle_media::remotes::connections::UserLink;
    use droppedneedle_testkit::remotes::{JELLYFIN_KEY, serve_jellyfin};

    let jellyfin = serve_jellyfin().await.expect("mock Jellyfin starts");
    let app = TestApp::start("media-link-refused").await;
    let admin = app.login_admin().await;
    let (status, body) = app
        .call(
            "PUT",
            "/api/v3/settings/jellyfin",
            &[("authorization", admin.as_str())],
            Some(json!({
                "jellyfin_url": jellyfin.base_url,
                "api_key": JELLYFIN_KEY,
                "user_id": "jf-user-1",
                "enabled": true,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let user = app.login_user("carried").await;
    // The mock refuses every token but JELLYFIN_KEY, so this link is refused.
    // Saving it through the resolver stands in for a link carried from v2.
    app.state()
        .media
        .remotes
        .service
        .resolver()
        .save_link(
            &user.user_id,
            &UserLink::Jellyfin {
                access_token: "token-jellyfin-no-longer-takes".to_owned(),
                jellyfin_user_id: "jf-user-1".to_owned(),
                username: "carried".to_owned(),
            },
        )
        .await
        .expect("link saves");

    let (status, headers, bytes) = app
        .raw(
            "GET",
            "/api/v3/remotes/jellyfin/stats",
            &[("authorization", user.authorization.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(headers.get("www-authenticate").is_none(), "{headers:?}");
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("body is json");
    assert_eq!(body["error"]["code"], "REMOTE_AUTH_FAILED", "{body}");

    let (status, body) = app
        .call(
            "GET",
            "/api/v3/me",
            &[("authorization", user.authorization.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let link = |path: &'static str| {
        let app = &app;
        let authorization = user.authorization.clone();
        async move {
            let (status, body) = app
                .call(
                    "GET",
                    path,
                    &[("authorization", authorization.as_str())],
                    None,
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            (body["link"].clone(), body["connected"].clone())
        }
    };
    let plain = "/api/v3/remotes/jellyfin/connection";
    let checked = "/api/v3/remotes/jellyfin/connection?check=true";
    assert_eq!(link(plain).await, (json!("linked"), json!(true)), "plain");
    assert_eq!(
        link(checked).await,
        (json!("reconnect"), json!(false)),
        "checked"
    );
    let (status, body) = app
        .call(
            "PUT",
            "/api/v3/settings/jellyfin",
            &[("authorization", admin.as_str())],
            Some(json!({
                "jellyfin_url": "http://127.0.0.1:9",
                "api_key": JELLYFIN_KEY,
                "user_id": "jf-user-1",
                "enabled": true,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        link(checked).await,
        (json!("linked"), json!(true)),
        "server down"
    );
    app.stop().await;
}

/// Minimal artist/album/track rows behind the playback lifecycle.
async fn seed_track(app: &TestApp) {
    let seed = [
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
         VALUES ('journey-artist-1', 'Aurora Current', 'aurora current', 'group', 0, 0)",
        "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_id, grouping_source, created_at, updated_at) \
         VALUES ('journey-album-1', 'root-1', 'aurora current/neon meridian', 'Neon Meridian', \
         'neon meridian', 'journey-artist-1', 'manual', 0, 0)",
        "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
         path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
         album_title, album_title_folded, file_format, duration_seconds, ingest_source, \
         imported_at, membership_source) \
         VALUES ('journey-track-1', 'journey-album-1', 'root-1', '/music/meridian.flac', \
         'meridian.flac', 'hash-1', 1024, 0, 'rev-1', 'Meridian Dawn', 'meridian dawn', \
         'Neon Meridian', 'neon meridian', 'flac', 240.0, 'seed', 0, 'manual')",
    ]
    .join(";\n");
    app.seed(&seed).await;
}
