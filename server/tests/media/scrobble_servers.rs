//! Admin-listed ListenBrainz-compatible scrobble servers through the whole
//! app: create and normalize, link checks, delivery and retries, Now Playing,
//! isolation from official ListenBrainz and MusicBrainz, and server edits.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::Response,
};
use droppedneedle_compat::subsonic::ids::{IdKind, encode as subsonic_id};
use droppedneedle_kernel::clock::Clock as _;
use droppedneedle_kernel::jobs::queue::{JobKind, JobQueue, JobStatus, State as JobState};
use serde_json::{Value, json};

use crate::common::TestApp;

const JOB_KIND: JobKind = JobKind::new("scrobble.server");

#[derive(Debug, Clone)]
struct ValidateCall {
    path: String,
    token: Option<String>,
}

#[derive(Debug, Clone)]
struct SubmitCall {
    path: String,
    token: String,
    body: Value,
}

#[derive(Clone, Default)]
struct CustomMock {
    validates: Arc<Mutex<Vec<ValidateCall>>>,
    submits: Arc<Mutex<Vec<SubmitCall>>>,
    race_started: Arc<tokio::sync::Notify>,
    race_release: Arc<tokio::sync::Notify>,
    temp_503_calls: Arc<AtomicUsize>,
}

impl CustomMock {
    fn validates(&self) -> Vec<ValidateCall> {
        self.validates.lock().expect("lock").clone()
    }

    fn submits(&self) -> Vec<SubmitCall> {
        self.submits.lock().expect("lock").clone()
    }

    fn submits_for(&self, token: &str) -> Vec<SubmitCall> {
        self.submits()
            .into_iter()
            .filter(|call| call.token == token)
            .collect()
    }

