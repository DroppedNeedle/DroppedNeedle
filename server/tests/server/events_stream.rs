//! Live event stream journey through the real app: two signed-in users
//! open `/api/v3/events/stream`. A now-playing heartbeat reaches both as a
//! `snapshot`, a notice for one user reaches only that user, and a tab
//! opened later replays current state plus its own recent notice.

use std::time::Duration;

use axum::Router;
use axum::body::{Body, BodyDataStream};
use axum::http::{Request, StatusCode};
use droppedneedle::create_app;
use droppedneedle_kernel::events::{PlaylistImported, UserNotice};
use futures_util::StreamExt as _;
use serde_json::{Value, json};
use tower::ServiceExt as _;

use crate::auth_e2e::{E2e, HOST, call, login, setup_admin};

/// One open stream, read frame by frame.
struct Stream {
    body: BodyDataStream,
    buffer: String,
}

impl Stream {
    async fn open(app: Router, token: &str) -> Self {
        let request = Request::builder()
            .uri("/api/v3/events/stream")
            .header("host", HOST)
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .expect("request builds");
        let response = app.oneshot(request).await.expect("router responds");
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        assert_eq!(headers["content-type"], "text/event-stream");
        assert_eq!(headers["x-accel-buffering"], "no");
        assert!(
            headers.get("content-encoding").is_none(),
            "the stream is never compressed"
        );
        Self {
            body: response.into_body().into_data_stream(),
            buffer: String::new(),
        }
    }

    /// The next frame, without its blank-line terminator.
    async fn frame(&mut self) -> String {
        loop {
            if let Some(end) = self.buffer.find("\n\n") {
                let frame = self.buffer[..end].to_owned();
                self.buffer.drain(..end + 2);
                return frame;
            }
            let chunk = tokio::time::timeout(Duration::from_secs(5), self.body.next())
                .await
                .expect("a frame arrives in time")
                .expect("the stream stays open")
                .expect("the chunk reads");
            self.buffer
                .push_str(std::str::from_utf8(&chunk).expect("frames are text"));
        }
    }

    /// The next event as (name, JSON payload).
    async fn event(&mut self) -> (String, Value) {
        let frame = self.frame().await;
        let mut name = String::new();
        let mut data = Value::Null;
        for line in frame.lines() {
            if let Some(value) = line.strip_prefix("event: ") {
                name = value.to_owned();
            } else if let Some(value) = line.strip_prefix("data: ") {
                data = serde_json::from_str(value).expect("data is JSON");
            }
        }
        assert!(!name.is_empty(), "an event frame: {frame:?}");
        (name, data)
    }

    /// The next event, which waits for changes to gather: time skips ahead
    /// to when they go out.
    async fn gathered(&mut self) -> (String, Value) {
        tokio::time::pause();
        let event = self.event().await;
        tokio::time::resume();
        event
    }
}

