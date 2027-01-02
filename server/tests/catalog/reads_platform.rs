//! Platform routes: cover headers, ETag revalidation, misses and
//! warming, and the wrapped API key gate (exact match, no trimming, no
//! key material in rejections).

use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use droppedneedle_auth::session::store::SessionKind;
use droppedneedle_auth::users::roles::Role;
use droppedneedle_catalog::{
    artwork::covers::{self, CoverBytes, CoversState},
    test_support::{FakeCoverArt, FakeWrappedData},
    version,
    wrapped::{
        self, ServerWrappedResponse, UserWrappedResponse, WrappedAlbum, WrappedArtist,
        WrappedGenre, WrappedState, WrappedTrack, WrappedUserSummary,
    },
};
use tower::ServiceExt as _;

use crate::common::auth::{test_principal, with_test_principal};

/// 1x1 PNG standing in for fetched art.
const PNG_BYTES: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

const WRAPPED_KEY: &str = "test-secret-key";

fn covers_app(fake: FakeCoverArt) -> Router {
    with_test_principal(
        covers::routes()
            .with_state(CoversState::new(Arc::new(fake)))
            .into_router(),
        test_principal("u-1", Role::User, "s-1", SessionKind::Standard),
    )
}

fn covers_fixture() -> FakeCoverArt {
    FakeCoverArt::empty()
        .with_release_group(
            "rg-1",
            Some("500"),
            CoverBytes::new(PNG_BYTES.to_vec(), "image/png", "cover-art-archive"),
        )
        .warming_release_group("rg-warm", Some("500"))
}

fn user_payload() -> UserWrappedResponse {
    UserWrappedResponse {
        user_id: "u-1".to_owned(),
        display_name: "Ada".to_owned(),
        year: 2026,
        has_data: true,
        top_artists: vec![WrappedArtist {
            name: "A".to_owned(),
            listen_count: 42,
            artist_mbid: None,
        }],
        top_tracks: vec![WrappedTrack {
            name: "T".to_owned(),
            artist_name: "A".to_owned(),
            listen_count: 10,
        }],
        top_albums: vec![WrappedAlbum {
            name: "B".to_owned(),
            artist_name: "A".to_owned(),
            listen_count: 8,
            mbid: None,
        }],
        top_genres: vec![WrappedGenre {
            genre: "rock".to_owned(),
            listen_count: 50,
        }],
        loved_tracks_count: 7,
        total_listens_estimated: 42,
    }
}

fn wrapped_app(api_key: &str) -> Router {
    let mut per_user = HashMap::new();
    per_user.insert("u-1".to_owned(), user_payload());
    let data = FakeWrappedData::new(
        2026,
        vec![WrappedUserSummary {
            id: "u-1".to_owned(),
            display_name: "Ada".to_owned(),
            has_listenbrainz: true,
            email: Some("ada@example.invalid".to_owned()),
        }],
        per_user,
        ServerWrappedResponse {
            year: 2026,
            total_users_tracked: 1,
            total_listens_estimated: 42,
            leaderboard: vec![wrapped::WrappedLeaderboardEntry {
                display_name: "Ada".to_owned(),
                listen_count: 42,
            }],
            top_artist_sitewide: None,
            top_album_sitewide: None,
        },
    );
    wrapped::routes()
        .with_state(WrappedState::new(api_key.to_owned(), Arc::new(data)))
        .into_router()
}

async fn get(
    app: Router,
    uri: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, Vec<(String, String)>, Vec<u8>) {
    let mut builder = Request::builder().uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let response = app
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers: Vec<(String, String)> = response
        .headers()
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_owned()))
        .collect();
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap()
        .to_vec();
    (status, headers, body)
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

// Covers.

/// A release group's cover: a hit serves its bytes and revalidates against
/// a strong, weak, listed or `*` tag, and a tag that does not match gets
/// the bytes again; a miss is a bare 204 and a warming cover a 202, both
/// `no-store`.
#[tokio::test]
async fn release_group_cover_answers() {
    let app = || covers_app(covers_fixture());
    let (status, headers, body) = get(app(), "/api/v3/covers/release-group/rg-1", &[]).await;
    assert_eq!(status, StatusCode::OK, "hit");
    assert_eq!(body, PNG_BYTES, "hit");
    assert_eq!(header(&headers, "content-type"), Some("image/png"), "hit");
    assert_eq!(
        header(&headers, "x-cover-source"),
        Some("cover-art-archive"),
        "hit"
    );
    assert_eq!(
        header(&headers, "cache-control"),
        Some("private, max-age=86400, stale-while-revalidate=604800"),
        "hit"
    );
    let etag = header(&headers, "etag").unwrap().to_owned();
    for candidate in [
        etag.clone(),
        format!("W/{etag}"),
        "*".to_owned(),
        format!("\"other\", {etag}"),
    ] {
        let (status, headers, body) = get(
            app(),
            "/api/v3/covers/release-group/rg-1",
            &[("if-none-match", &candidate)],
        )
        .await;
        assert_eq!(status, StatusCode::NOT_MODIFIED, "candidate {candidate}");
        assert!(body.is_empty(), "candidate {candidate}");
        assert_eq!(
            header(&headers, "etag"),
            Some(etag.as_str()),
            "candidate {candidate}"
        );
    }
    let (status, _, body) = get(
        app(),
        "/api/v3/covers/release-group/rg-1",
        &[("if-none-match", "\"other\"")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "a tag that does not match");
    assert_eq!(body, PNG_BYTES, "a tag that does not match");

    let (status, headers, body) = get(app(), "/api/v3/covers/release-group/unknown", &[]).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "miss");
    assert_eq!(header(&headers, "content-type"), None, "miss");
    assert_eq!(header(&headers, "cache-control"), Some("no-store"), "miss");
    assert!(body.is_empty(), "miss");

    let (status, headers, body) = get(app(), "/api/v3/covers/release-group/rg-warm", &[]).await;
    assert_eq!(status, StatusCode::ACCEPTED, "warming");
    assert!(body.is_empty(), "warming");
    assert_eq!(
        header(&headers, "cache-control"),
        Some("no-store"),
        "warming"
    );
    assert_eq!(
        header(&headers, "x-cover-source"),
        Some("warming"),
        "warming"
    );
}

