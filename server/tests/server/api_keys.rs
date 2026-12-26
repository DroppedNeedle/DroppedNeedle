//! End-to-end HTTP briefs for admin-managed scoped API keys.

use std::collections::BTreeSet;

use axum::http::{Method, StatusCode};
use droppedneedle::docs::ApiDoc;
use droppedneedle_auth::session::scope::{
    GLOBAL_DENY_EXACT, READ_ONLY_DENY_EXACT, STATS_HEALTH_ALLOWLIST, check as check_scope,
};
use droppedneedle_auth::users::models::ApiKeyScope;
use serde_json::{Value, json};
use utoipa::OpenApi as _;

use crate::auth_e2e::{E2e, call, call_once, login, setup_admin};

const ADMIN_PASS: &str = "Correct-Horse-Battery-Staple-1!";
const USER_PASS: &str = "Another-Strong-Password-2!";

fn bearer_header(token: &str) -> String {
    format!("Bearer {token}")
}

async fn create_key(
    app: axum::Router,
    admin_bearer: &str,
    name: &str,
    scope: &str,
    expiry: &str,
) -> (StatusCode, Value) {
    let auth = bearer_header(admin_bearer);
    let (status, body, _) = call(
        app,
        "POST",
        "/api/v3/admin/api-keys",
        &[("authorization", auth.as_str())],
        Some(json!({ "name": name, "scope": scope, "expiry": expiry })),
    )
    .await;
    (status, body)
}