#[tokio::test]
async fn events_stream_journey_presence_notices_and_replay() {
    let e2e = E2e::open("events-stream").await;
    let state = e2e.state();
    let hub = state.events.clone();
    tokio::spawn(
        state
            .media
            .playback
            .presence
            .clone()
            .run(state.media.playback.sessions.clone(), Default::default()),
    );
    let app = create_app(state);

    let (_, admin_token) =
        setup_admin(app.clone(), "e2e-owner", "e2e-owner-password-1", "bearer").await;
    let admin_token = admin_token.as_str().expect("admin token").to_owned();
    let admin_auth = format!("Bearer {admin_token}");
    let (status, body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/admin/users",
        &[("authorization", admin_auth.as_str())],
        Some(json!({"username": "molly", "password": "molly-password-1234"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let molly_id = body["id"].as_str().expect("molly id").to_owned();
    let (status, body, _) = login(app.clone(), "molly", "molly-password-1234", "bearer").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let molly_token = body["token"].as_str().expect("molly token").to_owned();

    // Both streams open with the reconnect delay and the initial hello cursor.
    let mut admin = Stream::open(app.clone(), &admin_token).await;
    let mut molly = Stream::open(app.clone(), &molly_token).await;
    assert_eq!(admin.frame().await, "retry: 5000");
    assert_eq!(molly.frame().await, "retry: 5000");
    let (hello_name, admin_hello) = admin.event().await;
    let (molly_hello_name, molly_hello) = molly.event().await;
    assert_eq!(hello_name, "stream.hello");
    assert_eq!(molly_hello_name, "stream.hello");
    let epoch = admin_hello["epoch"].as_str().expect("epoch").to_owned();
    assert!(!epoch.is_empty());
    assert_eq!(molly_hello["epoch"], epoch);
    let initial_seq = admin_hello["seq"].as_u64().expect("initial seq");
    assert_eq!(molly_hello["seq"].as_u64(), Some(initial_seq));

    // A heartbeat goes to everyone as a presence snapshot.
    let (status, body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/now-playing",
        &[("authorization", admin_auth.as_str())],
        Some(json!({"track_name": "Meridian Dawn", "artist_name": "The Tests"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for stream in [&mut admin, &mut molly] {
        let (name, data) = stream.gathered().await;
        assert_eq!(name, "snapshot");
        assert_eq!(data["sessions"].as_array().expect("sessions").len(), 1);
    }

    // A notice for molly reaches molly only: the admin's next event is the
    // snapshot after the heartbeat clears.
    hub.notify(
        &molly_id,
        UserNotice::PlaylistImported(PlaylistImported {
            playlist_id: "playlist-1".to_owned(),
            event_id: "import-1".to_owned(),
        }),
    );
    let (name, data) = molly.event().await;
    assert_eq!(name, "playlist_imported");
    assert_eq!(
        data,
        json!({"playlist_id": "playlist-1", "event_id": "import-1"})
    );
    let (status, body, _) = call(
        app.clone(),
        "DELETE",
        "/api/v3/now-playing",
        &[("authorization", admin_auth.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (name, data) = admin.gathered().await;
    assert_eq!(name, "snapshot", "the admin never sees molly's notice");
    assert_eq!(data["sessions"].as_array().expect("sessions").len(), 0);

    // A tab molly opens now receives an advanced hello cursor, then replays
    // current state and her recent notice; one the admin opens replays the
    // state alone with the same epoch and monotonic seq.
    let mut late = Stream::open(app.clone(), &molly_token).await;
    assert_eq!(late.frame().await, "retry: 5000");
    let (late_hello_name, late_hello) = late.event().await;
    assert_eq!(late_hello_name, "stream.hello");
    assert_eq!(late_hello["epoch"], epoch);
    let late_seq = late_hello["seq"].as_u64().expect("late seq");
    assert!(late_seq > initial_seq, "seq must advance after events");
    let mut replayed = vec![late.event().await.0, late.event().await.0];
    replayed.sort();
    assert_eq!(replayed, ["playlist_imported", "snapshot"]);
    let mut late_admin = Stream::open(app.clone(), &admin_token).await;
    assert_eq!(late_admin.frame().await, "retry: 5000");
    let (admin_late_name, admin_late_hello) = late_admin.event().await;
    assert_eq!(admin_late_name, "stream.hello");
    assert_eq!(admin_late_hello["epoch"], epoch);
    assert_eq!(admin_late_hello["seq"].as_u64(), Some(late_seq));
    assert_eq!(late_admin.event().await.0, "snapshot");
    hub.close();
    assert!(
        tokio::time::timeout(Duration::from_secs(5), late_admin.body.next())
            .await
            .expect("the stream ends in time")
            .is_none(),
        "closing the hub ends the stream with no notice replayed"
    );

    // A heartbeat is answered with the boot and the newest event meant for
    // its sender, so a page can tell that its stream has died.
    hub.notify(
        &molly_id,
        UserNotice::PlaylistImported(PlaylistImported {
            playlist_id: "playlist-2".to_owned(),
            event_id: "import-2".to_owned(),
        }),
    );
    let mut newest = Vec::new();
    for token in [&admin_token, &molly_token] {
        let auth = format!("Bearer {token}");
        let (status, body, _) = call(
            app.clone(),
            "POST",
            "/api/v3/now-playing",
            &[("authorization", auth.as_str())],
            Some(json!({"track_name": "Meridian Dawn", "artist_name": "The Tests"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["epoch"], epoch);
        newest.push(body["seq"].as_u64().expect("newest event"));
    }
    assert_eq!(newest[0], late_seq, "molly's notice is not the admin's");
    assert!(newest[1] > late_seq, "it is molly's");
}

/// `approvals.changed` is strictly admin-only on live delivery, replay, and
/// heartbeat `seq` cursors, while `profile.display_name_changed` broadcasts
/// from `PATCH /api/v3/me` to every signed-in stream.
#[tokio::test]
async fn approvals_changed_is_admin_only_and_display_name_broadcasts() {
    let e2e = E2e::open("events-stream-admin-scope").await;
    let state = e2e.state();
    let hub = state.events.clone();
    let app = create_app(state);

    let (_, admin_token) = setup_admin(
        app.clone(),
        "scope-owner",
        "scope-owner-password-1",
        "bearer",
    )
    .await;
    let admin_token = admin_token.as_str().expect("admin token").to_owned();
    let admin_auth = format!("Bearer {admin_token}");
    let (status, body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/admin/users",
        &[("authorization", admin_auth.as_str())],
        Some(json!({"username": "molly", "password": "molly-password-1234"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let molly_id = body["id"].as_str().expect("molly id").to_owned();
    let (status, body, _) = login(app.clone(), "molly", "molly-password-1234", "bearer").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let molly_token = body["token"].as_str().expect("molly token").to_owned();
    let molly_auth = format!("Bearer {molly_token}");

    let mut admin = Stream::open(app.clone(), &admin_token).await;
    let mut molly = Stream::open(app.clone(), &molly_token).await;
    assert_eq!(admin.frame().await, "retry: 5000");
    assert_eq!(molly.frame().await, "retry: 5000");
    let (_, admin_hello) = admin.event().await;
    let (_, molly_hello) = molly.event().await;
    let initial_seq = admin_hello["seq"].as_u64().expect("initial seq");
    assert_eq!(molly_hello["seq"].as_u64(), Some(initial_seq));

    // Emit admin-only approvals.changed: admin receives it and their cursor advances;
    // molly's cursor does NOT advance.
    hub.approvals_changed();
    let (name, data) = admin.event().await;
    assert_eq!(name, "approvals.changed");
    assert!(data["event_id"].as_str().is_some_and(|s| !s.is_empty()));

    let mut newest = Vec::new();
    for auth in [&admin_auth, &molly_auth] {
        let (status, body, _) = call(
            app.clone(),
            "POST",
            "/api/v3/now-playing",
            &[("authorization", auth.as_str())],
            Some(json!({"track_name": "Meridian Dawn", "artist_name": "The Tests"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        newest.push(body["seq"].as_u64().expect("seq"));
    }
    assert!(
        newest[0] > initial_seq,
        "admin cursor advances on approvals.changed"
    );
    assert_eq!(
        newest[1], initial_seq,
        "non-admin cursor never advances on approvals.changed"
    );

    // Updating display name broadcasts profile.display_name_changed to everyone.
    // Because molly never received approvals.changed, this is the very first live event she gets.
    let (status, body, _) = call(
        app.clone(),
        "PATCH",
        "/api/v3/me",
        &[("authorization", molly_auth.as_str())],
        Some(json!({"display_name": "Molly M"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    for stream in [&mut admin, &mut molly] {
        let (ev_name, ev_data) = stream.event().await;
        assert_eq!(
            ev_name, "profile.display_name_changed",
            "molly must never see approvals.changed before broadcast"
        );
        assert_eq!(
            ev_data,
            json!({"user_id": molly_id, "display_name": "Molly M"})
        );
    }

    // Late replay: admin replays approvals.changed and profile.display_name_changed;
    // non-admin replays profile.display_name_changed ONLY (never approvals.changed).
    let mut late_admin = Stream::open(app.clone(), &admin_token).await;
    assert_eq!(late_admin.frame().await, "retry: 5000");
    assert_eq!(late_admin.event().await.0, "stream.hello");
    assert_eq!(late_admin.event().await.0, "approvals.changed");
    assert_eq!(late_admin.event().await.0, "profile.display_name_changed");

    let mut late_molly = Stream::open(app.clone(), &molly_token).await;
    assert_eq!(late_molly.frame().await, "retry: 5000");
    assert_eq!(late_molly.event().await.0, "stream.hello");
    assert_eq!(late_molly.event().await.0, "profile.display_name_changed");
    hub.close();
    assert!(
        tokio::time::timeout(Duration::from_secs(5), late_molly.body.next())
            .await
            .expect("stream ends in time")
            .is_none(),
        "non-admin late stream never replays approvals.changed"
    );
}

/// A demoted admin's open SSE stream closes on session recheck instead of
/// continuing to receive `approvals.changed` under its stale admin subscription.
#[tokio::test]
async fn demoted_admin_stream_closes_on_recheck_without_delivering_approvals_changed() {
    let e2e = E2e::open("events-stream-demoted-admin").await;
    let state = e2e.state();
    let hub = state.events.clone();
    let app = create_app(state);

    let (_, owner_token) = setup_admin(
        app.clone(),
        "demote-owner",
        "demote-owner-password-1",
        "bearer",
    )
    .await;
    let owner_auth = format!("Bearer {}", owner_token.as_str().expect("owner token"));

    let (status, body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/admin/users",
        &[("authorization", owner_auth.as_str())],
        Some(json!({
            "username": "second-admin",
            "password": "second-admin-password-1",
            "role": "admin"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let second_id = body["id"].as_str().expect("second admin id").to_owned();

    let (status, body, _) = login(
        app.clone(),
        "second-admin",
        "second-admin-password-1",
        "bearer",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let second_token = body["token"].as_str().expect("second token").to_owned();

    // Pause virtual time before opening the stream so `recheck_at` uses Tokio's
    // virtual clock and advancing past `SESSION_RECHECK` triggers the recheck.
    tokio::time::pause();
    let mut second = Stream::open(app.clone(), &second_token).await;
    assert_eq!(second.frame().await, "retry: 5000");
    assert_eq!(second.event().await.0, "stream.hello");

    // While still admin, `approvals.changed` is delivered.
    hub.approvals_changed();
    assert_eq!(second.event().await.0, "approvals.changed");

    // Demote the second admin to regular user.
    let (status, body, _) = call(
        app.clone(),
        "PUT",
        &format!("/api/v3/admin/users/{second_id}/role"),
        &[("authorization", owner_auth.as_str())],
        Some(json!({"role": "user"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Advance past SESSION_RECHECK and emit another approvals.changed: the stream
    // must end cleanly (`None`) without ever delivering the admin-only frame.
    tokio::time::advance(
        droppedneedle_auth::session::event_stream::SESSION_RECHECK + Duration::from_secs(1),
    )
    .await;
    hub.approvals_changed();

    let next_chunk = tokio::time::timeout(Duration::from_secs(5), second.body.next())
        .await
        .expect("stream resolves in time");
    assert!(
        next_chunk.is_none(),
        "demoted admin stream must close cleanly without delivering approvals.changed, got: {next_chunk:?}"
    );
}