// Wrapped.

#[tokio::test]
async fn wrapped_trio_shapes_with_valid_key() {
    let key = [("x-wrapped-api-key", WRAPPED_KEY)];
    let (status, _, body) = get(wrapped_app(WRAPPED_KEY), "/api/v3/wrapped/users", &key).await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        json,
        serde_json::json!({"year": 2026, "users": [{
            "id": "u-1",
            "display_name": "Ada",
            "has_listenbrainz": true,
            "email": "ada@example.invalid",
        }]})
    );
    let (status, _, body) = get(wrapped_app(WRAPPED_KEY), "/api/v3/wrapped/user/u-1", &key).await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["user_id"], "u-1");
    assert_eq!(json["has_data"], true);
    assert_eq!(json["top_artists"][0]["name"], "A");
    assert_eq!(json["top_tracks"][0]["artist_name"], "A");
    assert_eq!(json["top_albums"][0]["listen_count"], 8);
    assert_eq!(json["top_genres"][0]["genre"], "rock");
    assert_eq!(json["loved_tracks_count"], 7);
    assert_eq!(json["total_listens_estimated"], 42);
    let (status, _, body) = get(wrapped_app(WRAPPED_KEY), "/api/v3/wrapped/server", &key).await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["year"], 2026);
    assert_eq!(json["total_users_tracked"], 1);
    assert_eq!(json["leaderboard"][0]["display_name"], "Ada");
    assert!(json.get("top_artist_sitewide").is_none());
}

/// The wrapped routes refuse every key but the configured one: absent on
/// every route, any key while none is configured, a padded key (never
/// trimmed) and a wrong one. Each is a 401; an absent key gets no challenge
/// and the fixed envelope, and a wrong one is not echoed.
#[tokio::test]
async fn wrapped_refuses_every_key_but_the_configured_one() {
    for uri in [
        "/api/v3/wrapped/users",
        "/api/v3/wrapped/user/u-1",
        "/api/v3/wrapped/server",
    ] {
        let (status, headers, body) = get(wrapped_app(WRAPPED_KEY), uri, &[]).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "absent: {uri}");
        assert!(
            header(&headers, "www-authenticate").is_none(),
            "absent: {uri}"
        );
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"error": {
                "code": "UNAUTHORIZED",
                "message": "Invalid or missing wrapped API key",
                "details": null,
            }}),
            "absent: {uri}"
        );
    }

    let (status, _, _) = get(wrapped_app(""), "/api/v3/wrapped/users", &[]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "unconfigured, absent");
    let (status, _, _) = get(
        wrapped_app(""),
        "/api/v3/wrapped/server",
        &[("x-wrapped-api-key", "anything")],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "unconfigured, any key");

    for value in [" test-secret-key", "test-secret-key ", " test-secret-key "] {
        let (status, _, _) = get(
            wrapped_app(WRAPPED_KEY),
            "/api/v3/wrapped/users",
            &[("x-wrapped-api-key", value)],
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "padded {value:?}");
    }

    let (status, _, body) = get(
        wrapped_app("expected-dn-secret-marker-9f31"),
        "/api/v3/wrapped/users",
        &[(
            "x-wrapped-api-key",
            "presented-/srv/secrets/droppedneedle.key",
        )],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "wrong");
    let text = String::from_utf8(body).unwrap();
    assert!(!text.contains("dn-secret-marker-9f31"), "{text}");
    assert!(!text.contains("/srv/secrets/droppedneedle.key"), "{text}");
}

// Leaks.

#[tokio::test]
async fn covers_400_carries_only_caller_input() {
    let (status, _, body) = get(
        covers_app(covers_fixture()),
        "/api/v3/covers/release/rel-1?size=%2Fsrv%2Fsecrets%2Fx",
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let text = String::from_utf8(body).unwrap();
    assert!(text.contains("Unsupported size '/srv/secrets/x'"), "{text}");
    assert!(!text.contains("placeholder"), "{text}");
    assert!(!text.contains("cover-art-archive"), "{text}");
}

/// The covers debug route stays out of the mounted covers, version and
/// wrapped routers.
#[tokio::test]
async fn covers_debug_route_stays_out() {
    use droppedneedle_catalog::test_support::FakeReleases;
    use version::{VersionInfo, VersionState};
    let releases = FakeReleases::new(
        VersionInfo::new(
            "1.2.0".to_owned(),
            None,
            droppedneedle_kernel::config::ReleaseChannel::Stable,
        ),
        None,
        Vec::new(),
    );
    let app = covers::routes()
        .with_state(CoversState::new(Arc::new(covers_fixture())))
        .into_router()
        .merge(
            version::routes()
                .with_state(VersionState::new(Arc::new(releases)))
                .into_router(),
        )
        .merge(
            wrapped::routes()
                .with_state(WrappedState::new(
                    WRAPPED_KEY.to_owned(),
                    Arc::new(FakeWrappedData::empty(2026)),
                ))
                .into_router(),
        );
    let (status, _, _) = get(app, "/api/v3/covers/debug/artist/art-1", &[]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