    async fn serve(&self) -> String {
        let router = Router::new().fallback(handle).with_state(self.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("mock binds");
        let origin = format!("http://{}", listener.local_addr().expect("mock addr"));
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        origin
    }
}

fn answer(status: u16, content_type: &str, body: &str) -> Response {
    Response::builder()
        .status(status)
        .header("content-type", content_type)
        .body(Body::from(body.to_owned()))
        .expect("mock response")
}

fn token_of(headers: &HeaderMap) -> Option<String> {
    headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Token "))
        .map(str::to_owned)
}

async fn handle(
    State(mock): State<CustomMock>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path().to_owned();
    if path.ends_with("/1/validate-token") && method == Method::GET {
        let token = token_of(&headers);
        mock.validates.lock().expect("lock").push(ValidateCall {
            path: path.clone(),
            token: token.clone(),
        });
        let token = token.unwrap_or_default();
        if token == "slow-valid" && path.starts_with("/race/") {
            mock.race_started.notify_one();
            mock.race_release.notified().await;
            return answer(
                200,
                "application/json",
                r#"{"valid":true,"user_name":"ada"}"#,
            );
        }
        return match token.as_str() {
            "" => answer(401, "application/json", r#"{"code":401}"#),
            "bad" => answer(200, "application/json", r#"{"valid":false}"#),
            "no-check" => answer(404, "application/json", r#"{"code":404}"#),
            "link-html-403" => answer(403, "text/html; charset=utf-8", "<html>SSO</html>"),
            "link-html-401" => answer(401, "text/html", "<html>SSO</html>"),
            "link-json-401" => answer(401, "application/json", r#"{"code":401}"#),
            _ => answer(
                200,
                "application/json",
                r#"{"valid":true,"user_name":"ada"}"#,
            ),
        };
    }
    if path.ends_with("/1/submit-listens") && method == Method::POST {
        let token = token_of(&headers).unwrap_or_default();
        let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        mock.submits.lock().expect("lock").push(SubmitCall {
            path,
            token: token.clone(),
            body,
        });
        return match token.as_str() {
            "temp-503" => {
                let first = mock.temp_503_calls.fetch_add(1, Ordering::SeqCst) == 0;
                if first {
                    answer(503, "application/json", r#"{"code":503}"#)
                } else {
                    answer(200, "application/json", r#"{"status":"ok"}"#)
                }
            }
            "html-200" => answer(200, "text/html; charset=utf-8", "<html>login</html>"),
            "html-403" => answer(403, "text/html", "<html>forbidden</html>"),
            "json-401" => answer(
                401,
                "application/json",
                r#"{"code":401,"error":"bad token"}"#,
            ),
            _ => answer(200, "application/json", r#"{"status":"ok"}"#),
        };
    }
    answer(404, "application/json", r#"{"code":404}"#)
}

#[derive(Clone, Default)]
struct OfficialMock {
    calls: Arc<AtomicUsize>,
    paths: Arc<Mutex<Vec<String>>>,
}

impl OfficialMock {
    fn count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn paths(&self) -> Vec<String> {
        self.paths.lock().expect("lock").clone()
    }

    async fn serve(&self) -> String {
        let calls = self.calls.clone();
        let paths = self.paths.clone();
        let router = Router::new().fallback(move |uri: Uri| {
            let calls = calls.clone();
            let paths = paths.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                paths.lock().expect("lock").push(uri.path().to_owned());
                StatusCode::INTERNAL_SERVER_ERROR
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("official mock binds");
        let origin = format!(
            "http://{}",
            listener.local_addr().expect("official mock addr")
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        origin
    }
}

fn job_table(
    app: &TestApp,
) -> (
    JobQueue,
    droppedneedle::bootstrap::jobs::scripted::ScriptedJobs,
) {
    let jobs = &app.state().jobs;
    (
        jobs.queue().clone(),
        jobs.scripted().expect("test hooks are on").clone(),
    )
}

async fn wait_job(
    app: &TestApp,
    queue: &JobQueue,
    key: &str,
    what: &str,
    ok: impl Fn(&JobStatus) -> bool,
) -> JobStatus {
    app.until(what, || async {
        queue
            .latest(JOB_KIND, key)
            .await
            .expect("the jobs table reads")
            .filter(|row| ok(row))
    })
    .await
}

fn count(app: &TestApp, sql: &str, params: impl rusqlite::Params) -> i64 {
    app.db()
        .query_row(sql, params, |row| row.get(0))
        .expect("count reads")
}

fn assert_i1(app: &TestApp) {
    let broken = count(
        app,
        "SELECT COUNT(*) FROM media_scrobbler_sends s \
         JOIN media_scrobbler_links l ON l.user_id = s.user_id AND l.scrobbler_id = s.scrobbler_id \
         JOIN media_scrobblers sv ON sv.id = s.scrobbler_id \
         WHERE NOT (l.enabled = 1 AND l.token_sealed IS NOT NULL AND sv.enabled = 1)",
        [],
    );
    assert_eq!(broken, 0, "I1: sends exist only for active links");
}

async fn admin_call(
    app: &TestApp,
    auth: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    app.call(method, uri, &[("authorization", auth)], body)
        .await
}

async fn user_call(
    app: &TestApp,
    auth: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    app.call(method, uri, &[("authorization", auth)], body)
        .await
}

async fn submit_named(
    app: &TestApp,
    auth: &str,
    track: &str,
    timestamp: i64,
) -> std::result::Result<Value, Value> {
    let (status, body) = user_call(
        app,
        auth,
        "POST",
        "/api/v3/scrobble/submit",
        Some(json!({
            "track_name": track,
            "artist_name": "Portishead",
            "album_name": "Dummy",
            "timestamp": timestamp,
            "duration_ms": 240_000,
        })),
    )
    .await;
    if status == StatusCode::OK {
        Ok(body)
    } else {
        Err(body)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scrobble_servers_journey() {
    let official = OfficialMock::default();
    let official_origin = official.serve().await;
    let outbound = droppedneedle::bootstrap::Outbound {
        listenbrainz: format!("{official_origin}/listenbrainz"),
        listenbrainz_labs: format!("{official_origin}/listenbrainz-labs"),
        musicbrainz: format!("{official_origin}/musicbrainz"),
        ..crate::common::closed_outbound()
    };
    let mock = CustomMock::default();
    let mock_origin = mock.serve().await;
    let app = TestApp::start_hooked_configured("scrobble-servers", outbound, |mut config| {
        config.discover_warmer = false;
        config
    })
    .await;
    let admin = app.login_admin().await;
    let ada = app.login_user("ada").await;
    let (queue, kit) = job_table(&app);
    let now_unix = droppedneedle_kernel::clock::SystemClock.now_unix();

    // Create and normalize: the pasted submit address keeps only the base.
    let (status, created) = admin_call(
        &app,
        &admin,
        "POST",
        "/api/v3/admin/scrobble-servers",
        Some(json!({
            "name": "Koito",
            "base_url": format!("{mock_origin}/apis/listenbrainz/1/submit-listens/"),
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let server_id = created["server"]["id"]
        .as_str()
        .expect("server id")
        .to_owned();
    assert_eq!(
        created["server"]["base_url"],
        format!("{mock_origin}/apis/listenbrainz")
    );
    assert_eq!(created["check"], json!("answers"));
    assert_eq!(created["links_reset"], 0);
    assert_eq!(created["server"]["linked_users"], 0);
    let probes: Vec<_> = mock
        .validates()
        .into_iter()
        .filter(|call| call.path.ends_with("/1/validate-token") && call.token.is_none())
        .collect();
    assert_eq!(probes.len(), 1, "one tokenless probe on create");
    let key = format!("{server_id}/{}", ada.user_id);

    // A second server that cannot be reached: the link refuses with 503 and
    // stores nothing.
    let (status, down) = admin_call(
        &app,
        &admin,
        "POST",
        "/api/v3/admin/scrobble-servers",
        Some(json!({
            "name": "Unreachable",
            "base_url": "http://127.0.0.1:9/apis",
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{down}");
    assert_eq!(down["check"], json!("unreachable"));
    let down_id = down["server"]["id"].as_str().expect("down id");
    let (status, refused) = user_call(
        &app,
        &ada.authorization,
        "PUT",
        &format!("/api/v3/me/connections/scrobble-servers/{down_id}"),
        Some(json!({ "user_token": "good" })),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{refused}");
    assert_eq!(refused["error"]["code"], json!("PROVIDER_UNAVAILABLE"));
    assert_eq!(
        refused["error"]["details"]["provider"],
        json!("scrobble_server")
    );
    assert_eq!(
        count(&app, "SELECT COUNT(*) FROM media_scrobbler_links", []),
        0
    );
    let (status, _) = admin_call(
        &app,
        &admin,
        "DELETE",
        &format!("/api/v3/admin/scrobble-servers/{down_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Link checks: explicit invalid, 404 unconfirmed, HTML 401/403 not an
    // API, then a verified link.
    for (token, status, code) in [
        ("bad", StatusCode::BAD_REQUEST, "SCROBBLE_TOKEN_INVALID"),
        (
            "link-json-401",
            StatusCode::BAD_REQUEST,
            "SCROBBLE_TOKEN_INVALID",
        ),
        (
            "link-html-403",
            StatusCode::BAD_REQUEST,
            "SCROBBLE_SERVER_NOT_API",
        ),
        (
            "link-html-401",
            StatusCode::BAD_REQUEST,
            "SCROBBLE_SERVER_NOT_API",
        ),
    ] {
        let (got, body) = user_call(
            &app,
            &ada.authorization,
            "PUT",
            &format!("/api/v3/me/connections/scrobble-servers/{server_id}"),
            Some(json!({ "user_token": token })),
        )
        .await;
        assert_eq!(got, status, "{token}: {body}");
        assert_eq!(body["error"]["code"], json!(code), "{token}: {body}");
        assert_eq!(
            count(&app, "SELECT COUNT(*) FROM media_scrobbler_links", []),
            0
        );
    }

    let (status, unchecked) = user_call(
        &app,
        &ada.authorization,
        "PUT",
        &format!("/api/v3/me/connections/scrobble-servers/{server_id}"),
        Some(json!({ "user_token": "no-check" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{unchecked}");
    assert_eq!(unchecked["token_check"], json!("unchecked"));
    assert_eq!(unchecked["server"]["linked"], true);
    assert_eq!(unchecked["server"]["confirmed"], false);
    assert_eq!(unchecked["server"]["scrobbling"], true);
    let sealed: String = app
        .db()
        .query_row(
            "SELECT token_sealed FROM media_scrobbler_links WHERE user_id = ?1 AND scrobbler_id = ?2",
            [ada.user_id.as_str(), server_id.as_str()],
            |row| row.get(0),
        )
        .expect("sealed token");
    assert!(sealed.starts_with("v3:"), "token is sealed at rest");
    assert!(!sealed.contains("no-check"));
    let (status, roster) = user_call(
        &app,
        &ada.authorization,
        "GET",
        "/api/v3/me/connections/scrobble-servers",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{roster}");
    assert_eq!(roster[0]["confirmed"], false);
    assert!(
        roster[0].get("base_url").is_none(),
        "no address for members"
    );

    let (status, verified) = user_call(
        &app,
        &ada.authorization,
        "PUT",
        &format!("/api/v3/me/connections/scrobble-servers/{server_id}"),
        Some(json!({ "user_token": "good" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{verified}");
    assert_eq!(verified["token_check"], json!("verified"));
    assert_eq!(verified["server"]["confirmed"], true);
    assert_eq!(verified["server"]["problem"], Value::Null);
    assert_i1(&app);

    // A link racing an admin address change is refused and stores nothing.
    let (status, race) = admin_call(
        &app,
        &admin,
        "POST",
        "/api/v3/admin/scrobble-servers",
        Some(json!({
            "name": "Race",
            "base_url": format!("{mock_origin}/race/api"),
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{race}");
    let race_id = race["server"]["id"].as_str().expect("race id").to_owned();
    let link_path = format!("/api/v3/me/connections/scrobble-servers/{race_id}");
    let admin_path = format!("/api/v3/admin/scrobble-servers/{race_id}");
    let race_started = mock.race_started.notified();
    let ((link_status, link_body), change_started) = tokio::join!(
        async {
            user_call(
                &app,
                &ada.authorization,
                "PUT",
                &link_path,
                Some(json!({ "user_token": "slow-valid" })),
            )
            .await
        },
        async {
            race_started.await;
            let (s, b) = admin_call(
                &app,
                &admin,
                "PUT",
                &admin_path,
                Some(json!({
                    "name": "Race",
                    "base_url": format!("{mock_origin}/race2/api"),
                    "enabled": true,
                })),
            )
            .await;
            mock.race_release.notify_one();
            (s, b)
        }
    );
    assert_eq!(link_status, StatusCode::CONFLICT, "{link_body}");
    assert_eq!(link_body["error"]["code"], json!("SCROBBLE_SERVER_CHANGED"));
    assert_eq!(change_started.0, StatusCode::OK, "{:?}", change_started.1);
    assert_eq!(change_started.1["links_reset"], 0);
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM media_scrobbler_links WHERE scrobbler_id = ?1",
            [race_id.as_str()]
        ),
        0
    );
    let (status, _) = admin_call(&app, &admin, "DELETE", &admin_path, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // One web play and one Subsonic play of the same track and time count
    // once and send one listen.
    app.set_compat(true, false).await;
    let (status, secret) = user_call(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/me/app-passwords",
        Some(json!({ "name": "Journey" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{secret}");
    let app_secret = secret["secret"].as_str().expect("app password").to_owned();
    app.seed(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
         VALUES ('artist-1', 'Portishead', 'portishead', 'group', 0, 0); \
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_id, grouping_source, created_at, updated_at) \
         VALUES ('album-1', 'root-1', 'portishead/dummy', 'Dummy', 'dummy', 'artist-1', \
         'manual', 0, 0); \
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
         path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
         artist_name, album_title, album_title_folded, file_format, duration_seconds, \
         ingest_source, imported_at, membership_source, availability) \
         VALUES ('track-1', 'album-1', 'root-1', '/music/roads.flac', 'roads.flac', 'hash-1', \
         1024, 0, 'rev-1', 'Roads', 'roads', 'Portishead', 'Dummy', 'dummy', 'flac', 240.0, \
         'seed', 0, 'manual', 'indexed');",
    )
    .await;
    let played = now_unix - 120;
    let (status, answer) = user_call(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/scrobble/submit",
        Some(json!({
            "track_name": "Roads",
            "artist_name": "Portishead",
            "album_name": "Dummy",
            "timestamp": played,
            "duration_ms": 240_000,
            "source": "local",
            "track_id": "track-1",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["accepted"], true);
    assert_eq!(answer["services"], json!({}), "no official service result");
    let subsonic = format!(
        "/subsonic/rest/scrobble?id={}&submission=true&time={}&u=ada&p={app_secret}&v=1.16.1&c=journey&f=json",
        subsonic_id(IdKind::Track, "track-1"),
        played * 1000
    );
    let (status, body) = app.call("GET", &subsonic, &[], None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["subsonic-response"]["status"], json!("ok"));
    mock_submits(&app, &mock, "good", 1).await;
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM library_play_history WHERE user_id = ?1 AND track_name = 'Roads'",
            [ada.user_id.as_str()]
        ),
        1,
        "web and Subsonic played once"
    );
    assert_eq!(
        mock.submits_for("good").len(),
        1,
        "one play sends one listen"
    );
    let submit = &mock.submits_for("good")[0];
    assert_eq!(submit.body["listen_type"], json!("single"));
    assert_eq!(submit.body["payload"][0]["listened_at"], json!(played));
    assert_eq!(
        submit.body["payload"][0]["track_metadata"]["track_name"],
        json!("Roads")
    );
    wait_job(&app, &queue, &key, "the play lands", |row| {
        row.state == JobState::Done
    })
    .await;
    let (linked, confirmed, last_sent, problem): (
        Option<String>,
        bool,
        Option<i64>,
        Option<String>,
    ) = app
        .db()
        .query_row(
            "SELECT token_sealed, confirmed, last_sent_at, problem FROM media_scrobbler_links \
             WHERE user_id = ?1 AND scrobbler_id = ?2",
            [ada.user_id.as_str(), server_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("link reads");
    assert!(linked.is_some());
    assert!(confirmed);
    assert!(last_sent.is_some());
    assert_eq!(problem, None);
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM media_scrobbler_sends WHERE user_id = ?1 AND scrobbler_id = ?2",
            [ada.user_id.as_str(), server_id.as_str()]
        ),
        0
    );
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM durable_jobs WHERE kind = 'scrobble.lastfm' \
             OR kind = 'scrobble.listenbrainz'",
            []
        ),
        0
    );
    assert_i1(&app);

    // HTML 200 waits, keeps the token and send, and rests the server.
    let (status, body) = user_call(
        &app,
        &ada.authorization,
        "PUT",
        &format!("/api/v3/me/connections/scrobble-servers/{server_id}"),
        Some(json!({ "user_token": "html-200" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let body = submit_named(&app, &ada.authorization, "Wait Page", played + 1)
        .await
        .expect("accepted");
    assert_eq!(body["accepted"], true);
    mock_submits(&app, &mock, "html-200", 1).await;
    let waiting = wait_job(&app, &queue, &key, "HTML 200 waits", |row| {
        row.state == JobState::Queued && row.last_error.as_deref() == Some("SERVICE_UNAVAILABLE")
    })
    .await;
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM media_scrobbler_links WHERE user_id = ?1 AND scrobbler_id = ?2 \
             AND token_sealed IS NOT NULL AND problem = 'page_answer' AND problem_at IS NOT NULL",
            [ada.user_id.as_str(), server_id.as_str()]
        ),
        1
    );
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM media_scrobbler_sends WHERE user_id = ?1 AND scrobbler_id = ?2",
            [ada.user_id.as_str(), server_id.as_str()]
        ),
        1
    );
    let (_, roster) = user_call(
        &app,
        &ada.authorization,
        "GET",
        "/api/v3/me/connections/scrobble-servers",
        None,
    )
    .await;
    assert_eq!(roster[0]["problem"], json!("page_answer"));
    assert_eq!(roster[0]["waiting"], 1);
    assert_eq!(roster[0]["linked"], true);
    // Turning off drops waiting sends and stops the job.
    let (status, off) = user_call(
        &app,
        &ada.authorization,
        "PATCH",
        &format!("/api/v3/me/connections/scrobble-servers/{server_id}"),
        Some(json!({ "scrobbling": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{off}");
    assert_eq!(off["scrobbling"], false);
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM media_scrobbler_sends WHERE user_id = ?1 AND scrobbler_id = ?2",
            [ada.user_id.as_str(), server_id.as_str()]
        ),
        0
    );
    assert_i1(&app);
    kit.clock().set(waiting.not_before_at);
    queue.wake();
    wait_job(&app, &queue, &key, "off job fails", |row| {
        row.state == JobState::Failed && row.last_error.as_deref() == Some("FORWARDING_OFF")
    })
    .await;

    // HTML 403 waits the same way, keeping the token.
    let (status, body) = user_call(
        &app,
        &ada.authorization,
        "PUT",
        &format!("/api/v3/me/connections/scrobble-servers/{server_id}"),
        Some(json!({ "user_token": "html-403" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let body = submit_named(&app, &ada.authorization, "HTML Forbidden", played + 2)
        .await
        .expect("accepted");
    assert_eq!(body["accepted"], true);
    mock_submits(&app, &mock, "html-403", 1).await;
    let waiting = wait_job(&app, &queue, &key, "HTML 403 waits", |row| {
        row.state == JobState::Queued && row.last_error.as_deref() == Some("SERVICE_UNAVAILABLE")
    })
    .await;
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM media_scrobbler_links WHERE user_id = ?1 AND scrobbler_id = ?2 \
             AND token_sealed IS NOT NULL AND problem = 'page_answer'",
            [ada.user_id.as_str(), server_id.as_str()]
        ),
        1
    );
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM media_scrobbler_sends WHERE user_id = ?1 AND scrobbler_id = ?2",
            [ada.user_id.as_str(), server_id.as_str()]
        ),
        1
    );
    let (status, _) = user_call(
        &app,
        &ada.authorization,
        "PATCH",
        &format!("/api/v3/me/connections/scrobble-servers/{server_id}"),
        Some(json!({ "scrobbling": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    kit.clock().set(waiting.not_before_at);
    queue.wake();
    wait_job(&app, &queue, &key, "off job fails", |row| {
        row.state == JobState::Failed && row.last_error.as_deref() == Some("FORWARDING_OFF")
    })
    .await;

    // A 503 rests the server: a second play waits behind it without a dial.
    let (status, body) = user_call(
        &app,
        &ada.authorization,
        "PUT",
        &format!("/api/v3/me/connections/scrobble-servers/{server_id}"),
        Some(json!({ "user_token": "temp-503" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let body = submit_named(&app, &ada.authorization, "Rest One", played + 3)
        .await
        .expect("accepted");
    assert_eq!(body["accepted"], true);
    mock_submits(&app, &mock, "temp-503", 1).await;
    let waiting = wait_job(&app, &queue, &key, "503 rests", |row| {
        row.state == JobState::Queued && row.last_error.as_deref() == Some("SERVICE_UNAVAILABLE")
    })
    .await;
    assert!(waiting.not_before_at >= kit.clock().now_ms() + 55_000);
    let body = submit_named(&app, &ada.authorization, "Rest Two", played + 4)
        .await
        .expect("accepted");
    assert_eq!(body["accepted"], true);
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM media_scrobbler_sends WHERE user_id = ?1 AND scrobbler_id = ?2",
            [ada.user_id.as_str(), server_id.as_str()]
        ),
        2
    );
    assert_eq!(
        mock.submits_for("temp-503").len(),
        1,
        "the second submit stayed behind the rest without another dial"
    );
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM media_scrobbler_links WHERE user_id = ?1 AND scrobbler_id = ?2 \
             AND problem = 'unreachable'",
            [ada.user_id.as_str(), server_id.as_str()]
        ),
        1
    );
    let (status, _) = user_call(
        &app,
        &ada.authorization,
        "PATCH",
        &format!("/api/v3/me/connections/scrobble-servers/{server_id}"),
        Some(json!({ "scrobbling": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    kit.clock().set(waiting.not_before_at);
    queue.wake();
    wait_job(&app, &queue, &key, "off job fails", |row| {
        row.state == JobState::Failed && row.last_error.as_deref() == Some("FORWARDING_OFF")
    })
    .await;

    // A JSON 401 drops the token and every waiting play for that link.
    let (status, body) = user_call(
        &app,
        &ada.authorization,
        "PUT",
        &format!("/api/v3/me/connections/scrobble-servers/{server_id}"),
        Some(json!({ "user_token": "json-401" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let body = submit_named(&app, &ada.authorization, "Token Refused", played + 5)
        .await
        .expect("accepted");
    assert_eq!(body["accepted"], true);
    mock_submits(&app, &mock, "json-401", 1).await;
    wait_job(&app, &queue, &key, "401 fails", |row| {
        row.state == JobState::Failed && row.last_error.as_deref() == Some("CREDENTIAL_REFUSED")
    })
    .await;
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM media_scrobbler_links WHERE user_id = ?1 AND scrobbler_id = ?2 \
             AND token_sealed IS NULL AND confirmed = 0 AND problem = 'token_refused' \
             AND problem_at IS NOT NULL",
            [ada.user_id.as_str(), server_id.as_str()]
        ),
        1
    );
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM media_scrobbler_sends WHERE user_id = ?1 AND scrobbler_id = ?2",
            [ada.user_id.as_str(), server_id.as_str()]
        ),
        0
    );
    assert_i1(&app);

    // Relinking works, queues drain, and Now Playing reaches the server
    // with no ListenBrainz or Last.fm link at all.
    let (status, relinked) = user_call(
        &app,
        &ada.authorization,
        "PUT",
        &format!("/api/v3/me/connections/scrobble-servers/{server_id}"),
        Some(json!({ "user_token": "good" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{relinked}");
    assert_eq!(relinked["server"]["linked"], true);
    assert_eq!(relinked["server"]["confirmed"], true);
    assert_eq!(relinked["server"]["problem"], Value::Null);
    let (status, now_playing) = user_call(
        &app,
        &ada.authorization,
        "POST",
        "/api/v3/scrobble/now-playing",
        Some(json!({
            "track_name": "Roads",
            "artist_name": "Portishead",
            "album_name": "Dummy",
            "duration_ms": 240_000,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{now_playing}");
    assert_eq!(now_playing["accepted"], true);
    assert_eq!(now_playing["services"], json!({}));
    app.until("the playing now report lands", || async {
        mock.submits_for("good")
            .iter()
            .find(|call| call.body["listen_type"] == "playing_now")
            .cloned()
    })
    .await;
    let playing = mock
        .submits_for("good")
        .into_iter()
        .find(|call| call.body["listen_type"] == "playing_now")
        .expect("playing now");
    assert!(playing.body["payload"][0].get("listened_at").is_none());
    assert_eq!(
        playing.body["payload"][0]["track_metadata"]["track_name"],
        json!("Roads")
    );

    // Admin URL change resets tokens and drops waiting sends; the queued
    // job fails without dialling.
    let (status, _) = user_call(
        &app,
        &ada.authorization,
        "PUT",
        &format!("/api/v3/me/connections/scrobble-servers/{server_id}"),
        Some(json!({ "user_token": "html-200" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let body = submit_named(&app, &ada.authorization, "Before Move", played + 6)
        .await
        .expect("accepted");
    assert_eq!(body["accepted"], true);
    let waiting = wait_job(&app, &queue, &key, "HTML waits before move", |row| {
        row.state == JobState::Queued && row.last_error.as_deref() == Some("SERVICE_UNAVAILABLE")
    })
    .await;
    let html_before = mock.submits_for("html-200").len();
    let (status, moved) = admin_call(
        &app,
        &admin,
        "PUT",
        &format!("/api/v3/admin/scrobble-servers/{server_id}"),
        Some(json!({
            "name": "Koito",
            "base_url": format!("{mock_origin}/apis2/listenbrainz"),
            "enabled": true,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{moved}");
    assert_eq!(
        moved["server"]["base_url"],
        format!("{mock_origin}/apis2/listenbrainz")
    );
    assert_eq!(moved["links_reset"], 1);
    assert_eq!(moved["check"], json!("answers"));
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM media_scrobbler_links WHERE user_id = ?1 AND scrobbler_id = ?2 \
             AND token_sealed IS NULL AND confirmed = 0 AND problem = 'address_changed'",
            [ada.user_id.as_str(), server_id.as_str()]
        ),
        1
    );
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM media_scrobbler_sends WHERE user_id = ?1 AND scrobbler_id = ?2",
            [ada.user_id.as_str(), server_id.as_str()]
        ),
        0
    );
    assert_i1(&app);
    kit.clock().set(waiting.not_before_at);
    queue.wake();
    wait_job(&app, &queue, &key, "address-changed job fails", |row| {
        row.state == JobState::Failed && row.last_error.as_deref() == Some("NOT_LINKED")
    })
    .await;
    assert_eq!(mock.submits_for("html-200").len(), html_before);
    let (_, roster) = user_call(
        &app,
        &ada.authorization,
        "GET",
        "/api/v3/me/connections/scrobble-servers",
        None,
    )
    .await;
    assert_eq!(roster[0]["problem"], json!("address_changed"));
    assert_eq!(roster[0]["linked"], false);
    let (status, relinked) = user_call(
        &app,
        &ada.authorization,
        "PUT",
        &format!("/api/v3/me/connections/scrobble-servers/{server_id}"),
        Some(json!({ "user_token": "good" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{relinked}");
    let body = submit_named(&app, &ada.authorization, "After Move", played + 7)
        .await
        .expect("accepted");
    assert_eq!(body["accepted"], true);
    app.until("the moved server receives a listen", || async {
        mock.submits_for("good")
            .iter()
            .find(|call| {
                call.path.contains("/apis2/listenbrainz/")
                    && call.body["payload"][0]["track_metadata"]["track_name"] == "After Move"
            })
            .cloned()
    })
    .await;

    // Delete: links and sends cascade, and a queued job ends SERVER_GONE
    // without dialling.
    let (status, _) = user_call(
        &app,
        &ada.authorization,
        "PUT",
        &format!("/api/v3/me/connections/scrobble-servers/{server_id}"),
        Some(json!({ "user_token": "html-200" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let body = submit_named(&app, &ada.authorization, "Before Delete", played + 8)
        .await
        .expect("accepted");
    assert_eq!(body["accepted"], true);
    let waiting = wait_job(&app, &queue, &key, "HTML waits before delete", |row| {
        row.state == JobState::Queued && row.last_error.as_deref() == Some("SERVICE_UNAVAILABLE")
    })
    .await;
    let html_before = mock.submits_for("html-200").len();
    let (status, _) = admin_call(
        &app,
        &admin,
        "DELETE",
        &format!("/api/v3/admin/scrobble-servers/{server_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM media_scrobbler_links WHERE scrobbler_id = ?1",
            [server_id.as_str()]
        ),
        0
    );
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM media_scrobbler_sends WHERE scrobbler_id = ?1",
            [server_id.as_str()]
        ),
        0
    );
    kit.clock().set(waiting.not_before_at);
    queue.wake();
    wait_job(&app, &queue, &key, "deleted job fails", |row| {
        row.state == JobState::Failed && row.last_error.as_deref() == Some("SERVER_GONE")
    })
    .await;
    assert_eq!(mock.submits_for("html-200").len(), html_before);
    assert_i1(&app);

    // No official ListenBrainz or MusicBrainz call was ever made.
    assert_eq!(
        official.count(),
        0,
        "official services stayed quiet: {:?}",
        official.paths()
    );
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM durable_jobs WHERE kind IN \
             ('scrobble.lastfm', 'scrobble.listenbrainz')",
            []
        ),
        0
    );
    app.stop().await;
}

async fn mock_submits(app: &TestApp, mock: &CustomMock, token: &str, want: usize) {
    app.until(&format!("{want} submit(s) for {token}"), || async {
        (mock.submits_for(token).len() >= want).then(|| mock.submits_for(token))
    })
    .await;
}
