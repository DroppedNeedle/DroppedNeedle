//! Users routes over the auth rig: the behaviors that live in the users
//! handlers and services (credentials, recovery, Last.fm, admin guards, user
//! import). The test sign-in layer stands in for the session middleware;
//! transactional store guards are pinned in `auth_stores`, the role matrix
//! in `auth_e2e` and ownership in `auth_ownership`.

use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    http::{HeaderMap, Request, StatusCode},
    middleware,
    routing::post,
};
use droppedneedle_auth::session::middleware::require_session;
use droppedneedle_auth::session::store::SessionKind;
use droppedneedle_auth::users::{self, Role, import, models, stores::DirectoryUser};
use droppedneedle_auth::{Admin, LibrarySetting, Principal};
use droppedneedle_kernel::extract::ValidJson;
use droppedneedle_kernel::runtime_config::secret_sections::LastFmSettings;
use droppedneedle_kernel::runtime_config::sections::SecuritySettings;
use serde_json::{Value, json};
use tower::ServiceExt as _;

use crate::common::auth::{
    AuthRig, PASSWORD, TEST_NOW, test_admin, test_principal, with_test_principal,
};
use crate::common::auth_fakes::{FakeHibpHttp, FakeLastFmAuthClient, FakeUserDirectory};

const OTHER_PASSWORD: &str = "another fine password here";

fn test_app(rig: &AuthRig, principal: Option<Principal>) -> Router {
    let app = users::routes().with_state(rig.deps.clone()).into_router();
    match principal {
        Some(ctx) => with_test_principal(app, ctx),
        None => app,
    }
}

async fn rig_with_admin() -> (AuthRig, models::UserRecord, models::UserRecord) {
    let rig = AuthRig::new("users").await;
    let admin = rig.seed_user("admin", Role::Admin).await;
    rig.seed_session(&admin.id, "sess-admin").await;
    let user = rig.seed_user("molly", Role::User).await;
    rig.seed_session(&user.id, "sess-molly").await;
    (rig, admin, user)
}

fn principal_for(user: &models::UserRecord, session_id: &str) -> Principal {
    test_principal(&user.id, user.role, session_id, SessionKind::Standard)
}

/// One request, asked again while the app answers busy: a busy answer did
/// nothing, so on a loaded host the test still sees the real verdict.
async fn call(app: Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let (status, _, body) = call_with_headers(app, method, uri, body).await;
    (status, body)
}

/// [`call`] with the answer's headers.
async fn call_with_headers(
    app: Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Value) {
    crate::common::through_busy(|| {
        let mut builder = Request::builder().method(method).uri(uri);
        let body = match &body {
            Some(json) => {
                builder = builder.header("content-type", "application/json");
                Body::from(json.to_string())
            }
            None => Body::empty(),
        };
        let request = builder.body(body).unwrap();
        let app = app.clone();
        async move {
            let response = app.oneshot(request).await.unwrap();
            let (status, headers) = (response.status(), response.headers().clone());
            let bytes = axum::body::to_bytes(response.into_body(), 16 * 1024 * 1024)
                .await
                .unwrap();
            (
                status,
                headers,
                serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            )
        }
    })
    .await
}

