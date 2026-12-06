//! Integration tests for `GET /api/v3/custom-cards/runtime`:
//! sealed CSP & security headers on both 200 and 304, auth & API-key refusal,
//! immunity to server-wide CSP=off, and framing_sources ETag invalidation.

use axum::http::{HeaderMap, StatusCode, header};
use serde_json::json;

use crate::common::TestApp;

const RUNTIME: &str = "/api/v3/custom-cards/runtime";
const SECURITY: &str = "/api/v3/settings/security";

fn header_str<'a>(headers: &'a HeaderMap, name: header::HeaderName) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

fn assert_sealed_headers(headers: &HeaderMap, expected_ancestors: &str) {
    assert_eq!(
        header_str(headers, header::X_CONTENT_TYPE_OPTIONS),
        "nosniff"
    );
    assert_eq!(header_str(headers, header::REFERRER_POLICY), "no-referrer");
    assert_eq!(
        headers
            .get("x-dns-prefetch-control")
            .and_then(|v| v.to_str().ok())
            .unwrap_or(""),
        "off"
    );
    assert_eq!(
        header_str(headers, header::CACHE_CONTROL),
        "private, max-age=86400, must-revalidate"
    );

    let etag = header_str(headers, header::ETAG);
    assert!(
        etag.starts_with("\"dn-card-runtime-") && etag.ends_with('"'),
        "unexpected runtime ETag: {etag}"
    );

    let expected_csp = format!(
        "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
         img-src blob: data:; font-src blob: data:; connect-src 'none'; media-src 'none'; \
         frame-src 'none'; worker-src 'none'; object-src 'none'; base-uri 'none'; \
         form-action 'none'; frame-ancestors {expected_ancestors}; sandbox allow-scripts"
    );
    assert_eq!(
        header_str(headers, header::CONTENT_SECURITY_POLICY),
        expected_csp
    );
}

#[tokio::test]
async fn runtime_shell_requires_session_auth_and_rejects_api_keys() {
    let app = TestApp::start("card-runtime-auth").await;
    let admin = app.login_admin().await;

    // Unauthenticated -> 401
    let (status, _, _) = app.raw("GET", RUNTIME, &[], None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Full-access API key -> 403 (GLOBAL_DENY_EXACT in session scope)
    let (create_status, created) = app
        .call(
            "POST",
            "/api/v3/admin/api-keys",
            &[("authorization", &admin)],
            Some(json!({
                "name": "card-runtime-test",
                "scope": "full_access",
                "expiry": "never"
            })),
        )
        .await;
    assert_eq!(create_status, StatusCode::CREATED, "created={created}");
    let raw_key = created["token"].as_str().expect("api key token");

    let (status, _, _) = app
        .raw("GET", RUNTIME, &[("x-api-key", raw_key)], None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn runtime_shell_serves_sealed_html_and_preserves_headers_on_304() {
    let app = TestApp::start("card-runtime-etag").await;
    let admin = app.login_admin().await;

    // 200 OK with HTML shell and all sealed headers.
    let (status, headers, body) = app
        .raw("GET", RUNTIME, &[("authorization", &admin)], None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        header_str(&headers, header::CONTENT_TYPE).starts_with("text/html"),
        "expected text/html content type"
    );
    assert_sealed_headers(&headers, "'self'");
    let html = String::from_utf8(body).expect("utf-8 html");
    assert!(html.contains("<div id=\"root\"></div>"));
    assert!(html.contains("dn:connect"));

    let etag = header_str(&headers, header::ETAG).to_owned();

    // 304 Not Modified preserves ALL security headers, including CSP.
    let (status304, headers304, body304) = app
        .raw(
            "GET",
            RUNTIME,
            &[("authorization", &admin), ("if-none-match", &etag)],
            None,
        )
        .await;
    assert_eq!(status304, StatusCode::NOT_MODIFIED);
    assert!(body304.is_empty());
    assert_sealed_headers(&headers304, "'self'");
    assert_eq!(header_str(&headers304, header::ETAG), etag);
}

#[tokio::test]
async fn runtime_shell_stays_sealed_when_global_csp_is_off_and_updates_on_framing_change() {
    let app = TestApp::start("card-runtime-csp-off").await;
    let admin = app.login_admin().await;

    let (status_before, headers_before, _) = app
        .raw("GET", RUNTIME, &[("authorization", &admin)], None)
        .await;
    assert_eq!(status_before, StatusCode::OK);
    let etag_before = header_str(&headers_before, header::ETAG).to_owned();

    // Read current security settings, turn global CSP off, and add a framing source.
    let (get_sec_status, mut sec) = app
        .call("GET", SECURITY, &[("authorization", &admin)], None)
        .await;
    assert_eq!(get_sec_status, StatusCode::OK, "sec={sec}");
    sec["content_security_policy"] = json!("off");
    sec["frame_ancestors"] = json!(["https://dashboard.example.com"]);

    let (put_sec_status, put_body) = app
        .call("PUT", SECURITY, &[("authorization", &admin)], Some(sec))
        .await;
    assert_eq!(put_sec_status, StatusCode::OK, "put_body={put_body}");

    // Runtime endpoint STILL carries the exact sealed CSP, updated frame-ancestors,
    // and a freshly busted ETag (so stale If-None-Match returns 200).
    let (status_after, headers_after, body_after) = app
        .raw(
            "GET",
            RUNTIME,
            &[("authorization", &admin), ("if-none-match", &etag_before)],
            None,
        )
        .await;
    assert_eq!(status_after, StatusCode::OK);
    assert!(!body_after.is_empty());
    assert_sealed_headers(&headers_after, "'self' https://dashboard.example.com");
    let etag_after = header_str(&headers_after, header::ETAG);
    assert_ne!(
        etag_after, etag_before,
        "framing_sources change must bust runtime ETag"
    );
}