#[tokio::test]
async fn crud_roles_and_transports() {
    let (e2e, _clock) = E2e::with_manual_clock("api-keys-crud").await;
    let app = e2e.router_with_fresh_buckets();

    let (_admin, admin_token) = setup_admin(app.clone(), "admin", ADMIN_PASS, "bearer").await;
    let admin_token = admin_token.as_str().unwrap().to_owned();
    let admin_auth = bearer_header(&admin_token);

    // Create a plain user and a trusted user.
    for (username, role) in [("alice", "user"), ("bob", "trusted")] {
        let (status, _, _) = call(
            app.clone(),
            "POST",
            "/api/v3/admin/users",
            &[("authorization", admin_auth.as_str())],
            Some(json!({
                "username": username,
                "password": USER_PASS,
                "role": role,
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    // Non-admin accounts cannot list, create, or revoke API keys.
    for username in ["alice", "bob"] {
        let (status, body, _) = login(app.clone(), username, USER_PASS, "bearer").await;
        assert_eq!(status, StatusCode::OK);
        let auth = bearer_header(body["token"].as_str().unwrap());
        let (s, _, _) = call(
            app.clone(),
            "GET",
            "/api/v3/admin/api-keys",
            &[("authorization", auth.as_str())],
            None,
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _, _) = call(
            app.clone(),
            "POST",
            "/api/v3/admin/api-keys",
            &[("authorization", auth.as_str())],
            Some(json!({ "name": "Nope", "scope": "stats_health", "expiry": "never" })),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
    }

    // Admin companion device token cannot create or revoke API keys.
    let (status, dev, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/device-sessions",
        &[("authorization", admin_auth.as_str())],
        Some(json!({ "label": "script-box" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let dev_auth = bearer_header(dev["token"].as_str().unwrap());
    let (status, _, _) = call(
        app.clone(),
        "POST",
        "/api/v3/admin/api-keys",
        &[("authorization", dev_auth.as_str())],
        Some(json!({ "name": "From companion", "scope": "stats_health", "expiry": "never" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Invalid names rejected with 400.
    let (status, _) = create_key(app.clone(), &admin_token, "   ", "stats_health", "never").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let long_name = "x".repeat(81);
    let (status, _) = create_key(
        app.clone(),
        &admin_token,
        &long_name,
        "stats_health",
        "never",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Standard admin session creates a key; raw token is returned once.
    let (status, created) = create_key(
        app.clone(),
        &admin_token,
        "Homepage",
        "stats_health",
        "never",
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let raw_key = created["token"].as_str().unwrap().to_owned();
    assert!(raw_key.starts_with("dnk_"));
    let key_id = created["key"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        created["key"]["key_prefix"].as_str().unwrap(),
        &raw_key[..12]
    );
    assert_eq!(created["key"]["scope"].as_str().unwrap(), "stats_health");
    assert_eq!(created["key"]["created_by"].as_str().unwrap(), "admin");
    assert!(!created["key"]["expired"].as_bool().unwrap());

    // Companion session also cannot revoke.
    let (status, _, _) = call(
        app.clone(),
        "DELETE",
        &format!("/api/v3/admin/api-keys/{key_id}"),
        &[("authorization", dev_auth.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // List returns key metadata with no raw token.
    let (status, listed, _) = call(
        app.clone(),
        "GET",
        "/api/v3/admin/api-keys",
        &[("authorization", admin_auth.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let keys = listed["keys"].as_array().unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0]["id"].as_str().unwrap(), key_id);
    assert!(keys[0].get("token").is_none());

    // Works via X-Api-Key and via Authorization: Bearer dnk_...
    let (status, _, _) = call(
        app.clone(),
        "GET",
        "/api/v3/library/stats",
        &[("x-api-key", raw_key.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let key_bearer = bearer_header(&raw_key);
    let (status, _, _) = call(
        app.clone(),
        "GET",
        "/api/v3/system/health",
        &[("authorization", key_bearer.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // /health stays public with or without an API key.
    let (status, _, _) = call(app.clone(), "GET", "/health", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = call(
        app.clone(),
        "GET",
        "/health",
        &[("x-api-key", raw_key.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Empty or duplicate X-Api-Key fails closed (401), never falling through to Bearer.
    let (status, _, _) = call(
        app.clone(),
        "GET",
        "/api/v3/library/stats",
        &[("x-api-key", "   "), ("authorization", admin_auth.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = call(
        app.clone(),
        "GET",
        "/api/v3/library/stats",
        &[
            ("x-api-key", raw_key.as_str()),
            ("x-api-key", raw_key.as_str()),
            ("authorization", admin_auth.as_str()),
        ],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Logout ignores X-Api-Key: neither the API key nor an accompanying cookie session is revoked.
    let (status, _, login_headers) = login(app.clone(), "admin", ADMIN_PASS, "cookie").await;
    assert_eq!(status, StatusCode::OK);
    let cookie_token = crate::auth_e2e::set_cookie_token(&login_headers).unwrap();
    let cookie_header = format!("droppedneedle_sid={cookie_token}");
    let (status, _, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/logout",
        &[
            ("x-api-key", raw_key.as_str()),
            ("cookie", cookie_header.as_str()),
        ],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    // Both API key and cookie session still work.
    let (status, _, _) = call(
        app.clone(),
        "GET",
        "/api/v3/library/stats",
        &[("x-api-key", raw_key.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = call(
        app.clone(),
        "GET",
        "/api/v3/me",
        &[("cookie", cookie_header.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Revoking takes effect immediately; second delete is 404.
    let (status, _, _) = call(
        app.clone(),
        "DELETE",
        &format!("/api/v3/admin/api-keys/{key_id}"),
        &[("authorization", admin_auth.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = call(
        app.clone(),
        "DELETE",
        &format!("/api/v3/admin/api-keys/{key_id}"),
        &[("authorization", admin_auth.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = call(
        app.clone(),
        "GET",
        "/api/v3/library/stats",
        &[("x-api-key", raw_key.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn scopes_and_csrf_exemption() {
    let (e2e, _clock) = E2e::with_manual_clock("api-keys-scopes").await;
    let app = e2e.router_with_fresh_buckets();

    let (_admin, admin_token) = setup_admin(app.clone(), "admin", ADMIN_PASS, "bearer").await;
    let admin_token = admin_token.as_str().unwrap().to_owned();

    let (s, stats_res) =
        create_key(app.clone(), &admin_token, "Stats", "stats_health", "never").await;
    assert_eq!(s, StatusCode::CREATED);
    let stats_key = stats_res["token"].as_str().unwrap().to_owned();

    let (s, ro_res) = create_key(app.clone(), &admin_token, "RO", "read_only", "never").await;
    assert_eq!(s, StatusCode::CREATED);
    let ro_key = ro_res["token"].as_str().unwrap().to_owned();

    let (s, full_res) = create_key(app.clone(), &admin_token, "Full", "full_access", "never").await;
    assert_eq!(s, StatusCode::CREATED);
    let full_key = full_res["token"].as_str().unwrap().to_owned();

    // stats_health: 200 on allowlist, 403 on library list, settings, mutations.
    for path in [
        "/api/v3/library/stats",
        "/api/v3/system/health",
        "/api/v3/version",
        "/api/v3/admin/queue-stats",
    ] {
        let (status, _, _) = call(
            app.clone(),
            "GET",
            path,
            &[("x-api-key", stats_key.as_str())],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "stats_health GET {path}");
    }
    for path in [
        "/api/v3/library/albums",
        "/api/v3/me",
        "/api/v3/settings/library",
    ] {
        let (status, _, _) = call(
            app.clone(),
            "GET",
            path,
            &[("x-api-key", stats_key.as_str())],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "stats_health blocked {path}");
    }

    // read_only: 200 on library reads & /me; 403 on mutations, settings, plugins.
    for path in [
        "/api/v3/library/stats",
        "/api/v3/library/albums",
        "/api/v3/me",
    ] {
        let (status, _, _) = call(
            app.clone(),
            "GET",
            path,
            &[("x-api-key", ro_key.as_str())],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "read_only GET {path}");
    }
    for path in [
        "/api/v3/settings/library",
        "/api/v3/settings/connect-apps",
        "/api/v3/plugins",
        "/api/v3/acquire/listenbrainz/playlists",
        "/api/v3/acquire/lidarr-import/config",
        "/api/v3/admin/backups",
        "/api/v3/admin/support-bundle",
        "/api/v3/admin/problems/recent",
        "/api/v3/setup/found",
        "/api/v3/library/management/recovery/diagnostics",
    ] {
        let (status, _, _) = call(
            app.clone(),
            "GET",
            path,
            &[("x-api-key", ro_key.as_str())],
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "read_only blocked GET {path}"
        );
    }
    let (status, _, _) = call(
        app.clone(),
        "PATCH",
        "/api/v3/me",
        &[("x-api-key", ro_key.as_str())],
        Some(json!({ "display_name": "Nope" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = call(
        app.clone(),
        "POST",
        "/api/v3/covers/refresh",
        &[("x-api-key", ro_key.as_str())],
        Some(json!({})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "read_only key refused on POST /api/v3/covers/refresh"
    );

    // full_access: normal writes succeed without Origin (CSRF exempt), even with foreign Origin.
    let (status, _, _) = call(
        app.clone(),
        "PATCH",
        "/api/v3/me",
        &[
            ("x-api-key", full_key.as_str()),
            ("origin", "https://evil.example"),
        ],
        Some(json!({ "display_name": "Admin Via Key" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = call(
        app.clone(),
        "POST",
        "/api/v3/covers/refresh",
        &[("x-api-key", full_key.as_str())],
        Some(json!({})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "full_access admin key reaches POST /api/v3/covers/refresh"
    );

    // full_access still blocked on every global denylist route.
    let global_denied = [
        ("GET", "/api/v3/admin/api-keys"),
        ("POST", "/api/v3/admin/api-keys"),
        ("GET", "/api/v3/auth/sessions"),
        ("POST", "/api/v3/auth/device-sessions"),
        ("POST", "/api/v3/auth/logout-all"),
        ("GET", "/api/v3/admin/users"),
        ("GET", "/api/v3/admin/app-passwords"),
        ("GET", "/api/v3/admin/import/plex"),
        ("POST", "/api/v3/me/password"),
        ("POST", "/api/v3/me/local-password"),
        ("PUT", "/api/v3/me/username"),
        ("PUT", "/api/v3/me/email"),
        ("GET", "/api/v3/me/app-passwords"),
        ("GET", "/api/v3/me/connections"),
        ("GET", "/api/v3/admin/scrobble-servers"),
        ("GET", "/api/v3/remotes/jellyfin/connection"),
        ("POST", "/api/v3/acquire/spotify/auth/url"),
        ("GET", "/api/v3/settings/security"),
        ("PUT", "/api/v3/settings/new-accounts"),
        ("GET", "/api/v3/settings/oidc"),
        ("GET", "/api/v3/settings/jellyfin"),
        ("GET", "/api/v3/settings/plex"),
        ("GET", "/api/v3/settings/plex/libraries"),
        ("GET", "/api/v3/settings/wrapped"),
        ("GET", "/api/v3/settings/app-connect"),
        ("GET", "/api/v3/settings/public-address"),
        ("GET", "/api/v3/plugins"),
        ("GET", "/api/v3/plugins/sources"),
        ("GET", "/api/v3/events/stream"),
    ];
    for (method, path) in global_denied {
        let (status, _, _) = call(
            app.clone(),
            method,
            path,
            &[("x-api-key", full_key.as_str())],
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "full_access must be blocked on {method} {path}"
        );
    }

    // Spotify OAuth start is POST-only (GET -> 405 before session gate) and
    // denied on POST across every API key scope.
    let (status, _, _) = call(
        app.clone(),
        "GET",
        "/api/v3/acquire/spotify/auth/url",
        &[("x-api-key", ro_key.as_str())],
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::METHOD_NOT_ALLOWED,
        "GET /api/v3/acquire/spotify/auth/url must 405"
    );
    for (name, key) in [
        ("stats_health", stats_key.as_str()),
        ("read_only", ro_key.as_str()),
        ("full_access", full_key.as_str()),
    ] {
        let (status, _, _) = call(
            app.clone(),
            "POST",
            "/api/v3/acquire/spotify/auth/url",
            &[("x-api-key", key)],
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{name} must be blocked on POST /api/v3/acquire/spotify/auth/url"
        );
    }
}

#[tokio::test]
async fn expiry_and_owner_demotion() {
    let (e2e, clock) = E2e::with_manual_clock("api-keys-lifecycle").await;
    let app = e2e.router_with_fresh_buckets();

    let (_admin1, admin1_token) = setup_admin(app.clone(), "admin1", ADMIN_PASS, "bearer").await;
    let admin1_token = admin1_token.as_str().unwrap().to_owned();
    let admin1_auth = bearer_header(&admin1_token);

    // Create a second admin who will mint a key and then be demoted.
    let (status, admin2_user, _) = call(
        app.clone(),
        "POST",
        "/api/v3/admin/users",
        &[("authorization", admin1_auth.as_str())],
        Some(json!({
            "username": "admin2",
            "password": USER_PASS,
            "role": "admin",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let admin2_id = admin2_user["id"].as_str().unwrap().to_owned();

    let (status, login2, _) = login(app.clone(), "admin2", USER_PASS, "bearer").await;
    assert_eq!(status, StatusCode::OK);
    let admin2_token = login2["token"].as_str().unwrap().to_owned();

    // admin1 mints a 30-day key; admin2 mints a non-expiring key.
    let (status, k_exp) = create_key(
        app.clone(),
        &admin1_token,
        "Thirty Days",
        "stats_health",
        "days30",
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let exp_token = k_exp["token"].as_str().unwrap().to_owned();
    let exp_id = k_exp["key"]["id"].as_str().unwrap().to_owned();

    let (status, k_demote) = create_key(
        app.clone(),
        &admin2_token,
        "Admin2 Key",
        "stats_health",
        "never",
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let demote_token = k_demote["token"].as_str().unwrap().to_owned();
    let demote_id = k_demote["key"]["id"].as_str().unwrap().to_owned();

    // Both work initially.
    for tok in [&exp_token, &demote_token] {
        let (status, _, _) = call(
            app.clone(),
            "GET",
            "/api/v3/version",
            &[("x-api-key", tok.as_str())],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    // Demoting admin2 revokes admin2's key immediately; re-promoting keeps it revoked.
    let (status, _, _) = call(
        app.clone(),
        "PUT",
        &format!("/api/v3/admin/users/{admin2_id}/role"),
        &[("authorization", admin1_auth.as_str())],
        Some(json!({ "role": "user" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = call(
        app.clone(),
        "GET",
        "/api/v3/version",
        &[("x-api-key", demote_token.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _, _) = call(
        app.clone(),
        "PUT",
        &format!("/api/v3/admin/users/{admin2_id}/role"),
        &[("authorization", admin1_auth.as_str())],
        Some(json!({ "role": "admin" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = call(
        app.clone(),
        "GET",
        "/api/v3/version",
        &[("x-api-key", demote_token.as_str())],
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "re-promoting demoted admin must not resurrect revoked keys"
    );

    // Advance past 30 days: days30 key expires (401) and shows expired: true in list.
    clock.advance(31 * 86_400 * 1_000);
    // Re-login admin1 after 31 days (original session also expired at 30d).
    let (status, fresh_login, _) = login(app.clone(), "admin1", ADMIN_PASS, "bearer").await;
    assert_eq!(status, StatusCode::OK);
    let fresh_auth = bearer_header(fresh_login["token"].as_str().unwrap());

    let (status, _, _) = call(
        app.clone(),
        "GET",
        "/api/v3/version",
        &[("x-api-key", exp_token.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, listed, _) = call(
        app.clone(),
        "GET",
        "/api/v3/admin/api-keys",
        &[("authorization", fresh_auth.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let keys = listed["keys"].as_array().unwrap();
    assert!(keys.iter().all(|k| k["id"].as_str() != Some(&demote_id)));
    let exp_row = keys
        .iter()
        .find(|k| k["id"].as_str() == Some(&exp_id))
        .unwrap();
    assert_eq!(exp_row["expired"].as_bool(), Some(true));
}

#[tokio::test]
async fn rate_limit_isolation_and_scope_denied_throttling() {
    let (e2e, _clock) = E2e::with_manual_clock("api-keys-limits").await;
    let app = e2e.router();

    let (_admin, admin_token) = setup_admin(app.clone(), "admin", ADMIN_PASS, "bearer").await;
    let admin_token = admin_token.as_str().unwrap().to_owned();
    let admin_auth = bearer_header(&admin_token);

    let (s, k1) = create_key(app.clone(), &admin_token, "K1", "stats_health", "never").await;
    assert_eq!(s, StatusCode::CREATED);
    let key1 = k1["token"].as_str().unwrap().to_owned();

    let (s, k2) = create_key(app.clone(), &admin_token, "K2", "stats_health", "never").await;
    assert_eq!(s, StatusCode::CREATED);
    let key2 = k2["token"].as_str().unwrap().to_owned();

    // Exhaust key1's default burst (60) on an allowed route -> 61st is 429.
    for i in 0..60 {
        let (status, _, _) = call_once(
            app.clone(),
            "GET",
            "/api/v3/version",
            &[("x-api-key", key1.as_str())],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "key1 request {i}");
    }
    let (status, _, _) = call_once(
        app.clone(),
        "GET",
        "/api/v3/version",
        &[("x-api-key", key1.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);

    // Owning admin's interactive session bucket is unaffected.
    let (status, _, _) = call_once(
        app.clone(),
        "GET",
        "/api/v3/version",
        &[("authorization", admin_auth.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Scope-denied requests charge key2's bucket too: 60x 403, then 429.
    for i in 0..60 {
        let (status, _, _) = call_once(
            app.clone(),
            "GET",
            "/api/v3/settings/library",
            &[("x-api-key", key2.as_str())],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "key2 denied request {i}");
    }
    let (status, _, _) = call_once(
        app.clone(),
        "GET",
        "/api/v3/settings/library",
        &[("x-api-key", key2.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[test]
fn openapi_routes_align_with_api_key_scope_policy() {
    let doc = serde_json::to_value(ApiDoc::openapi()).unwrap();
    let paths = doc["paths"].as_object().unwrap();

    // Every STATS_HEALTH_ALLOWLIST path must exist with a GET operation.
    for &path in STATS_HEALTH_ALLOWLIST {
        let item = paths
            .get(path)
            .unwrap_or_else(|| panic!("allowlist route missing from OpenAPI: {path}"));
        assert!(
            item.get("get").is_some(),
            "allowlist route has no GET operation: {path}"
        );
        assert!(check_scope(
            ApiKeyScope::StatsHealth,
            &Method::GET,
            Some(path)
        ));
    }

    // Every exact denylist entry must still exist in OpenAPI (no stale/typo entries).
    for &path in GLOBAL_DENY_EXACT.iter().chain(READ_ONLY_DENY_EXACT.iter()) {
        assert!(
            paths.contains_key(path),
            "exact denylist route missing from OpenAPI: {path}"
        );
    }

    // Walk every documented path and verify critical sensitive/plugin/auth/key routes are denied.
    let mut checked_sensitive = BTreeSet::new();
    for (path, item) in paths {
        let methods: Vec<Method> = item
            .as_object()
            .unwrap()
            .keys()
            .filter_map(|m| match m.as_str() {
                "get" => Some(Method::GET),
                "head" => Some(Method::HEAD),
                "post" => Some(Method::POST),
                "put" => Some(Method::PUT),
                "patch" => Some(Method::PATCH),
                "delete" => Some(Method::DELETE),
                _ => None,
            })
            .collect();
        for method in &methods {
            if path.starts_with("/api/v3/admin/api-keys")
                || path.starts_with("/api/v3/plugins")
                || path.starts_with("/api/v3/admin/users")
                || path.starts_with("/api/v3/settings/security")
                || path.starts_with("/api/v3/settings/new-accounts")
                || path.starts_with("/api/v3/settings/oidc")
                || path.starts_with("/api/v3/settings/jellyfin")
                || path.starts_with("/api/v3/settings/plex")
                || path.starts_with("/api/v3/settings/wrapped")
                || path.starts_with("/api/v3/settings/app-connect")
                || path.starts_with("/api/v3/settings/public-address")
                || path == "/api/v3/events/stream"
                || path == "/api/v3/remotes/{source}/connection"
                || path == "/api/v3/acquire/spotify/auth/url"
            {
                checked_sensitive.insert(path.as_str());
                for scope in ApiKeyScope::ALL {
                    assert!(
                        !check_scope(scope, method, Some(path)),
                        "{method} {path} must be globally denied for {scope:?}"
                    );
                }
            }
            if path.starts_with("/api/v3/settings")
                || path.starts_with("/api/v3/acquire/spotify")
                || path.starts_with("/api/v3/acquire/listenbrainz")
                || path.starts_with("/api/v3/acquire/lidarr-import")
                || path.starts_with("/api/v3/admin/backups")
            {
                assert!(
                    !check_scope(ApiKeyScope::ReadOnly, method, Some(path)),
                    "{method} {path} must be denied for read_only"
                );
            }
        }
    }
    // An admin's changes to people's libraries sit under the users prefix.
    for path in [
        "/api/v3/admin/users/{id}/library",
        "/api/v3/admin/users/library/albums",
        "/api/v3/admin/users/library/albums/from-view",
        "/api/v3/admin/users/library/albums/{album_id}",
    ] {
        assert!(
            checked_sensitive.contains(path),
            "{path} is denied to API keys"
        );
    }
    assert!(
        checked_sensitive.len() >= 15,
        "expected OpenAPI walk to check sensitive routes, saw {}",
        checked_sensitive.len()
    );
}
