//! Compat wiring through the production app: kill switches, mounts
//! outside the `/api` session gate, CORS, case-insensitive paths and the
//! layered rate limits. The rule that request queries never reach logs is
//! the gates crate's `compat_logging`.

use crate::common::TestApp;

use axum::http::{HeaderMap, StatusCode};
use serde_json::Value;

async fn oneshot(
    app: &TestApp,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (StatusCode, HeaderMap, Vec<u8>) {
    app.raw_bytes(method, uri, headers, body.to_vec()).await
}

/// The app with both protocols turned on in Settings, once the Jellyfin
/// routes are past the busy answer they give until the id fill catches up.
async fn enabled(tag: &str) -> TestApp {
    let app = TestApp::start(tag).await;
    app.set_compat(true, true).await;
    let ids = app.state().compat.jellyfin_ids().clone();
    let deadline = std::time::Instant::now() + crate::common::PATIENCE;
    while !ids.ready() {
        assert!(
            std::time::Instant::now() < deadline,
            "the jellyfin ids load"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    app
}

fn subsonic_code(bytes: &[u8]) -> Value {
    let body: Value = serde_json::from_slice(bytes).expect("json");
    body["subsonic-response"]["error"]["code"].clone()
}

fn cors(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("access-control-allow-origin")
        .and_then(|v| v.to_str().ok())
}

#[tokio::test]
async fn kill_switches_mounts_cors_and_gzip() {
    let app = TestApp::start("compat-wiring").await;

    // 1. Kill switches default off, and stay off when toggled on then off.
    for saved in [false, true] {
        if saved {
            app.set_compat(true, true).await;
            app.set_compat(false, false).await;
        }
        // Subsonic answers code 0 before auth; Jellyfin 404s every route
        // with an empty body, so nothing leaks about existence.
        let (status, _, bytes) = oneshot(&app, "GET", "/subsonic/rest/ping?f=json", &[], b"").await;
        assert_eq!(
            (status, subsonic_code(&bytes)),
            (StatusCode::OK, Value::from(0))
        );
        for (uri, headers) in [
            ("/jellyfin/System/Info/Public", &[][..]),
            (
                "/jellyfin/Users/x/Views",
                &[("X-Emby-Token", "whatever")][..],
            ),
        ] {
            let (status, _, body) = oneshot(&app, "GET", uri, headers, b"").await;
            assert_eq!((status, body.len()), (StatusCode::NOT_FOUND, 0), "{uri}");
        }
    }

    // Turn both protocols on and wait for Jellyfin id fill.
    app.set_compat(true, true).await;
    let ids = app.state().compat.jellyfin_ids().clone();
    let deadline = std::time::Instant::now() + crate::common::PATIENCE;
    while !ids.ready() {
        assert!(
            std::time::Instant::now() < deadline,
            "the jellyfin ids load"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    // 2. API bodies compress when the client accepts gzip.
    let gzip_uri = "/subsonic/rest/getOpenSubsonicExtensions?f=json";
    let (_, headers, body) =
        oneshot(&app, "GET", gzip_uri, &[("accept-encoding", "gzip")], b"").await;
    assert_eq!(
        headers
            .get("content-encoding")
            .and_then(|v| v.to_str().ok()),
        Some("gzip")
    );
    let mut plain = String::new();
    std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(&body[..]), &mut plain)
        .expect("gzip body");
    assert!(plain.contains("songLyrics"), "{plain}");
    let (_, headers, _) = oneshot(&app, "GET", gzip_uri, &[], b"").await;
    assert!(headers.get("content-encoding").is_none());

    // 3. Compat mounts outside the session gate with CORS, preflights,
    // case-insensitive paths, Feishin lowercase login, and unknown methods.
    for uri in [
        "/subsonic/rest/getOpenSubsonicExtensions",
        "/SUBSONIC/rest/getOpenSubsonicExtensions",
        "/subsonic/rest/getopensubsonicextensions.view",
        "/jellyfin/System/Info/Public",
    ] {
        let (status, headers, _) = oneshot(&app, "GET", uri, &[], b"").await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert_eq!(cors(&headers), Some("*"), "{uri}");
        assert!(headers.get("access-control-allow-credentials").is_none());
    }
    // Authed paths answer in the compat posture, never a session challenge.
    let (_, _, bytes) = oneshot(&app, "GET", "/subsonic/rest/ping?f=json", &[], b"").await;
    assert_eq!(subsonic_code(&bytes), Value::from(10));
    let (status, _, body) = oneshot(&app, "GET", "/jellyfin/Users/x/Views", &[], b"").await;
    assert_eq!((status, body.len()), (StatusCode::UNAUTHORIZED, 0));

    // Preflights short-circuit 204 before auth.
    for uri in ["/jellyfin/Users/x/Views", "/SUBSONIC/rest/ping"] {
        let (status, headers, body) = oneshot(&app, "OPTIONS", uri, &[], b"").await;
        assert_eq!((status, body.len()), (StatusCode::NO_CONTENT, 0), "{uri}");
        assert_eq!(cors(&headers), Some("*"), "{uri}");
    }
    // Unknown compat paths 404 with CORS whether or not the protocol is on;
    // non-compat 404s carry none.
    let (status, headers, _) = oneshot(&app, "GET", "/jellyfin/NoSuchRoute", &[], b"").await;
    assert_eq!((status, cors(&headers)), (StatusCode::NOT_FOUND, Some("*")));
    let (status, headers, _) = oneshot(&app, "GET", "/nope", &[], b"").await;
    assert_eq!((status, cors(&headers)), (StatusCode::NOT_FOUND, None));

    // Feishin posts lowercase Jellyfin paths: the login handler answers
    // instead of a 404, signing a real app password in and refusing the
    // unknown account with its 401.
    let dave = app.login_user("dave").await;
    let (status, created) = app
        .call_through_busy(
            "POST",
            "/api/v3/me/app-passwords",
            &[("authorization", dave.authorization.as_str())],
            Some(serde_json::json!({"name": "Feishin"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let secret = created["secret"].as_str().expect("app password");
    let login = serde_json::json!({"Username": "dave", "Pw": secret}).to_string();
    for (body, expected) in [
        (login.as_bytes(), StatusCode::OK),
        (
            br#"{"Username":"alice","Pw":"nope"}"#.as_slice(),
            StatusCode::UNAUTHORIZED,
        ),
    ] {
        let (status, _, _) = oneshot(
            &app,
            "POST",
            "/jellyfin/users/authenticatebyname",
            &[("content-type", "application/json")],
            body,
        )
        .await;
        assert_eq!(status, expected, "lowercase login");
    }
    // Unknown methods on Subsonic answer code 0, never a native 405.
    let (_, _, bytes) = oneshot(&app, "DELETE", "/subsonic/rest/ping?f=json", &[], b"").await;
    assert_eq!(subsonic_code(&bytes), Value::from(0));

    app.set_compat(false, false).await;
    let (status, headers, _) = oneshot(&app, "GET", "/jellyfin/NoSuchRoute", &[], b"").await;
    assert_eq!((status, cors(&headers)), (StatusCode::NOT_FOUND, Some("*")));
    app.stop().await;
}

/// Layered rate limits (Subsonic code-0 / Jellyfin 429), artwork exemption,
/// and IPv6 /64 bucketing share one boot using distinct client IPs through the
/// trusted loopback proxy.
#[tokio::test]
async fn layered_limits_artwork_exemption_and_ipv6_bucketing() {
    let app = enabled("compat-limits").await;

    // 1. Subsonic rejects with a code-0 envelope over HTTP 200, Jellyfin with
    // an empty 429; both carry Retry-After and compat CORS.
    for (uri, client) in [
        (
            "/subsonic/rest/getOpenSubsonicExtensions?f=json",
            "198.51.100.1",
        ),
        ("/jellyfin/System/Info/Public", "198.51.100.2"),
    ] {
        let mut rejected = false;
        for _ in 0..100 {
            let (status, headers, body) =
                oneshot(&app, "GET", uri, &[("x-forwarded-for", client)], b"").await;
            let is_reject = if uri.starts_with("/subsonic") {
                assert_eq!(status, StatusCode::OK);
                !subsonic_code(&body).is_null()
            } else {
                status == StatusCode::TOO_MANY_REQUESTS
            };
            if is_reject {
                if uri.starts_with("/subsonic") {
                    assert_eq!(subsonic_code(&body), Value::from(0));
                } else {
                    assert!(body.is_empty());
                }
                assert!(headers.get("retry-after").is_some(), "{uri}");
                assert_eq!(cors(&headers), Some("*"), "{uri}");
                rejected = true;
                break;
            }
        }
        assert!(rejected, "{uri}: the public bucket never tripped");
    }

    // 2. Artwork skips the public bucket: a cover grid is dozens of anonymous
    // image requests at once and must not see 429s.
    for _ in 0..60 {
        let (status, _, _) = oneshot(
            &app,
            "GET",
            "/jellyfin/Items/abc/Images/Primary",
            &[("x-forwarded-for", "198.51.100.3")],
            b"",
        )
        .await;
        assert_ne!(status, StatusCode::TOO_MANY_REQUESTS);
    }

    // 3. An IPv6 client is keyed by its /64, as the native limiter keys it:
    // another address in the same /64 gets no fresh public bucket and no
    // fresh sign-in backoff, while another /64 is another client.
    let ask = |uri: &'static str, client: &'static str| {
        let app = &app;
        async move {
            let (_, headers, body) =
                oneshot(app, "GET", uri, &[("x-forwarded-for", client)], b"").await;
            (subsonic_code(&body), headers.get("retry-after").is_some())
        }
    };
    let public = "/subsonic/rest/getOpenSubsonicExtensions?f=json";
    let limited = (Value::from(0), true);
    let drain = async || {
        for _ in 0..100 {
            if ask(public, "2001:db8:1:2::a").await == limited {
                return true;
            }
        }
        false
    };
    let mut shared = false;
    for _ in 0..5 {
        assert!(drain().await, "the public bucket never tripped");
        if ask(public, "2001:db8:1:2::b").await == limited {
            shared = true;
            break;
        }
    }
    assert!(shared, "another address in the /64 got a bucket of its own");
    assert_eq!(ask(public, "2001:db8:1:3::a").await, (Value::Null, false));

    let ping = "/subsonic/rest/ping?f=json";
    for _ in 0..5 {
        assert_eq!(ask(ping, "2001:db8:5:6::1").await, (Value::from(10), false));
    }
    assert_eq!(ask(ping, "2001:db8:5:6::2").await, limited);
    assert_eq!(ask(ping, "2001:db8:5:7::1").await, (Value::from(10), false));
    app.stop().await;
}