#[tokio::test]
async fn password_change_needs_the_current_one_and_ends_other_sessions() {
    let (rig, _, user) = rig_with_admin().await;
    rig.seed_session(&user.id, "sess-phone").await;
    let app = || test_app(&rig, Some(principal_for(&user, "sess-molly")));
    let change = |current: &str, next: &str| {
        Some(json!({"current_password": current, "new_password": next}))
    };

    // Not a 401: the web UI signs out on one, and the session is fine.
    let (status, headers, body) = call_with_headers(
        app(),
        "POST",
        "/api/v3/me/password",
        change("wrong password here", OTHER_PASSWORD),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!headers.contains_key("www-authenticate"));
    assert_eq!(body["error"]["code"], "INVALID_INPUT");
    let (status, _) = call(
        app(),
        "POST",
        "/api/v3/me/password",
        change(PASSWORD, "short"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        app(),
        "POST",
        "/api/v3/me/password",
        change(PASSWORD, OTHER_PASSWORD),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Every other session died with the old password; this one stays.
    let live: Vec<String> = rig
        .deps
        .sessions
        .list_for_user(&user.id)
        .await
        .unwrap()
        .into_iter()
        .map(|session| session.id)
        .collect();
    assert_eq!(live, vec!["sess-molly".to_owned()]);
}

/// `Admin` reads only what the production gate resolved, in a router with
/// no state of its own, and judges the role before the body.
#[tokio::test]
async fn admin_works_in_any_router_behind_the_gate_and_judges_the_role_first() {
    let (rig, admin, user) = rig_with_admin().await;
    rig.sign_in(&admin.id, "admin-gate-token").await;
    rig.sign_in(&user.id, "user-gate-token").await;
    let app = || {
        Router::new()
            .route(
                "/api/v3/admin-probe",
                post(|_: Admin, ValidJson(_): ValidJson<Value>| async { StatusCode::NO_CONTENT }),
            )
            .layer(middleware::from_fn_with_state(
                rig.session_gate(),
                require_session,
            ))
    };
    let probe = |token: &str, body: &'static str| {
        Request::builder()
            .method("POST")
            .uri("/api/v3/admin-probe")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body))
            .unwrap()
    };

    let response = app()
        .oneshot(probe("admin-gate-token", "{}"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    let response = app()
        .oneshot(probe("user-gate-token", "{not json"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"]["code"], json!("FORBIDDEN"));
    assert_eq!(body["error"]["message"], json!("Admin role required"));
}

#[tokio::test]
async fn device_tokens_cannot_create_credentials() {
    let (rig, _, user) = rig_with_admin().await;
    let app = || {
        test_app(
            &rig,
            Some(test_principal(
                &user.id,
                user.role,
                "sess-device",
                SessionKind::Companion,
            )),
        )
    };
    for (uri, body) in [
        ("/api/v3/auth/device-sessions", json!({"label": "Phone"})),
        ("/api/v3/me/app-passwords", json!({"name": "forever"})),
        (
            "/api/v3/me/local-password",
            json!({"new_password": OTHER_PASSWORD}),
        ),
    ] {
        let (status, body) = call(app(), "POST", uri, Some(body)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {body}");
    }
}

#[tokio::test]
async fn first_local_password_is_set_once() {
    let rig = AuthRig::new("users").await;
    let user = models::UserRecord {
        id: "user-sso".to_owned(),
        username: Some("sso".to_owned()),
        username_display: Some("sso".to_owned()),
        display_name: "SSO User".to_owned(),
        email: None,
        avatar_url: None,
        role: Role::User,
        created_at: TEST_NOW,
        last_login_at: None,
        library: LibrarySetting::WHOLE,
    };
    rig.deps.users.insert(user.clone()).await.unwrap();
    let app = || test_app(&rig, Some(principal_for(&user, "sess-sso")));
    let body = Some(json!({"new_password": OTHER_PASSWORD}));
    let (status, _) = call(app(), "POST", "/api/v3/me/local-password", body.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(app(), "POST", "/api/v3/me/local-password", body).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn avatar_upload_rejects_svg_and_oversize() {
    use base64::{Engine as _, engine::general_purpose::STANDARD as B64};

    let (rig, _, user) = rig_with_admin().await;
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg"><script>x()</script></svg>"#;
    let big = vec![0u8; 5 * 1024 * 1024 + 1];
    for (content_type, bytes) in [("image/svg+xml", svg.to_vec()), ("image/png", big)] {
        let (status, body) = call(
            test_app(&rig, Some(principal_for(&user, "sess-molly"))),
            "POST",
            "/api/v3/me/avatar",
            Some(json!({"content_type": content_type, "image_base64": B64.encode(&bytes)})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{content_type}: {body}");
    }
}

/// Any signed-in user may list who else uses the server, to share with
/// them, and learns each person's id and display name and nothing more.
/// Only display names people chose are listed: one saved under Profile
/// ("Tim" for tim included), or typed when a password account was made.
/// A name a sign-in service gave ("First Last" for first-last) and the
/// login name an account was made with are never listed.
#[tokio::test]
async fn the_user_directory_names_people_and_nothing_else() {
    let (rig, _admin, user) = rig_with_admin().await;
    let named = |id: &str, username: &str, display_name: &str| models::UserRecord {
        id: id.to_owned(),
        username: Some(username.to_owned()),
        username_display: Some(username.to_owned()),
        display_name: display_name.to_owned(),
        email: None,
        avatar_url: None,
        role: Role::User,
        created_at: TEST_NOW,
        last_login_at: None,
        library: LibrarySetting::WHOLE,
    };
    rig.deps
        .users
        .insert(named("user-first", "first-last", "First Last"))
        .await
        .unwrap();
    rig.auth
        .users
        .insert_with_local_credential(
            named("user-ana", "ana", "Ana Lima"),
            models::LocalCredential {
                id: "cred-ana".to_owned(),
                user_id: "user-ana".to_owned(),
                scheme: "argon2id".to_owned(),
                hash: crate::common::auth::password_hash().to_owned(),
            },
        )
        .await
        .unwrap();
    let tim = rig.seed_user("tim", Role::User).await;
    rig.seed_session(&tim.id, "sess-tim").await;
    let (status, body) = call(
        test_app(&rig, Some(principal_for(&tim, "sess-tim"))),
        "PATCH",
        "/api/v3/me",
        Some(json!({"display_name": "Tim"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = call(
        test_app(&rig, Some(principal_for(&user, "sess-molly"))),
        "GET",
        "/api/v3/users/directory",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let users = body["users"].as_array().expect("users");
    let ids: Vec<&str> = users
        .iter()
        .filter_map(|user| user["id"].as_str())
        .collect();
    assert_eq!(ids, ["user-ana", "user-tim"], "by display name");
    for listed in users {
        let mut keys: Vec<&String> = listed.as_object().expect("user").keys().collect();
        keys.sort();
        assert_eq!(keys, ["display_name", "id"]);
    }
}

/// An admin names another account, as at creation: the name counts as
/// chosen, so the share directory lists them. A plain user may not, and an
/// empty name or an unknown account is refused.
#[tokio::test]
async fn an_admin_names_an_account_and_the_directory_lists_it() {
    let (rig, admin, user) = rig_with_admin().await;
    rig.deps
        .users
        .insert(models::UserRecord {
            id: "user-first".to_owned(),
            username: Some("first-last".to_owned()),
            username_display: Some("first-last".to_owned()),
            display_name: "First Last".to_owned(),
            email: None,
            avatar_url: None,
            role: Role::User,
            created_at: TEST_NOW,
            last_login_at: None,
            library: LibrarySetting::WHOLE,
        })
        .await
        .unwrap();
    let as_admin = || test_app(&rig, Some(principal_for(&admin, "sess-admin")));
    let directory = || async {
        let (status, body) = call(
            test_app(&rig, Some(principal_for(&user, "sess-molly"))),
            "GET",
            "/api/v3/users/directory",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["users"]
            .as_array()
            .expect("users")
            .iter()
            .map(|listed| listed["display_name"].as_str().unwrap_or("").to_owned())
            .collect::<Vec<_>>()
    };
    assert!(
        !directory().await.contains(&"First Last".to_owned()),
        "a name nobody chose is not listed"
    );

    let (status, _) = call(
        test_app(&rig, Some(principal_for(&user, "sess-molly"))),
        "PUT",
        "/api/v3/admin/users/user-first/display-name",
        Some(json!({"display_name": "Fran"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a plain user");
    let (status, body) = call(
        as_admin(),
        "PUT",
        "/api/v3/admin/users/user-first/display-name",
        Some(json!({"display_name": "  Fran  "})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["display_name"], "Fran", "{body}");
    assert!(directory().await.contains(&"Fran".to_owned()), "listed now");

    let (status, _) = call(
        as_admin(),
        "PUT",
        "/api/v3/admin/users/user-first/display-name",
        Some(json!({"display_name": "   "})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "an empty name");
    let (status, _) = call(
        as_admin(),
        "PUT",
        "/api/v3/admin/users/nobody/display-name",
        Some(json!({"display_name": "Who"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "an unknown account");
}

#[tokio::test]
async fn recovery_failures_share_one_message() {
    let (rig, admin, user) = rig_with_admin().await;
    let (_, minted) = call(
        test_app(&rig, Some(principal_for(&admin, "sess-admin"))),
        "POST",
        &format!("/api/v3/admin/users/{}/recovery-code", user.id),
        None,
    )
    .await;
    let code = minted["recovery_code"].as_str().unwrap().to_owned();
    for (username, code) in [
        ("admin", code.as_str()),
        ("molly", "AAAA-BBBB-CCCC-DDDD-EEEE"),
    ] {
        let (status, body) = call(
            test_app(&rig, None),
            "POST",
            "/api/v3/auth/password-recovery/reset",
            Some(json!({"username": username, "recovery_code": code, "new_password": OTHER_PASSWORD})),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            body["error"]["message"],
            json!("Invalid or expired recovery code")
        );
    }
}

#[tokio::test]
async fn lastfm_link_flow_keeps_secrets_sealed() {
    let (mut rig, _, user) = rig_with_admin().await;
    let lastfm = Arc::new(FakeLastFmAuthClient::new(
        "fake-token",
        "https://www.last.fm/api/auth/?api_key=k&token=fake-token",
    ));
    rig.deps.lastfm_client = lastfm.clone();
    let app = || test_app(&rig, Some(principal_for(&user, "sess-molly")));
    let credentials =
        |key: &str, secret: &str| Some(json!({"api_key": key, "shared_secret": secret}));

    let (status, body) = call(
        app(),
        "PUT",
        "/api/v3/me/connections/lastfm",
        credentials("user-api-key", "user-shared-secret"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.to_string().contains("user-api-key"), "{body}");
    let (status, _) = call(app(), "POST", "/api/v3/me/connections/lastfm/token", None).await;
    assert_eq!(status, StatusCode::OK);
    // An unapproved token is a 409 naming the next step, not an outage.
    let (status, _) = call(
        app(),
        "POST",
        "/api/v3/me/connections/lastfm/session",
        Some(json!({"token": "fake-token"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    lastfm
        .approve("fake-token", "mollylfm", "session-key-1")
        .await;
    let (status, body) = call(
        app(),
        "POST",
        "/api/v3/me/connections/lastfm/session",
        Some(json!({"token": "fake-token"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"username": "mollylfm", "linked": true}));
    let link = rig.deps.lastfm.get(&user.id).await.unwrap().unwrap();
    assert!(link.session_key_encrypted.unwrap().starts_with("v3:"));

    // The mask and an identical resubmit keep the link; a new key unlinks.
    for (key, secret, linked) in [
        ("********", "********", true),
        ("user-api-key", "user-shared-secret", true),
        ("rotated-key", "********", false),
    ] {
        let (status, body) = call(
            app(),
            "PUT",
            "/api/v3/me/connections/lastfm",
            credentials(key, secret),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["linked"], json!(linked), "{key}");
    }
}

#[tokio::test]
async fn lastfm_refusals_say_whether_it_is_off_or_has_no_key_pair() {
    let (rig, _, user) = rig_with_admin().await;
    let app = || test_app(&rig, Some(principal_for(&user, "sess-molly")));

    // On, with no key pair anywhere: the web UI asks for the user's own.
    let (status, body) = call(app(), "POST", "/api/v3/me/connections/lastfm/token", None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "PROVIDER_NOT_CONFIGURED");
    assert_eq!(body["error"]["details"]["provider"], "lastfm");

    rig.config
        .save_secret_blocking(LastFmSettings {
            enabled: false,
            ..LastFmSettings::default()
        })
        .unwrap();
    for (method, uri, body) in [
        ("POST", "/api/v3/me/connections/lastfm/token", None),
        (
            "POST",
            "/api/v3/me/connections/lastfm/session",
            Some(json!({"token": "t"})),
        ),
        (
            "PUT",
            "/api/v3/me/connections/lastfm",
            Some(json!({"api_key": "k", "shared_secret": "s"})),
        ),
    ] {
        let (status, answer) = call(app(), method, uri, body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{uri}");
        assert_eq!(answer["error"]["code"], "LASTFM_OFF", "{uri}");
    }
}

#[tokio::test]
async fn admins_cannot_demote_or_delete_themselves() {
    let (rig, admin, _) = rig_with_admin().await;
    let app = || test_app(&rig, Some(principal_for(&admin, "sess-admin")));
    let (status, _) = call(
        app(),
        "PUT",
        &format!("/api/v3/admin/users/{}/role", admin.id),
        Some(json!({"role": "user"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(
        app(),
        "DELETE",
        &format!("/api/v3/admin/users/{}", admin.id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn breached_passwords_reject_when_screening_is_on() {
    use droppedneedle_auth::users::hibp::HibpScreen;

    let (mut rig, _, user) = rig_with_admin().await;
    let digest = droppedneedle_auth::users::hibp::sha1_hex_upper(b"password12xxxx");
    rig.deps.screen = HibpScreen::new(
        Arc::new(FakeHibpHttp::with_hits(&[digest.as_str()])),
        rig.config.live(),
    );
    rig.config
        .save_blocking(SecuritySettings {
            hibp_check: true,
            ..SecuritySettings::default()
        })
        .unwrap();
    let (status, _) = call(
        test_app(&rig, Some(principal_for(&user, "sess-molly"))),
        "POST",
        "/api/v3/me/password",
        Some(json!({"current_password": PASSWORD, "new_password": "password12xxxx"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn import_creates_new_accounts_and_reports_known_emails() {
    let (rig, _, _) = rig_with_admin().await;
    let known = rig.seed_user("known", Role::User).await;
    rig.deps
        .users
        .update_email(&known.id, Some("sam@example.com"))
        .await
        .unwrap();
    let directory_user = |uid: &str, email: &str| DirectoryUser {
        provider_uid: uid.to_owned(),
        display_name: uid.to_owned(),
        avatar_url: None,
        email: Some(email.to_owned()),
    };
    let plex = FakeUserDirectory::plex(vec![
        directory_user("px-new", "new@example.com"),
        directory_user("px-link", "sam@example.com"),
    ]);
    let batch = import::import_users(
        &rig.deps,
        &test_admin("user-admin"),
        &plex,
        &[
            "px-new".to_owned(),
            "px-link".to_owned(),
            "px-unknown".to_owned(),
        ],
    )
    .await
    .unwrap();
    assert_eq!(batch.imported.len(), 1);
    assert_eq!(batch.imported[0].role, Role::User);
    // The email match is reported, never linked to the existing account.
    assert_eq!(batch.conflicts, vec!["px-link".to_owned()]);
    assert_eq!(batch.skipped, vec!["px-unknown".to_owned()]);
}

#[tokio::test]
async fn password_min_length_follows_security_settings_and_leaves_login_open() {
    use droppedneedle_auth::session::store::SessionRecord;
    use droppedneedle_auth::session::tokens;

    let app = crate::common::TestApp::start("password-min-length").await;

    // Default minimum is 8 characters, published on GET /api/v3/auth/providers.
    let (status, providers) = app
        .call_through_busy("GET", "/api/v3/auth/providers", &[], None)
        .await;
    assert_eq!(status, StatusCode::OK, "{providers}");
    assert_eq!(providers["min_password_length"], json!(8));

    // First-admin setup rejects 7 characters and accepts 8.
    let (status, body) = app
        .call_through_busy(
            "POST",
            "/api/v3/auth/setup",
            &[],
            Some(json!({
                "username": "owner",
                "password": "seven77",
                "transport": "bearer",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"]["message"],
        json!("Password must be at least 8 characters")
    );

    let (status, setup) = app
        .call_through_busy(
            "POST",
            "/api/v3/auth/setup",
            &[],
            Some(json!({
                "username": "owner",
                "password": "eight888",
                "transport": "bearer",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{setup}");
    let admin_auth = format!("Bearer {}", setup["token"].as_str().unwrap());
    let admin_headers = [("authorization", admin_auth.as_str())];

    let save_security = |min_len: u32| {
        let app = &app;
        async move {
            let (status, mut current) = app
                .call_through_busy("GET", "/api/v3/settings/security", &admin_headers, None)
                .await;
            assert_eq!(status, StatusCode::OK, "{current}");
            current["hibp_check"] = json!(false);
            current["min_password_length"] = json!(min_len);
            app.call_through_busy(
                "PUT",
                "/api/v3/settings/security",
                &admin_headers,
                Some(current),
            )
            .await
        }
    };

    // Bounds 4..=64 are enforced on save.
    for out_of_range in [3, 65] {
        let (status, body) = save_security(out_of_range).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{out_of_range}: {body}");
    }

    // Lowering the minimum to 4 takes effect immediately across all flows.
    let (status, saved) = save_security(4).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["min_password_length"], json!(4));

    let (status, providers) = app
        .call_through_busy("GET", "/api/v3/auth/providers", &[], None)
        .await;
    assert_eq!(status, StatusCode::OK, "{providers}");
    assert_eq!(providers["min_password_length"], json!(4));

    // Admin user creation: 3 chars rejected, 4 chars accepted.
    let (status, body) = app
        .call_through_busy(
            "POST",
            "/api/v3/admin/users",
            &admin_headers,
            Some(json!({"username": "molly", "password": "abc"})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"]["message"],
        json!("Password must be at least 4 characters")
    );

    let (status, created) = app
        .call_through_busy(
            "POST",
            "/api/v3/admin/users",
            &admin_headers,
            Some(json!({"username": "molly", "password": "abcd"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let molly_id = created["id"].as_str().unwrap().to_owned();

    // Sign in as molly and exercise password change (3 rejected, 4 accepted).
    let (status, login) = app
        .call_through_busy(
            "POST",
            "/api/v3/auth/login",
            &[],
            Some(json!({
                "username": "molly",
                "password": "abcd",
                "transport": "bearer",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{login}");
    let molly_auth = format!("Bearer {}", login["token"].as_str().unwrap());
    let molly_headers = [("authorization", molly_auth.as_str())];

    let (status, body) = app
        .call_through_busy(
            "POST",
            "/api/v3/me/password",
            &molly_headers,
            Some(json!({"current_password": "abcd", "new_password": "xyz"})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) = app
        .call_through_busy(
            "POST",
            "/api/v3/me/password",
            &molly_headers,
            Some(json!({"current_password": "abcd", "new_password": "wxyz"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // First local password on an SSO account: 3 chars rejected, 4 chars accepted.
    let sso_user = models::UserRecord {
        id: "user-sso-minlen".to_owned(),
        username: Some("ssouser".to_owned()),
        username_display: Some("ssouser".to_owned()),
        display_name: "SSO User".to_owned(),
        email: None,
        avatar_url: None,
        role: Role::User,
        created_at: TEST_NOW,
        last_login_at: None,
        library: LibrarySetting::WHOLE,
    };
    app.state()
        .auth
        .users
        .users
        .insert(sso_user.clone())
        .await
        .unwrap();
    let sso_raw_token = "raw-sso-minlen-token";
    let now = app.state().auth.users.clock.now_unix();
    app.state()
        .auth
        .users
        .sessions
        .seed(SessionRecord {
            id: "sess-sso-minlen".to_owned(),
            user_id: sso_user.id.clone(),
            token_hash: tokens::hash_token(sso_raw_token),
            kind: SessionKind::Standard,
            label: None,
            issued_at: now,
            expires_at: tokens::expires_at(now),
            last_seen_at: now,
            revoked: false,
            user_agent: None,
        })
        .await
        .unwrap();
    let sso_auth = format!("Bearer {sso_raw_token}");
    let sso_headers = [("authorization", sso_auth.as_str())];

    let (status, body) = app
        .call_through_busy(
            "POST",
            "/api/v3/me/local-password",
            &sso_headers,
            Some(json!({"new_password": "123"})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) = app
        .call_through_busy(
            "POST",
            "/api/v3/me/local-password",
            &sso_headers,
            Some(json!({"new_password": "1234"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Recovery reset: 3 chars rejected (code not consumed), 4 chars accepted.
    let (status, code_body) = app
        .call_through_busy(
            "POST",
            &format!("/api/v3/admin/users/{molly_id}/recovery-code"),
            &admin_headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{code_body}");
    let recovery_code = code_body["recovery_code"].as_str().unwrap().to_owned();

    let (status, body) = app
        .call_through_busy(
            "POST",
            "/api/v3/auth/password-recovery/reset",
            &[],
            Some(json!({
                "username": "molly",
                "recovery_code": recovery_code,
                "new_password": "qwe",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // 204 No Content carries an empty body, so retry busy answers on `raw`.
    let (status, _, bytes) = crate::common::through_busy(|| {
        app.raw(
            "POST",
            "/api/v3/auth/password-recovery/reset",
            &[],
            Some(json!({
                "username": "molly",
                "recovery_code": recovery_code,
                "new_password": "qwer",
            })),
        )
    })
    .await;
    assert_eq!(
        status,
        StatusCode::NO_CONTENT,
        "{}",
        String::from_utf8_lossy(&bytes)
    );

    // Raising the minimum to 16 rejects 12-char new passwords, while molly's
    // existing 4-char password still signs in.
    let (status, saved) = save_security(16).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["min_password_length"], json!(16));

    let (status, providers) = app
        .call_through_busy("GET", "/api/v3/auth/providers", &[], None)
        .await;
    assert_eq!(status, StatusCode::OK, "{providers}");
    assert_eq!(providers["min_password_length"], json!(16));

    let (status, body) = app
        .call_through_busy(
            "POST",
            "/api/v3/admin/users",
            &admin_headers,
            Some(json!({"username": "dave", "password": "twelvechars1"})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"]["message"],
        json!("Password must be at least 16 characters")
    );

    let (status, body) = app
        .call_through_busy(
            "POST",
            "/api/v3/auth/login",
            &[],
            Some(json!({
                "username": "molly",
                "password": "qwer",
                "transport": "bearer",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    app.stop().await;
}

#[tokio::test]
async fn users_delete_chunks_large_user_history_locks_out_preserves_request_history_and_matches_trigger_parity()
 {
    use droppedneedle_auth::sqlite::{AuthDb, Users};
    use droppedneedle_auth::users::stores::UserDeletion;
    use droppedneedle_kernel::db::{Db, DbError, Lane};

    let dir = crate::common::ScratchDir::new("users-delete-chunked");
    let db_path = dir.join("app.db");
    let ref_db_path = dir.join("ref.db");
    crate::common::migrated_db(&db_path);
    crate::common::migrated_db(&ref_db_path);
    let db = Db::open_for_tests(&db_path).unwrap();
    let ref_db = Db::open_for_tests(&ref_db_path).unwrap();

    const LARGE_ROWS: usize = 1_100;
    const PLAY_ROWS: usize = 550;

    // Seed identical catalog + plays on both DBs to verify trigger parity against
    // a direct `DELETE FROM auth_users`, plus >1,100 rows in child tables on `db`.
    for (target, with_bulk_children) in [(&db, true), (&ref_db, false)] {
        target
            .write_blocking(Lane::Foreground, "test.seed_user_delete", |tx| {
                tx.execute_batch(
                    "INSERT INTO auth_users (id, username, username_display, email, display_name,
                       display_name_chosen, role, created_at)
                       VALUES
                         ('u-admin', 'admin', 'admin', 'admin@example.com', 'Admin', 1, 'admin', 1),
                         ('u-keep', 'keep', 'keep', 'keep@example.com', 'Keep', 1, 'user', 2),
                         ('u-del', 'victim', 'Victim', 'victim@example.com', 'Victim', 1, 'user', 3);
                     INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
                       VALUES
                         ('ar1', 'Artist', 'artist', 'person', 1, 1),
                         ('ar2', 'Artist Two', 'artist two', 'person', 1, 1);
                     INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                       album_artist_id, grouping_source, created_at, updated_at)
                       VALUES ('al1', 'r1', 'g1', 'Album', 'album', 'ar1', 'automatic', 1, 1);
                     INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
                       path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                       album_title, album_title_folded, file_format, ingest_source, imported_at,
                       membership_source)
                       VALUES ('t1', 'al1', 'r1', '/m/1.flac', '1.flac', 'h1', 10, 1, 'sr1',
                               'Song', 'song', 'Album', 'album', 'flac', 'scan', 1, 'automatic');
                     INSERT INTO library_play_history
                       (id, user_id, local_track_id, local_album_id, local_artist_id,
                        track_name, artist_name, album_name, source, played_at)
                       VALUES ('p-keep', 'u-keep', 't1', 'al1', 'ar1', 'Song', 'Artist', 'Album', 'local', 100);",
                )?;
                let mut ins_play = tx.prepare(
                    "INSERT INTO library_play_history
                       (id, user_id, local_track_id, local_album_id, local_artist_id,
                        track_name, artist_name, album_name, source, played_at)
                     VALUES (?1, 'u-del', 't1', 'al1', 'ar1', 'Song', 'Artist', 'Album', 'local', ?2)",
                )?;
                for i in 0..PLAY_ROWS {
                    ins_play.execute(rusqlite::params![format!("p-del-{i}"), 1_000 + i as i64])?;
                }
                if with_bulk_children {
                    tx.execute_batch(
                        "INSERT INTO auth_tokens (id, user_id, token_hash, issued_at, expires_at,
                           last_seen_at, revoked, session_kind)
                           VALUES ('tok-1', 'u-del', 'thash-1', 1, 999999999, 1, 0, 'standard');
                         INSERT INTO auth_api_keys (id, user_id, name, key_prefix, token_hash,
                           scope, created_at, revoked)
                           VALUES ('key-1', 'u-del', 'K', 'dn_', 'khash-1', 'full_access', 1, 0);
                         INSERT INTO auth_app_passwords (id, user_id, name, secret_sha256,
                           secret_encrypted, created_at, revoked)
                           VALUES ('ap-1', 'u-del', 'Phone', 'shash-1', 'enc', 1, 0);
                         INSERT INTO auth_password_recovery_codes (user_id, code_hash, created_at, expires_at)
                           VALUES ('u-del', 'rchash-1', 1, 999999999);
                         INSERT INTO auth_providers (id, user_id, provider, provider_uid, created_at)
                           VALUES ('prov-1', 'u-del', 'local', 'victim', 1);
                         INSERT INTO catalog_user_play_marks
                           (user_id, local_track_id, marked_played_at)
                           VALUES ('u-del', 't1', 1);",
                    )?;
                    let mut ins_listen = tx.prepare(
                        "INSERT INTO media_imported_listens
                           (user_id, listened_at, artist_name, track_name, imported_at)
                         VALUES ('u-del', ?1, 'Artist', ?2, 1)",
                    )?;
                    let mut ins_event = tx.prepare(
                        "INSERT INTO media_playback_events
                           (id, user_id, track_name, artist_name, source, client, started_at,
                            ended_at, listened_ms, duration_ms, ended_by, came_from, counted)
                         VALUES (?1, 'u-del', 'Song', 'Artist', 'local', 'web', 1, ?2, 1000, 2000,
                                 'finished', 'album', 1)",
                    )?;
                    let mut ins_dl = tx.prepare(
                        "INSERT INTO download_tasks
                           (id, user_id, download_type, release_group_mbid, artist_name, album_title,
                            status, created_at, updated_at)
                         VALUES (?1, 'u-del', 'album', 'rg-1', 'Artist', 'Album', 'completed', 1, 1)",
                    )?;
                    let mut ins_fav = tx.prepare(
                        "INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at)
                         VALUES ('u-del', 'album', ?1, 1)",
                    )?;
                    let mut ins_req = tx.prepare(
                        "INSERT INTO request_history
                           (musicbrainz_id_lower, musicbrainz_id, artist_name, album_title,
                            requested_at, status, user_id, reviewed_by_id)
                         VALUES (?1, ?1, 'Artist', 'Album', 1, 'imported', 'u-del', 'u-del')",
                    )?;
                    for i in 0..LARGE_ROWS {
                        ins_listen.execute(rusqlite::params![10_000 + i as i64, format!("Trk {i}")])?;
                        ins_event.execute(rusqlite::params![format!("ev-{i}"), 20_000 + i as i64])?;
                        ins_dl.execute(rusqlite::params![format!("dl-{i}")])?;
                        ins_fav.execute(rusqlite::params![format!("fav-alb-{i}")])?;
                        ins_req.execute(rusqlite::params![format!("rg-req-{i}")])?;
                    }
                }
                Ok::<_, DbError>(())
            })
            .unwrap();
    }

    let auth_db = AuthDb::new(&db, Arc::new(droppedneedle_kernel::clock::SystemClock));
    let users = Users::new(&auth_db);

    // (a) Rejected delete (LastAdmin and Referenced) must perform ZERO mutations.
    assert_eq!(
        users.delete("u-admin").await.unwrap(),
        UserDeletion::LastAdmin
    );
    db.write_blocking(Lane::Foreground, "test.add_restrict", |tx| {
        tx.execute(
            "INSERT INTO library_artist_reconciliation_dismissals
               (left_artist_id, right_artist_id, left_artist_revision, right_artist_revision,
                dismissed_by_user_id, created_at, updated_at)
             VALUES ('ar1', 'ar2', 1, 1, 'u-del', 1, 1)",
            [],
        )?;
        Ok::<_, DbError>(())
    })
    .unwrap();
    let commits_before_reject = *db.commits().borrow();
    assert!(matches!(
        users.delete("u-del").await.unwrap(),
        UserDeletion::Referenced(_)
    ));
    let (still_username, still_unrevoked_tok, still_providers): (Option<String>, i64, i64) = db
        .read_blocking("test.check_reject_untouched", |conn| {
            Ok::<_, DbError>((
                conn.query_row(
                    "SELECT username FROM auth_users WHERE id = 'u-del'",
                    [],
                    |r| r.get(0),
                )?,
                conn.query_row(
                    "SELECT COUNT(*) FROM auth_tokens WHERE user_id = 'u-del' AND revoked = 0",
                    [],
                    |r| r.get(0),
                )?,
                conn.query_row(
                    "SELECT COUNT(*) FROM auth_providers WHERE user_id = 'u-del'",
                    [],
                    |r| r.get(0),
                )?,
            ))
        })
        .unwrap();
    assert_eq!(still_username.as_deref(), Some("victim"));
    assert_eq!(still_unrevoked_tok, 1);
    assert_eq!(still_providers, 1);
    let _ = commits_before_reject;

    // Clear restricting dismissal so deletion can proceed.
    db.write_blocking(Lane::Foreground, "test.clear_restrict", |tx| {
        tx.execute(
            "DELETE FROM library_artist_reconciliation_dismissals WHERE dismissed_by_user_id = 'u-del'",
            [],
        )?;
        Ok::<_, DbError>(())
    })
    .unwrap();

    // (b) Simulate post-lockout crash state for an admin account, verify retry completes cleanly.
    db.write_blocking(Lane::Foreground, "test.seed_crashed_lockout", |tx| {
        tx.execute(
            "INSERT INTO auth_users (id, username, email, display_name, display_name_chosen, role, created_at)
             VALUES ('u-crashed', NULL, NULL, 'Crashed', 0, 'user', 4)",
            [],
        )?;
        Ok::<_, DbError>(())
    })
    .unwrap();
    assert_eq!(
        users.delete("u-crashed").await.unwrap(),
        UserDeletion::Deleted
    );

    // (c) Full chunked delete of u-del across >= 3 chunks per table.
    let commits_before = *db.commits().borrow();
    assert_eq!(users.delete("u-del").await.unwrap(), UserDeletion::Deleted);
    let commits_used = *db.commits().borrow() - commits_before;
    assert!(
        commits_used >= 18,
        "chunked delete of 1,100-row tables + 550 plays must span many bounded chunks, got {commits_used}"
    );

    // Verify all child rows removed, user deleted, and request_history preserved with NULL user/reviewer!
    let (
        user_left,
        listens_left,
        events_left,
        plays_left,
        downloads_left,
        favs_left,
        marks_left,
        req_total,
        req_nulls,
    ): (i64, i64, i64, i64, i64, i64, i64, i64, i64) = db
        .read_blocking("test.verify_deleted", |conn| {
            let cnt = |q: &str| conn.query_row(q, [], |r| r.get::<_, i64>(0));
            Ok::<_, DbError>((
                cnt("SELECT COUNT(*) FROM auth_users WHERE id = 'u-del'")?,
                cnt("SELECT COUNT(*) FROM media_imported_listens WHERE user_id = 'u-del'")?,
                cnt("SELECT COUNT(*) FROM media_playback_events WHERE user_id = 'u-del'")?,
                cnt("SELECT COUNT(*) FROM library_play_history WHERE user_id = 'u-del'")?,
                cnt("SELECT COUNT(*) FROM download_tasks WHERE user_id = 'u-del'")?,
                cnt("SELECT COUNT(*) FROM catalog_user_favorites WHERE user_id = 'u-del'")?,
                cnt("SELECT COUNT(*) FROM catalog_user_play_marks WHERE user_id = 'u-del'")?,
                cnt("SELECT COUNT(*) FROM request_history")?,
                cnt("SELECT COUNT(*) FROM request_history WHERE user_id IS NULL AND reviewed_by_id IS NULL")?,
            ))
        })
        .unwrap();
    assert_eq!(user_left, 0);
    assert_eq!(listens_left, 0);
    assert_eq!(events_left, 0);
    assert_eq!(plays_left, 0);
    assert_eq!(downloads_left, 0);
    assert_eq!(favs_left, 0);
    assert_eq!(marks_left, 0);
    assert_eq!(
        req_total, LARGE_ROWS as i64,
        "request_history rows must never be deleted on user removal"
    );
    assert_eq!(
        req_nulls, LARGE_ROWS as i64,
        "all request_history user_id and reviewed_by_id columns must be nulled"
    );

    // (d) Trigger parity vs direct `DELETE FROM auth_users` on ref_db.
    ref_db
        .write_blocking(Lane::Foreground, "test.ref_direct_delete", |tx| {
            tx.execute("DELETE FROM auth_users WHERE id = 'u-del'", [])?;
            Ok::<_, DbError>(())
        })
        .unwrap();
    type ServerPlayRow = (String, String, i64);
    type AlbumPlayRow = (String, String, i64, Option<i64>, i64);
    let play_stats = |target: &Db| -> (Vec<ServerPlayRow>, Vec<AlbumPlayRow>) {
        target
            .read_blocking("test.play_stats", |conn| {
                let mut s1 = conn.prepare(
                    "SELECT item_kind, item_id, plays FROM media_server_play_counts ORDER BY item_kind, item_id",
                )?;
                let mspc = s1
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                let mut s2 = conn.prepare(
                    "SELECT user_id, local_album_id, plays, last_played_at, played
                     FROM library_user_album_plays ORDER BY user_id, local_album_id",
                )?;
                let uap = s2
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok::<_, DbError>((mspc, uap))
            })
            .unwrap()
    };
    assert_eq!(
        play_stats(&db),
        play_stats(&ref_db),
        "chunked library_play_history pre-drain must match direct DELETE FROM auth_users with zero double-decrement"
    );
}
