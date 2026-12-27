//! Federated sign-in end to end: OIDC, Jellyfin and Plex logins and
//! Last.fm linking run through the real app against local mock providers.
//! Also the pieces v2 import relies on: username derivation, dead sessions
//! after import, and imported app passwords.

use crate::common::Probe;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router, extract::Path, extract::Query, extract::State};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use droppedneedle_auth::federated::jellyfin_login::emby_auth_header;
use droppedneedle_auth::federated::oidc::{
    AuthorizeParams, OidcConfig, RawClaims, authorize_url, form_query, nonce_for, normalise_claims,
    pkce_challenge,
};
use droppedneedle_auth::federated::password_import::SESSIONS_SURVIVE_IMPORT;
use droppedneedle_auth::federated::plex::plex_auth_url;
use droppedneedle_auth::federated::users::{
    FederatedProfile, derive_username, find_or_create_federated_user, slugify, username_base,
};
use droppedneedle_auth::prod::{StoredPassword, Verdict};
use droppedneedle_auth::routes::federated::SETUP_CODE_REQUIRED;
use droppedneedle_auth::session::one_time_code::OneTimeCode;
use droppedneedle_auth::session::tokens;
use droppedneedle_auth::users::roles::Role;
use droppedneedle_kernel::runtime_config::Secret;
use droppedneedle_kernel::runtime_config::secret_sections::{
    JellyfinConnection, LastFmSettings, OidcConnection, PlexConnection,
};
use droppedneedle_kernel::runtime_config::sections::{LibraryMode, NewAccounts, PublicAddress};
use droppedneedle_media::playback::sqlite::PlaybackStore;
use ring::rand::SystemRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair, RsaPublicKeyComponents};
use serde_json::{Value, json};

use crate::auth_e2e::{E2e, call, call_once};
use crate::common::auth::AuthRig;

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Serve `build(base_url)` on a loopback port and return the base URL. The
/// task ends with the test runtime.
async fn serve(build: impl FnOnce(String) -> Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("mock binds");
    let base = format!("http://{}", listener.local_addr().expect("mock address"));
    let router = build(base.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    base
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

/// One query parameter from a URL, form-decoded.
fn url_param(url: &str, key: &str) -> Option<String> {
    let query = url.split_once('?')?.1;
    query.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        (name == key).then(|| form_decode(value))?
    })
}

fn form_decode(encoded: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(encoded.len());
    let mut chars = encoded.chars();
    while let Some(c) = chars.next() {
        match c {
            '+' => bytes.push(b' '),
            '%' => {
                let hi = chars.next()?.to_digit(16)?;
                let lo = chars.next()?.to_digit(16)?;
                bytes.push((hi * 16 + lo) as u8);
            }
            c => bytes.extend_from_slice(c.encode_utf8(&mut [0u8; 4]).as_bytes()),
        }
    }
    String::from_utf8(bytes).ok()
}

/// The caller's linked media accounts, as `service -> username`.
async fn linked_accounts(app: Router, token: &str) -> HashMap<String, String> {
    let (status, body, _) = call(
        app,
        "GET",
        "/api/v3/me/connections",
        &[("authorization", &bearer(token))],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["connections"]
        .as_array()
        .expect("connections list")
        .iter()
        .map(|link| {
            (
                link["service"].as_str().unwrap_or("").to_owned(),
                link["username"].as_str().unwrap_or("").to_owned(),
            )
        })
        .collect()
}

async fn providers(app: Router) -> Value {
    let (status, body, _) = call(app, "GET", "/api/v3/auth/providers", &[], None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// The row count of one `SELECT COUNT(*)` statement.
fn row_count(e2e: &E2e, sql: &str) -> i64 {
    e2e.db().one(sql, [])
}

// ---------------------------------------------------------------------------
// OIDC against a mock provider with a real RSA key set
// ---------------------------------------------------------------------------

/// 2048-bit RSA test key (PKCS#1 DER). Test-only; signs the mock's tokens.
const TEST_RSA_KEY: &str = "\
MIIEpAIBAAKCAQEAsqwG5uoQ37JaUkuLm9qdf8BxTMVRb40BV1bTI4h/vwu65yLEvVp7XXNAmD2M2MRg6ymmuyNzly8LWwrj\
LwZ8Z7f+Mx0dNeepbI5bgb6PZLdVXmYYZ2A2McSEnY9VFggnwpQ1ARXH2aWxmXKW4w9Xfug5P/Ka9ncPEk+mLIc25N2Z+aDv\
iIGvsPlYLPasxllR2EOx1MbokOQDAV07CWjkk6Hj63LqYqYfdcZzdTptwrIbVp7yD04oNEESTSduKJQegqAgVy2/W74lQDmk\
6W7QFj2SVbIGPx2pEeYrvRhfxAHqSTifldKDtIkA2V3NxuqxBr66Y6CvR9YXUee9dRrQ0QIDAQABAoIBADeGrLJwhYPvepBe\
t+lcnFvKY6uXGsLPEF6jNgSx8/lcXN5d+MRb7UDSg32Mi0wGY5RRomZAEzklvqKxlH7Vxi25iX87CgvpjcaVyyxcG1YSf65R\
jj36MX1v9EK++5NYP3sB8iL/MNeb3cCxUuEHsIpZAwmzjKMRxxZKuHrYHqArE7D2+FoqeTHVW02oJotUQLl8o7zdSGtjj0qI\
GTtJ6oWkIODD5AUZ/JVpzWnMJwijN2QGsMp1AgIpUEmZ2PW/e++guI0gk8qUloP2BuQoPftvNrVikgK4SN08TpUldmrIw9UF\
SSpK6VK6RzIf5uL35IsML0S1xcz0cq4Jlobyyp0CgYEA+KJuNstpA3yIWIEECxT9ur5Sg3SR1dhD6qfcsOu9vVapVH+jF8mb\
LlNUxZyaOn/uL2BvoxG/SRwWc4gsyd8yhgCOg8uu46ISTubzEf9kBLS8GWqZA36fAPb2TmTMi4rGhe/iNNpT3jfuZDQaLDV9\
J+p+HerH8D1/UUd+2qjxs28CgYEAt/cFjlP0uER/g7zZDOp5t+KuwwousmgH7AdoIf/DpAhCbH4D4AJpWrMTInUE5Tufbrrr\
Vfbvw0ODnj4btGSgQgePQ9uCqvd+v/SwXAJMoYdsznhsiqxa3UeUxt1+OZrX4p+WENd5HulFYUzzYCveyqXQltRp9ByS72NC\
VCDsn78CgYBxuhKBu88gCiFvoivQSdy5Q38IpBRk5VRDjF61Ck+ywGYZwXw/UDdMHE/FSBl/sq6nOww1YdPGRDO8ysf52r8I\
bk7B2DP56VNIhfke/Vupj2YOliTBZXSjg1MsjozFM0gVUaF9nXQJTDod2XszR5Ak5uyjEJY9vFN1QSe0KtzLvwKBgQC3ZG1I\
fs+mZrrL5JZoNtOSikt4Kg11UxoapSOdSTCKtKUrLNDGHwFSJtT7c7amozKEG5kBwMMyYHq0ZOwPgIT2bjzXA9yWfVYBHHg3\
sR8dpDjG9+wUrk+C6poZSbNMz91JkZfzQCsBssC0iBbTF8jpMjXoNudNMLMWLFhyL8RUVwKBgQDMOmJyKPDRoMWWuDL7p6yB\
Qoa2ZE1vMWCcq2SepFdToPqO+PYLByDzeTHfVJIC78hUsjW5q/4UhHWX//jEgSqzk1dbjZenSBs6wCJXVR2NORniyvQf5DK5\
vBZYBrJDsPJ3BZfYCwwOMiKm4tvioD30TmVjtVMpouiW6BjT0AjFnA==";

const OIDC_CODE: &str = "auth-code-1";
const OIDC_CLIENT: &str = "droppedneedle";
const OIDC_SECRET: &str = "oidc-client-secret";

struct OidcMock {
    issuer: String,
    key: RsaKeyPair,
    /// Nonce the next token must carry (set by the test from the
    /// authorize URL, the way a browser would carry it).
    nonce: Mutex<String>,
    /// Form bodies the token endpoint received.
    token_requests: Mutex<Vec<HashMap<String, String>>>,
}

impl OidcMock {
    fn id_token(&self) -> String {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs();
        let header = json!({"alg": "RS256", "kid": "k1", "typ": "JWT"});
        let claims = json!({
            "iss": self.issuer, "aud": OIDC_CLIENT, "sub": "oidc-sub-1",
            "exp": now + 300, "iat": now,
            "nonce": self.nonce.lock().expect("nonce").clone(),
        });
        let signing_input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let mut signature = vec![0u8; self.key.public().modulus_len()];
        self.key
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                signing_input.as_bytes(),
                &mut signature,
            )
            .expect("mock signs");
        format!("{signing_input}.{}", URL_SAFE_NO_PAD.encode(signature))
    }
}

fn oidc_router(mock: Arc<OidcMock>) -> Router {
    async fn discovery(State(mock): State<Arc<OidcMock>>) -> Json<Value> {
        let base = &mock.issuer;
        Json(json!({
            "issuer": base,
            "authorization_endpoint": format!("{base}/authorize"),
            "token_endpoint": format!("{base}/token"),
            "userinfo_endpoint": format!("{base}/userinfo"),
            "jwks_uri": format!("{base}/jwks"),
            "id_token_signing_alg_values_supported": ["RS256"],
        }))
    }
    async fn jwks(State(mock): State<Arc<OidcMock>>) -> Json<Value> {
        let public = RsaPublicKeyComponents::<Vec<u8>>::from(mock.key.public());
        Json(json!({"keys": [
            // A key of another type first: it must not hide the real one.
            {"kty": "oct", "kid": "other"},
            {"kty": "RSA", "kid": "k1", "alg": "RS256", "use": "sig",
             "n": URL_SAFE_NO_PAD.encode(&public.n), "e": URL_SAFE_NO_PAD.encode(&public.e)},
        ]}))
    }
    async fn token(
        State(mock): State<Arc<OidcMock>>,
        body: String,
    ) -> Result<Json<Value>, StatusCode> {
        let form: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
            .into_owned()
            .collect();
        let ok = form.get("code").map(String::as_str) == Some(OIDC_CODE);
        mock.token_requests.lock().expect("log").push(form);
        if !ok {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(Json(json!({
            "access_token": "oidc-access-1", "token_type": "Bearer",
            "refresh_token": "oidc-refresh-1", "id_token": mock.id_token(),
        })))
    }
    async fn userinfo(headers: HeaderMap) -> Result<Json<Value>, StatusCode> {
        if headers.get("authorization").and_then(|v| v.to_str().ok())
            != Some("Bearer oidc-access-1")
        {
            return Err(StatusCode::UNAUTHORIZED);
        }
        Ok(Json(json!({
            "sub": "oidc-sub-1", "email": "Jane.Doe@Example.com", "email_verified": true,
            "name": "Jane Doe", "picture": "https://idp.test/jane.png",
        })))
    }
    Router::new()
        .route("/.well-known/openid-configuration", get(discovery))
        .route("/jwks", get(jwks))
        .route("/token", post(token))
        .route("/userinfo", get(userinfo))
        .with_state(mock)
}

/// Serve an OIDC mock with a fresh RSA key and return its issuer and mock.
async fn oidc_mock() -> (String, Arc<OidcMock>) {
    let key = RsaKeyPair::from_der(
        &base64::engine::general_purpose::STANDARD
            .decode(TEST_RSA_KEY)
            .expect("fixture decodes"),
    )
    .expect("fixture key loads");
    let slot: Arc<Mutex<Option<Arc<OidcMock>>>> = Arc::new(Mutex::new(None));
    let build_slot = slot.clone();
    let issuer = serve(move |issuer| {
        let mock = Arc::new(OidcMock {
            issuer,
            key,
            nonce: Mutex::new(String::new()),
            token_requests: Mutex::new(Vec::new()),
        });
        *build_slot.lock().expect("slot") = Some(mock.clone());
        oidc_router(mock)
    })
    .await;
    let mock = slot.lock().expect("slot").clone().expect("mock built");
    (issuer, mock)
}

/// One started login as the browser holds it.
struct StartedLogin {
    url: String,
    state: String,
    /// The `name=value` state cookie the authorize answer set.
    cookie: String,
    /// Every `Set-Cookie` value of the authorize answer, in order.
    set_cookies: Vec<String>,
}

/// Every `Set-Cookie` value of an answer, in order.
fn set_cookies(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all("set-cookie")
        .iter()
        .map(|value| value.to_str().expect("ascii").to_owned())
        .collect()
}

/// Start a login and play the browser at the provider: hand the nonce to
/// the mock the way the redirect would.
async fn start_oidc(app: &Router, mock: &OidcMock) -> StartedLogin {
    start_oidc_from(app, mock, &[]).await
}

/// [`start_oidc`] with the browser's request headers.
async fn start_oidc_from(app: &Router, mock: &OidcMock, sent: &[(&str, &str)]) -> StartedLogin {
    let (status, body, headers) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/oidc/authorize",
        sent,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let url = body["authorize_url"]
        .as_str()
        .expect("authorize url")
        .to_owned();
    assert!(
        url.starts_with(&format!("{}/authorize?", mock.issuer)),
        "{url}"
    );
    *mock.nonce.lock().expect("nonce") = url_param(&url, "nonce").expect("nonce in url");
    let set_cookie = headers["set-cookie"].to_str().expect("ascii");
    assert!(set_cookie.contains("HttpOnly") && set_cookie.contains("SameSite=Lax"));
    StartedLogin {
        state: url_param(&url, "state").expect("state in url"),
        cookie: set_cookie
            .split(';')
            .next()
            .expect("cookie pair")
            .to_owned(),
        set_cookies: set_cookies(&headers),
        url,
    }
}

/// Land on the callback at `path`, with or without the state cookie.
async fn land(
    app: &Router,
    path: &str,
    login: &StartedLogin,
    with_cookie: bool,
) -> (StatusCode, HeaderMap) {
    let cookie = [("cookie", login.cookie.as_str())];
    let headers: &[(&str, &str)] = if with_cookie { &cookie } else { &[] };
    let (status, _, response_headers) = call(
        app.clone(),
        "GET",
        &format!(
            "{path}?{}",
            form_query(&[("code", OIDC_CODE), ("state", &login.state)])
        ),
        headers,
        None,
    )
    .await;
    (status, response_headers)
}

/// A return that did not sign in: a `no-store` 302 to the sign-in page
/// carrying only its reason, with no cookie set or cleared, so no session.
fn assert_sent_to_sign_in(status: StatusCode, headers: &HeaderMap, reason: &str) {
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(
        headers["location"].to_str().expect("ascii"),
        format!("/login?local&reason={reason}")
    );
    assert_eq!(headers["cache-control"], "no-store");
    assert!(headers.get("set-cookie").is_none(), "{headers:?}");
}

#[tokio::test]
async fn oidc_sign_in_verifies_the_id_token_and_creates_the_first_admin() {
    let e2e = E2e::open("oidc").await;
    let key = RsaKeyPair::from_der(
        &base64::engine::general_purpose::STANDARD
            .decode(TEST_RSA_KEY)
            .expect("fixture decodes"),
    )
    .expect("fixture key loads");
    let mock_slot: Arc<Mutex<Option<Arc<OidcMock>>>> = Arc::new(Mutex::new(None));
    let slot = mock_slot.clone();
    let issuer = serve(move |issuer| {
        let mock = Arc::new(OidcMock {
            issuer,
            key,
            nonce: Mutex::new(String::new()),
            token_requests: Mutex::new(Vec::new()),
        });
        *slot.lock().expect("slot") = Some(mock.clone());
        oidc_router(mock)
    })
    .await;
    let mock = mock_slot.lock().expect("slot").clone().expect("mock built");
    let oidc_at = |issuer: &str| OidcConnection {
        enabled: true,
        issuer: issuer.to_owned(),
        client_id: OIDC_CLIENT.to_owned(),
        client_secret: Secret::new(OIDC_SECRET),
        scopes: "openid email profile".to_owned(),
        redirect_uri: "http://e2e.test/api/v3/auth/oidc/callback".to_owned(),
        auto_redirect: false,
        ..OidcConnection::default()
    };
    e2e.store
        .save_secret_blocking(oidc_at(&issuer))
        .expect("oidc settings save");
    assert_eq!(providers(e2e.router()).await["oidc"], true);
    assert_eq!(providers(e2e.router()).await["oidc_auto_redirect"], false);

    // One app throughout: the one-time exchange codes live in its memory.
    let app = e2e.router_with_fresh_buckets();
    let login = start_oidc(&app, &mock).await;
    // Unmarked: the plain name, then a marked clear of the `__Secure-` one.
    let sent = &login.set_cookies;
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(
        sent[0].starts_with("droppedneedle_oidc_state=") && !sent[0].contains("Secure"),
        "{sent:?}"
    );
    assert!(
        sent[1].starts_with("__Secure-droppedneedle_oidc_state=; ")
            && sent[1].contains("Max-Age=0")
            && sent[1].contains("; Secure; "),
        "{sent:?}"
    );
    // A callback in a browser that did not start the login is refused.
    let (status, headers) = land(&app, "/api/v3/auth/oidc/callback", &login, false).await;
    assert_sent_to_sign_in(status, &headers, "failed");
    // A provider's refusal is read only to tell a cancel from a failure.
    let cookie = [("cookie", login.cookie.as_str())];
    for (error, reason) in [("access_denied", "cancelled"), ("server_error", "failed")] {
        let (status, _, headers) = call(
            app.clone(),
            "GET",
            &format!(
                "/api/v3/auth/oidc/callback?{}",
                form_query(&[
                    ("code", OIDC_CODE),
                    ("error", error),
                    ("error_description", "https://idp.test/oops"),
                    ("state", &login.state),
                ])
            ),
            &cookie,
            None,
        )
        .await;
        assert_sent_to_sign_in(status, &headers, reason);
    }
    let (status, headers) = land(&app, "/api/v3/auth/oidc/callback", &login, true).await;
    assert_eq!(status, StatusCode::FOUND);
    let url = login.url.clone();
    let location = headers["location"].to_str().expect("ascii");
    let exchange_code = location
        .strip_prefix("/auth/callback?code=")
        .expect("relative SPA callback");

    // The code exchange proved the PKCE verifier and sent the secret.
    {
        let requests = mock.token_requests.lock().expect("log");
        let form = requests.last().expect("token request");
        let verifier = form.get("code_verifier").expect("verifier sent");
        assert_eq!(
            Some(pkce_challenge(verifier)),
            url_param(&url, "code_challenge")
        );
        assert_eq!(
            form.get("client_secret").map(String::as_str),
            Some(OIDC_SECRET)
        );
        assert_eq!(
            form.get("grant_type").map(String::as_str),
            Some("authorization_code")
        );
    }

    let (status, body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/oidc/exchange",
        &[],
        Some(json!({"code": exchange_code, "transport": "bearer"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let token = body["token"].as_str().expect("bearer token").to_owned();
    let user = &body["user"];
    assert_eq!(user["role"], "admin", "first account is the admin: {body}");
    assert_eq!(user["email"], "jane.doe@example.com");
    assert_eq!(user["username"], "jane.doe");
    assert_eq!(user["providers"], json!(["oidc"]));
    let (status, _, _) = call(
        app.clone(),
        "GET",
        "/api/v3/me",
        &[("authorization", &bearer(&token))],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // The exchange code is single use.
    let (status, _, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/oidc/exchange",
        &[],
        Some(json!({"code": exchange_code, "transport": "bearer"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // A consumed state cannot be replayed.
    let (status, headers) = land(&app, "/api/v3/auth/oidc/callback", &login, true).await;
    assert_sent_to_sign_in(status, &headers, "failed");

    // A token minted for another login's nonce is refused.
    let other = start_oidc(&app, &mock).await;
    *mock.nonce.lock().expect("nonce") = "nonce-from-another-login".to_owned();
    let (status, headers) = land(&app, "/api/v3/auth/oidc/callback", &other, true).await;
    assert_sent_to_sign_in(status, &headers, "failed");

    // From a stated https address the state cookie is marked, so it goes
    // by the `__Secure-` name; the callback clears both names.
    e2e.store
        .save_blocking(PublicAddress {
            origins: vec!["https://e2e.test".to_owned()],
        })
        .expect("public address saves");
    let marked = start_oidc_from(&app, &mock, &[("origin", "https://e2e.test")]).await;
    assert_eq!(marked.set_cookies.len(), 1, "{:?}", marked.set_cookies);
    assert!(
        marked
            .cookie
            .starts_with("__Secure-droppedneedle_oidc_state=")
            && marked.set_cookies[0].contains("; Secure; "),
        "{:?}",
        marked.set_cookies
    );
    let (status, headers) = land(&app, "/api/v3/auth/oidc/callback", &marked, true).await;
    assert_eq!(status, StatusCode::FOUND);
    let cleared = set_cookies(&headers);
    assert_eq!(cleared.len(), 2, "{cleared:?}");
    assert!(
        cleared
            .iter()
            .any(|value| value.starts_with("droppedneedle_oidc_state=; ")
                && value.contains("Max-Age=0")
                && !value.contains("Secure")),
        "{cleared:?}"
    );
    assert!(
        cleared.iter().any(
            |value| value.starts_with("__Secure-droppedneedle_oidc_state=; ")
                && value.contains("Max-Age=0")
                && value.contains("; Secure; ")
        ),
        "{cleared:?}"
    );

    // Single sign-on switched off mid-login is a try-later, not a server error.
    let unreachable = start_oidc(&app, &mock).await;
    e2e.store
        .save_secret_blocking(OidcConnection {
            enabled: false,
            ..oidc_at(&issuer)
        })
        .expect("oidc settings save");
    let (status, headers) = land(&app, "/api/v3/auth/oidc/callback", &unreachable, true).await;
    assert_sent_to_sign_in(status, &headers, "unavailable");
}

/// While the boot setup code is required, single sign-on cannot create the
/// first admin: authorize refuses before discovery, and a callback already
/// in flight lands back on the sign-in page. After setup it signs in a
/// plain user.
#[tokio::test]
async fn oidc_cannot_become_first_admin_while_setup_code_is_required() {
    let code = OneTimeCode::mint().expect("setup code");
    let typed = code.spaced();
    let e2e = E2e::open("oidc-setup-code").await.with_setup_code(code);
    let (issuer, mock) = oidc_mock().await;
    e2e.store
        .save_secret_blocking(OidcConnection {
            enabled: true,
            issuer,
            client_id: OIDC_CLIENT.to_owned(),
            client_secret: Secret::new(OIDC_SECRET),
            scopes: "openid email profile".to_owned(),
            redirect_uri: "http://e2e.test/api/v3/auth/oidc/callback".to_owned(),
            auto_redirect: false,
            ..OidcConnection::default()
        })
        .expect("oidc settings save");
    let app = e2e.router_with_fresh_buckets();

    // The start is refused before discovery or a state row.
    let (status, body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/oidc/authorize",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["message"], json!(SETUP_CODE_REQUIRED));

    // A callback already in flight cannot slip past the guard either: its
    // typed code proves the login, but no first admin comes of it.
    let verifier = "setup-code-verifier";
    e2e.bundle()
        .oidc_states
        .store_state("setup-code-state", verifier)
        .await
        .expect("state row seeds");
    *mock.nonce.lock().expect("nonce") = nonce_for(verifier);
    let cookie = format!(
        "droppedneedle_oidc_state={}",
        tokens::hash_token("setup-code-state")
    );
    let (status, _, headers) = call(
        app.clone(),
        "GET",
        &format!(
            "/api/v3/auth/oidc/callback?{}",
            form_query(&[("code", OIDC_CODE), ("state", "setup-code-state")])
        ),
        &[("cookie", cookie.as_str())],
        None,
    )
    .await;
    assert_sent_to_sign_in(status, &headers, "setup_required");
    assert_eq!(row_count(&e2e, "SELECT COUNT(*) FROM auth_users"), 0);

    // Setup with the logged code takes the server, and then single sign-on
    // is a plain second account.
    let (status, body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/setup",
        &[],
        Some(json!({
            "username": "owner",
            "password": "a long fresh password",
            "code": typed,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let login = start_oidc(&app, &mock).await;
    let (status, headers) = land(&app, "/api/v3/auth/oidc/callback", &login, true).await;
    assert_eq!(status, StatusCode::FOUND);
    let exchange_code = headers["location"]
        .to_str()
        .expect("ascii")
        .strip_prefix("/auth/callback?code=")
        .expect("relative SPA callback")
        .to_owned();
    let (status, body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/oidc/exchange",
        &[],
        Some(json!({"code": exchange_code, "transport": "bearer"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["user"]["role"], "user", "{body}");
}

/// The login page goes straight to single sign-on only when the admin asks
/// for it and single sign-on is on and set up; off by default.
#[tokio::test]
async fn the_login_page_goes_straight_to_sso_only_when_asked_and_set_up() {
    let e2e = E2e::open("oidc-auto-redirect").await;
    let answer = providers(e2e.router()).await;
    assert_eq!(
        (answer["oidc"].clone(), answer["oidc_auto_redirect"].clone()),
        (json!(false), json!(false)),
        "off by default"
    );
    let connection = |enabled: bool, auto_redirect: bool| OidcConnection {
        enabled,
        issuer: "https://sso.example.test".to_owned(),
        client_id: OIDC_CLIENT.to_owned(),
        client_secret: Secret::new(OIDC_SECRET),
        scopes: "openid email profile".to_owned(),
        redirect_uri: "http://e2e.test/api/v3/auth/oidc/callback".to_owned(),
        auto_redirect,
        ..OidcConnection::default()
    };
    for (enabled, auto_redirect, expected) in [
        (false, true, false),
        (true, false, false),
        (true, true, true),
    ] {
        e2e.store
            .save_secret_blocking(connection(enabled, auto_redirect))
            .expect("oidc settings save");
        let answer = providers(e2e.router()).await;
        assert_eq!(answer["oidc"], json!(enabled));
        assert_eq!(
            answer["oidc_auto_redirect"],
            json!(expected),
            "enabled={enabled} auto_redirect={auto_redirect}"
        );
        assert_eq!(answer["local"], json!(true), "the form stays reachable");
    }

    // Custom SSO sign-in button and intro text: saved through PUT /api/v3/settings/oidc,
    // published on GET /api/v3/auth/providers only while OIDC is enabled and non-blank,
    // and validated against control characters and length limits.
    let app = e2e.router();
    let (status, body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/setup",
        &[],
        Some(json!({
            "username": "owner",
            "password": "correct horse battery staple",
            "display_name": "Owner",
            "transport": "bearer",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let admin_token = body["token"].as_str().expect("admin bearer token");
    let auth = bearer(admin_token);
    let put_oidc = |enabled: bool, label: &str, description: &str| {
        let app = app.clone();
        let auth = auth.clone();
        let label = label.to_owned();
        let description = description.to_owned();
        async move {
            call(
                app,
                "PUT",
                "/api/v3/settings/oidc",
                &[("authorization", auth.as_str())],
                Some(json!({
                    "enabled": enabled,
                    "issuer": "https://sso.example.test",
                    "client_id": OIDC_CLIENT,
                    "client_secret": OIDC_SECRET,
                    "scopes": "openid email profile",
                    "redirect_uri": "http://e2e.test/api/v3/auth/oidc/callback",
                    "auto_redirect": false,
                    "login_button_label": label,
                    "login_description": description,
                })),
            )
            .await
        }
    };

    // Enabled + custom copy -> trimmed in echo and published on /auth/providers.
    let (status, body, _) = put_oidc(
        true,
        "  Sign in with Authentik  ",
        "  Use your family account to listen.  ",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["login_button_label"], json!("Sign in with Authentik"));
    assert_eq!(
        body["login_description"],
        json!("Use your family account to listen.")
    );
    let answer = providers(e2e.router()).await;
    assert_eq!(answer["oidc"], json!(true));
    assert_eq!(answer["oidc_button_label"], json!("Sign in with Authentik"));
    assert_eq!(
        answer["oidc_login_description"],
        json!("Use your family account to listen.")
    );

    // Disabled + custom copy -> omitted from /auth/providers so org/IdP names do not leak.
    let (status, body, _) = put_oidc(
        false,
        "Sign in with Authentik",
        "Use your family account to listen.",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let answer = providers(e2e.router()).await;
    assert_eq!(answer["oidc"], json!(false));
    assert!(
        answer.get("oidc_button_label").is_none(),
        "disabled OIDC must omit custom button label: {answer}"
    );
    assert!(
        answer.get("oidc_login_description").is_none(),
        "disabled OIDC must omit custom intro text: {answer}"
    );

    // Enabled + blank/whitespace -> omitted from /auth/providers.
    let (status, body, _) = put_oidc(true, "   ", "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["login_button_label"], json!(""));
    assert_eq!(body["login_description"], json!(""));
    let answer = providers(e2e.router()).await;
    assert_eq!(answer["oidc"], json!(true));
    assert!(
        answer.get("oidc_button_label").is_none(),
        "blank button label must be omitted: {answer}"
    );
    assert!(
        answer.get("oidc_login_description").is_none(),
        "blank intro text must be omitted: {answer}"
    );

    // Exact Unicode character-count boundaries succeed.
    let max_label = "é".repeat(60);
    let max_description = "é".repeat(200);
    let (status, body, _) = put_oidc(true, &max_label, &max_description).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["login_button_label"], json!(max_label));
    assert_eq!(body["login_description"], json!(max_description));

    // Control characters and over-length values are rejected with typed field errors.
    for (label, description, expected_field) in [
        ("Sign in\nnow", "", "login_button_label"),
        ("Sign in\u{0007}", "", "login_button_label"),
        (&"a".repeat(61), "", "login_button_label"),
        ("", "Line 1\nLine 2", "login_description"),
        ("", "Bad\u{0000}char", "login_description"),
        ("", &"b".repeat(201), "login_description"),
    ] {
        let (status, body, _) = put_oidc(true, label, description).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "expected 400 for {expected_field}: {body}"
        );
        assert_eq!(
            body["error"]["details"]["field"],
            json!(expected_field),
            "{body}"
        );
    }

    // Stored drift (control chars, surrounding whitespace, over-length) heals on normalize.
    use droppedneedle_kernel::runtime_config::Section as _;
    let mut dirty = OidcConnection {
        login_button_label: format!("  \u{0007}{}  ", "x".repeat(70)),
        login_description: format!("  hi\n{}  ", "y".repeat(210)),
        ..OidcConnection::default()
    };
    dirty.normalize();
    assert_eq!(dirty.login_button_label, "x".repeat(60));
    assert_eq!(dirty.login_description, format!("hi{}", "y".repeat(198)));
}

#[derive(Clone)]
struct RoleMockScript {
    sub: String,
    email: Option<String>,
    email_verified: bool,
    name: String,
    access_token: String,
    id_token_extra: serde_json::Map<String, Value>,
    userinfo_status: StatusCode,
    userinfo_body: Value,
}

impl RoleMockScript {
    fn for_user(sub: &str, email: &str, name: &str) -> Self {
        Self {
            sub: sub.to_owned(),
            email: Some(email.to_owned()),
            email_verified: true,
            name: name.to_owned(),
            access_token: "oidc-access-role".to_owned(),
            id_token_extra: serde_json::Map::new(),
            userinfo_status: StatusCode::OK,
            userinfo_body: json!({
                "sub": sub,
                "email": email,
                "email_verified": true,
                "name": name,
            }),
        }
    }
}

struct RoleOidcMock {
    issuer: String,
    key: RsaKeyPair,
    advertise_userinfo: bool,
    nonce: Mutex<String>,
    script: Mutex<RoleMockScript>,
}

impl RoleOidcMock {
    fn id_token(&self) -> String {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs();
        let script = self.script.lock().expect("script").clone();
        let header = json!({"alg": "RS256", "kid": "k1", "typ": "JWT"});
        let mut claims = serde_json::Map::new();
        claims.insert("iss".to_owned(), json!(self.issuer));
        claims.insert("aud".to_owned(), json!(OIDC_CLIENT));
        claims.insert("sub".to_owned(), json!(script.sub));
        claims.insert("exp".to_owned(), json!(now + 300));
        claims.insert("iat".to_owned(), json!(now));
        claims.insert(
            "nonce".to_owned(),
            json!(self.nonce.lock().expect("nonce").clone()),
        );
        if let Some(email) = script.email {
            claims.insert("email".to_owned(), json!(email));
            claims.insert("email_verified".to_owned(), json!(script.email_verified));
        }
        claims.insert("name".to_owned(), json!(script.name));
        for (k, v) in script.id_token_extra {
            claims.insert(k, v);
        }
        let signing_input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(Value::Object(claims).to_string())
        );
        let mut signature = vec![0u8; self.key.public().modulus_len()];
        self.key
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                signing_input.as_bytes(),
                &mut signature,
            )
            .expect("mock signs");
        format!("{signing_input}.{}", URL_SAFE_NO_PAD.encode(signature))
    }
}

async fn role_oidc_mock(advertise_userinfo: bool) -> (String, Arc<RoleOidcMock>) {
    async fn discovery(State(mock): State<Arc<RoleOidcMock>>) -> Json<Value> {
        let base = &mock.issuer;
        let mut doc = json!({
            "issuer": base,
            "authorization_endpoint": format!("{base}/authorize"),
            "token_endpoint": format!("{base}/token"),
            "jwks_uri": format!("{base}/jwks"),
            "id_token_signing_alg_values_supported": ["RS256"],
        });
        if mock.advertise_userinfo {
            doc["userinfo_endpoint"] = json!(format!("{base}/userinfo"));
        }
        Json(doc)
    }
    async fn jwks(State(mock): State<Arc<RoleOidcMock>>) -> Json<Value> {
        let public = RsaPublicKeyComponents::<Vec<u8>>::from(mock.key.public());
        Json(json!({"keys": [
            {"kty": "RSA", "kid": "k1", "alg": "RS256", "use": "sig",
             "n": URL_SAFE_NO_PAD.encode(&public.n), "e": URL_SAFE_NO_PAD.encode(&public.e)},
        ]}))
    }
    async fn token(State(mock): State<Arc<RoleOidcMock>>) -> Json<Value> {
        let access_token = mock.script.lock().expect("script").access_token.clone();
        Json(json!({
            "access_token": access_token,
            "token_type": "Bearer",
            "refresh_token": "oidc-refresh-role",
            "id_token": mock.id_token(),
        }))
    }
    async fn userinfo(State(mock): State<Arc<RoleOidcMock>>) -> (StatusCode, Json<Value>) {
        let script = mock.script.lock().expect("script").clone();
        (script.userinfo_status, Json(script.userinfo_body))
    }
    let key = RsaKeyPair::from_der(
        &base64::engine::general_purpose::STANDARD
            .decode(TEST_RSA_KEY)
            .expect("fixture decodes"),
    )
    .expect("fixture key loads");
    let slot: Arc<Mutex<Option<Arc<RoleOidcMock>>>> = Arc::new(Mutex::new(None));
    let build_slot = slot.clone();
    let issuer = serve(move |issuer| {
        let mock = Arc::new(RoleOidcMock {
            issuer,
            key,
            advertise_userinfo,
            nonce: Mutex::new(String::new()),
            script: Mutex::new(RoleMockScript::for_user(
                "sub-init",
                "init@example.com",
                "Init",
            )),
        });
        *build_slot.lock().expect("slot") = Some(mock.clone());
        Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/jwks", get(jwks))
            .route("/token", post(token))
            .route("/userinfo", get(userinfo))
            .with_state(mock)
    })
    .await;
    let mock = slot.lock().expect("slot").clone().expect("mock built");
    (issuer, mock)
}

async fn oidc_role_login_raw(
    app: &Router,
    mock: &RoleOidcMock,
    script: RoleMockScript,
) -> (StatusCode, HeaderMap) {
    *mock.script.lock().expect("script") = script;
    let (status, body, headers) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/oidc/authorize",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let url = body["authorize_url"]
        .as_str()
        .expect("authorize url")
        .to_owned();
    *mock.nonce.lock().expect("nonce") = url_param(&url, "nonce").expect("nonce in url");
    let set_cookie = headers["set-cookie"].to_str().expect("ascii");
    let login = StartedLogin {
        state: url_param(&url, "state").expect("state in url"),
        cookie: set_cookie
            .split(';')
            .next()
            .expect("cookie pair")
            .to_owned(),
        set_cookies: set_cookies(&headers),
        url,
    };
    land(app, "/api/v3/auth/oidc/callback", &login, true).await
}

async fn oidc_role_login(app: &Router, mock: &RoleOidcMock, script: RoleMockScript) -> Value {
    let (status, headers) = oidc_role_login_raw(app, mock, script).await;
    assert_eq!(status, StatusCode::FOUND, "{headers:?}");
    let location = headers["location"].to_str().expect("ascii");
    let exchange_code = location
        .strip_prefix("/auth/callback?code=")
        .unwrap_or_else(|| panic!("expected SPA callback redirect, got {location}"));
    let (status, body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/oidc/exchange",
        &[],
        Some(json!({"code": exchange_code, "transport": "bearer"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// End-to-end OIDC role mapping journey: claim extraction (flat array, nested
/// Keycloak path, Zitadel object keys, single string), precedence, first-user
/// bootstrap, verified-email auto-link safety, continuous sync + unconfigured
/// tier guards + last-admin protection + API key revocation + live event notice,
/// fail-closed userinfo, and settings validation without leaking to `/providers`.
#[tokio::test]
async fn oidc_role_mapping_enforces_claims_sync_guards_and_fail_closed_userinfo() {
    use droppedneedle::create_app;
    use droppedneedle_kernel::events::LibraryChangeReason;

    let e2e = E2e::open("oidc-role-map").await;
    let (issuer, mock) = role_oidc_mock(true).await;

    let state = e2e.state();
    let events = state.events.clone();
    let limits = Arc::clone(&state.auth.limits);
    let app = create_app(state).layer(axum::middleware::from_fn(
        move |request: axum::extract::Request, next: axum::middleware::Next| {
            limits.reset();
            next.run(request)
        },
    ));

    let save_oidc_json = |admin_auth: &str, payload: Value| {
        let app = app.clone();
        let auth = admin_auth.to_owned();
        async move {
            call(
                app,
                "PUT",
                "/api/v3/settings/oidc",
                &[("authorization", auth.as_str())],
                Some(payload),
            )
            .await
        }
    };

    let base_oidc_json = |role_mapping_enabled: bool,
                          role_claim: &str,
                          trusted: Value,
                          admin: Value,
                          role_sync_on_login: bool| {
        json!({
            "enabled": true,
            "issuer": issuer,
            "client_id": OIDC_CLIENT,
            "client_secret": OIDC_SECRET,
            "scopes": "openid email profile groups",
            "redirect_uri": "http://e2e.test/api/v3/auth/oidc/callback",
            "auto_redirect": false,
            "login_button_label": "",
            "login_description": "",
            "role_mapping_enabled": role_mapping_enabled,
            "role_claim": role_claim,
            "trusted_groups": trusted,
            "admin_groups": admin,
            "role_sync_on_login": role_sync_on_login,
        })
    };

    // First-user setup via password so we have an admin token for PUT /api/v3/settings/oidc,
    // and test OIDC first-user bootstrap in a dedicated scratch instance below.
    let (status, body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/setup",
        &[],
        Some(json!({
            "username": "owner",
            "password": "correct horse battery staple",
            "display_name": "Owner",
            "transport": "bearer",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let owner_auth = bearer(body["token"].as_str().expect("owner token"));

    // --- Validation & public provider isolation ---
    // Reject bad claim paths and empty groups when enabled && role_mapping_enabled.
    for (claim, trusted, admin, expected_field) in [
        ("", json!(["dn-trusted"]), json!([]), "role_claim"),
        ("   ", json!(["dn-trusted"]), json!([]), "role_claim"),
        (".groups", json!(["dn-trusted"]), json!([]), "role_claim"),
        ("groups.", json!(["dn-trusted"]), json!([]), "role_claim"),
        ("a..b", json!(["dn-trusted"]), json!([]), "role_claim"),
        (
            "a.b.c.d.e.f.g.h.i",
            json!(["dn-trusted"]),
            json!([]),
            "role_claim",
        ),
        ("groups", json!([]), json!([]), "trusted_groups"),
        ("groups", json!(["  ", ""]), json!(["  "]), "trusted_groups"),
    ] {
        let (status, body, _) = save_oidc_json(
            &owner_auth,
            base_oidc_json(true, claim, trusted, admin, false),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "expected 400 for {expected_field} ({claim}): {body}"
        );
        assert_eq!(
            body["error"]["details"]["field"],
            json!(expected_field),
            "{body}"
        );
    }

    // Hard safety caps apply even when SSO and role mapping are disabled.
    let too_many: Vec<String> = (0..51).map(|i| format!("g-{i}")).collect();
    for (claim, trusted, admin, expected_field) in [
        ("bad\nclaim", json!([]), json!([]), "role_claim"),
        (&"c".repeat(129), json!([]), json!([]), "role_claim"),
        (
            "groups",
            json!(["bad\u{0007}group"]),
            json!([]),
            "trusted_groups",
        ),
        (
            "groups",
            json!([&"g".repeat(129)]),
            json!([]),
            "trusted_groups",
        ),
        ("groups", json!(too_many), json!([]), "trusted_groups"),
        ("groups", json!([]), json!(["bad\ngroup"]), "admin_groups"),
    ] {
        let mut payload = base_oidc_json(false, claim, trusted, admin, false);
        payload["enabled"] = json!(false);
        let (status, body, _) = save_oidc_json(&owner_auth, payload).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "hard cap must fail even when disabled ({expected_field}): {body}"
        );
        assert_eq!(
            body["error"]["details"]["field"],
            json!(expected_field),
            "{body}"
        );
    }

    // Turning SSO off with an incomplete role-mapping draft is allowed.
    let mut incomplete_off = base_oidc_json(true, "", json!([]), json!([]), false);
    incomplete_off["enabled"] = json!(false);
    let (status, body, _) = save_oidc_json(&owner_auth, incomplete_off).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Save valid flat `groups` mapping (trimming & deduplicating), and verify
    // public `/api/v3/auth/providers` leaks zero role-mapping fields.
    let (status, body, _) = save_oidc_json(
        &owner_auth,
        base_oidc_json(
            true,
            "  groups  ",
            json!(["  dn-trusted  ", "", "dn-trusted", "Music Curators, EU"]),
            json!(["  dn-admins  ", "dn-admins"]),
            false,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["role_mapping_enabled"], json!(true));
    assert_eq!(body["role_claim"], json!("groups"));
    assert_eq!(
        body["trusted_groups"],
        json!(["dn-trusted", "Music Curators, EU"])
    );
    assert_eq!(body["admin_groups"], json!(["dn-admins"]));
    assert_eq!(body["role_sync_on_login"], json!(false));

    let public = providers(app.clone()).await;
    for secret_key in [
        "role_mapping_enabled",
        "role_claim",
        "trusted_groups",
        "admin_groups",
        "role_sync_on_login",
    ] {
        assert!(
            public.get(secret_key).is_none(),
            "public /auth/providers must not expose {secret_key}: {public}"
        );
    }

    // --- First sign-in role assignment: flat array, precedence, single string, case sensitivity ---
    // 1. Trusted group (including spaces & comma in group name) -> trusted
    let mut s = RoleMockScript::for_user("sub-trusted", "trusted@example.com", "Trusted User");
    s.userinfo_body = json!({
        "sub": "sub-trusted",
        "email": "trusted@example.com",
        "email_verified": true,
        "name": "Trusted User",
        "groups": ["other", "Music Curators, EU"],
    });
    let res = oidc_role_login(&app, &mock, s).await;
    assert_eq!(res["user"]["role"], json!("trusted"), "{res}");

    // 2. Both trusted and admin -> admin wins precedence
    let mut s = RoleMockScript::for_user("sub-admin", "oidc-admin@example.com", "OIDC Admin");
    s.userinfo_body = json!({
        "sub": "sub-admin",
        "email": "oidc-admin@example.com",
        "email_verified": true,
        "name": "OIDC Admin",
        "groups": ["dn-trusted", "dn-admins"],
    });
    let res = oidc_role_login(&app, &mock, s).await;
    let oidc_admin_id = res["user"]["id"].as_str().expect("id").to_owned();
    let oidc_admin_token = res["token"].as_str().expect("token").to_owned();
    assert_eq!(res["user"]["role"], json!("admin"), "{res}");

    // 3. Single-string claim (never split on spaces) + exact case sensitivity
    let mut s = RoleMockScript::for_user("sub-single", "single@example.com", "Single String");
    s.userinfo_body = json!({
        "sub": "sub-single",
        "email": "single@example.com",
        "email_verified": true,
        "name": "Single String",
        "groups": "Music Curators, EU",
    });
    let res = oidc_role_login(&app, &mock, s).await;
    assert_eq!(res["user"]["role"], json!("trusted"), "{res}");

    let mut s = RoleMockScript::for_user("sub-case", "case@example.com", "Wrong Case");
    s.userinfo_body = json!({
        "sub": "sub-case",
        "email": "case@example.com",
        "email_verified": true,
        "name": "Wrong Case",
        "groups": ["DN-ADMINS", "DN-TRUSTED"],
    });
    let res = oidc_role_login(&app, &mock, s).await;
    assert_eq!(res["user"]["role"], json!("user"), "{res}");

    // 4. Nested Keycloak path (`realm_access.roles`) from id_token when absent in userinfo
    let (status, body, _) = save_oidc_json(
        &owner_auth,
        base_oidc_json(
            true,
            "realm_access.roles",
            json!(["kc-trusted"]),
            json!(["kc-admin"]),
            false,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut s = RoleMockScript::for_user("sub-kc", "kc@example.com", "Keycloak User");
    s.id_token_extra
        .insert("realm_access".to_owned(), json!({"roles": ["kc-trusted"]}));
    let res = oidc_role_login(&app, &mock, s).await;
    assert_eq!(res["user"]["role"], json!("trusted"), "{res}");

    // 5. Zitadel literal colon key (`urn:zitadel:iam:org:project:roles`) with object-key map
    let (status, body, _) = save_oidc_json(
        &owner_auth,
        base_oidc_json(
            true,
            "urn:zitadel:iam:org:project:roles",
            json!(["z-trusted"]),
            json!(["z-admin"]),
            false,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut s = RoleMockScript::for_user("sub-zitadel", "zitadel@example.com", "Zitadel Admin");
    s.userinfo_body = json!({
        "sub": "sub-zitadel",
        "email": "zitadel@example.com",
        "email_verified": true,
        "name": "Zitadel Admin",
        "urn:zitadel:iam:org:project:roles": {
            "z-admin": {"12345": "org.example.com"}
        }
    });
    let res = oidc_role_login(&app, &mock, s).await;
    assert_eq!(res["user"]["role"], json!("admin"), "{res}");

    // --- role_sync_on_login = false leaves manual edits intact ---
    let (status, body, _) = save_oidc_json(
        &owner_auth,
        base_oidc_json(
            true,
            "groups",
            json!(["dn-trusted"]),
            json!(["dn-admins"]),
            false,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut s = RoleMockScript::for_user("sub-case", "case@example.com", "Wrong Case");
    s.userinfo_body = json!({
        "sub": "sub-case",
        "email": "case@example.com",
        "email_verified": true,
        "name": "Wrong Case",
        "groups": ["dn-admins"],
    });
    let res = oidc_role_login(&app, &mock, s).await;
    assert_eq!(
        res["user"]["role"],
        json!("user"),
        "sync=false must not overwrite existing user role"
    );

    // --- Security invariant: verified-email auto-link NEVER promotes even with role_sync_on_login=true ---
    let (status, body, _) = save_oidc_json(
        &owner_auth,
        base_oidc_json(
            true,
            "groups",
            json!(["dn-trusted"]),
            json!(["dn-admins"]),
            true,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Create a local plain user with email `squatter@example.com`.
    let (status, body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/admin/users",
        &[("authorization", owner_auth.as_str())],
        Some(json!({
            "username": "squatter",
            "password": "a valid local password",
            "display_name": "Squatter",
            "email": "squatter@example.com",
            "role": "user",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let squatter_id = body["id"].as_str().expect("squatter id").to_owned();

    let mut s = RoleMockScript::for_user("sub-squatter-link", "squatter@example.com", "Squatter");
    s.userinfo_body = json!({
        "sub": "sub-squatter-link",
        "email": "squatter@example.com",
        "email_verified": true,
        "name": "Squatter",
        "groups": ["dn-admins"],
    });
    let res = oidc_role_login(&app, &mock, s).await;
    assert_eq!(res["user"]["id"], json!(squatter_id));
    assert_eq!(
        res["user"]["role"],
        json!("user"),
        "verified-email auto-link must NEVER promote an existing account"
    );

    // --- Continuous sync on existing `(oidc, sub)` binding: API key revocation + SettingChanged event ---
    // Mint an admin API key owned by `oidc_admin_id`.
    let (status, key_body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/admin/api-keys",
        &[("authorization", &bearer(&oidc_admin_token))],
        Some(json!({"name": "oidc-admin-key", "scope": "stats_health"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{key_body}");
    let admin_api_key = key_body["token"].as_str().expect("api key").to_owned();
    let (status, _, _) = call(
        app.clone(),
        "GET",
        "/api/v3/library/stats",
        &[("x-api-key", admin_api_key.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "API key works before demotion");

    // Subscribe to events for `oidc_admin_id`, then demote via OIDC sync (empty groups -> user).
    let mut sub = events.subscribe(&oidc_admin_id);
    let mut s = RoleMockScript::for_user("sub-admin", "oidc-admin@example.com", "OIDC Admin");
    s.userinfo_body = json!({
        "sub": "sub-admin",
        "email": "oidc-admin@example.com",
        "email_verified": true,
        "name": "OIDC Admin",
        "groups": [],
    });
    let res = oidc_role_login(&app, &mock, s).await;
    assert_eq!(res["user"]["role"], json!("user"), "{res}");

    // Verify API key was atomically revoked on demotion.
    let (status, _, _) = call(
        app.clone(),
        "GET",
        "/api/v3/library/stats",
        &[("x-api-key", admin_api_key.as_str())],
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "demoting admin via OIDC sync must revoke their API keys"
    );

    // Verify LibraryChangeReason::SettingChanged notice was published to the user.
    let frame = tokio::time::timeout(std::time::Duration::from_secs(2), sub.next())
        .await
        .expect("event arrived")
        .expect("event frame");
    assert_eq!(frame.name(), "library_changed");
    let frame_json: Value = serde_json::from_str(frame.data()).expect("frame json");
    assert_eq!(
        frame_json["reason"],
        serde_json::to_value(LibraryChangeReason::SettingChanged).expect("reason"),
        "{frame_json}"
    );

    // --- Symmetric unconfigured-tier guards ---
    // 1. When admin_groups is empty, continuous sync must NOT demote an existing admin (`sub-zitadel`).
    let (status, body, _) = save_oidc_json(
        &owner_auth,
        base_oidc_json(true, "groups", json!(["dn-trusted"]), json!([]), true),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut s = RoleMockScript::for_user("sub-zitadel", "zitadel@example.com", "Zitadel Admin");
    s.userinfo_body = json!({
        "sub": "sub-zitadel",
        "email": "zitadel@example.com",
        "email_verified": true,
        "name": "Zitadel Admin",
        "groups": [],
    });
    let res = oidc_role_login(&app, &mock, s).await;
    assert_eq!(
        res["user"]["role"],
        json!("admin"),
        "empty admin_groups must protect existing admin from demotion"
    );

    // 2. When trusted_groups is empty, continuous sync must NOT demote a trusted user (`sub-trusted`) to user.
    let (status, body, _) = save_oidc_json(
        &owner_auth,
        base_oidc_json(true, "groups", json!([]), json!(["dn-admins"]), true),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut s = RoleMockScript::for_user("sub-trusted", "trusted@example.com", "Trusted User");
    s.userinfo_body = json!({
        "sub": "sub-trusted",
        "email": "trusted@example.com",
        "email_verified": true,
        "name": "Trusted User",
        "groups": [],
    });
    let res = oidc_role_login(&app, &mock, s).await;
    assert_eq!(
        res["user"]["role"],
        json!("trusted"),
        "empty trusted_groups must protect existing trusted account from demotion"
    );

    // --- Strict fail-closed userinfo ---
    // 1. userinfo returns 502 even when id_token contains `groups` -> reason=unavailable, no user created
    let mut s = RoleMockScript::for_user("sub-fail502", "fail502@example.com", "Fail 502");
    s.id_token_extra
        .insert("groups".to_owned(), json!(["dn-admins"]));
    s.userinfo_status = StatusCode::BAD_GATEWAY;
    s.userinfo_body = json!({"error": "upstream"});
    let (status, headers) = oidc_role_login_raw(&app, &mock, s).await;
    assert_sent_to_sign_in(status, &headers, "unavailable");
    assert!(
        e2e.bundle()
            .federated
            .get_provider("oidc", "sub-fail502")
            .await
            .expect("query")
            .is_none(),
        "failed userinfo must not create user"
    );

    // 2. Empty access_token when userinfo_endpoint is advertised -> reason=unavailable
    let mut s = RoleMockScript::for_user("sub-empty-at", "emptyat@example.com", "Empty AT");
    s.access_token = String::new();
    s.id_token_extra
        .insert("groups".to_owned(), json!(["dn-admins"]));
    let (status, headers) = oidc_role_login_raw(&app, &mock, s).await;
    assert_sent_to_sign_in(status, &headers, "unavailable");

    // 3. userinfo.sub != verified_id_token.sub -> reason=failed, no demotion of existing admin
    let mut s = RoleMockScript::for_user("sub-zitadel", "zitadel@example.com", "Zitadel Admin");
    s.userinfo_body = json!({
        "sub": "someone-else",
        "email": "zitadel@example.com",
        "email_verified": true,
        "groups": [],
    });
    let (status, headers) = oidc_role_login_raw(&app, &mock, s).await;
    assert_sent_to_sign_in(status, &headers, "failed");
    assert_eq!(
        e2e.bundle()
            .users
            .get_by_email("zitadel@example.com")
            .await
            .expect("query")
            .expect("exists")
            .role,
        Role::Admin,
        "sub mismatch must not demote existing admin"
    );

    // --- Last-admin protection & first-user bootstrap in a fresh instance ---
    let sole = E2e::open("oidc-role-last-admin").await;
    let (sole_issuer, sole_mock) = role_oidc_mock(false).await;
    sole.store
        .save_secret_blocking(OidcConnection {
            enabled: true,
            issuer: sole_issuer,
            client_id: OIDC_CLIENT.to_owned(),
            client_secret: Secret::new(OIDC_SECRET),
            scopes: "openid email profile".to_owned(),
            redirect_uri: "http://e2e.test/api/v3/auth/oidc/callback".to_owned(),
            auto_redirect: false,
            role_mapping_enabled: true,
            trusted_groups: vec!["dn-trusted".to_owned()],
            admin_groups: vec!["dn-admins".to_owned()],
            role_sync_on_login: true,
            ..OidcConnection::default()
        })
        .expect("save oidc");
    let sole_app = sole.router_with_fresh_buckets();

    // First user on empty instance with NO groups still becomes admin even with role mapping on
    // (and no userinfo_endpoint works via id_token).
    let mut s = RoleMockScript::for_user("sub-first", "first@example.com", "First Admin");
    s.id_token_extra.insert("groups".to_owned(), json!([]));
    let res = oidc_role_login(&sole_app, &sole_mock, s).await;
    assert_eq!(res["user"]["role"], json!("admin"), "{res}");

    // Signing in again as the sole admin with empty groups under continuous sync:
    // last-admin guard must keep them admin and still complete sign-in.
    let mut s = RoleMockScript::for_user("sub-first", "first@example.com", "First Admin");
    s.id_token_extra.insert("groups".to_owned(), json!([]));
    let res = oidc_role_login(&sole_app, &sole_mock, s).await;
    assert_eq!(
        res["user"]["role"],
        json!("admin"),
        "last-admin protection must prevent demoting the sole admin"
    );

    // And a second user on this id_token-only provider (no userinfo_endpoint) gets mapped from id_token cleanly.
    let mut s = RoleMockScript::for_user("sub-second", "second@example.com", "Second Trusted");
    s.id_token_extra
        .insert("groups".to_owned(), json!(["dn-trusted"]));
    let res = oidc_role_login(&sole_app, &sole_mock, s).await;
    assert_eq!(res["user"]["role"], json!("trusted"), "{res}");
}

/// A callback the `oidc` row cannot cover stops before it spends the
/// login state, so the same return can still finish the sign-in.
#[tokio::test]
async fn a_paced_oidc_callback_keeps_its_login_state() {
    use droppedneedle_auth::federated::FederatedError;
    use droppedneedle_auth::federated::oidc::{OidcConfig, OidcLogin};
    use droppedneedle_auth::federated::oidc_http::OidcHttp;
    use droppedneedle_providers::test_support::ScriptedWire;
    use droppedneedle_providers::{ProviderEndpoints, Providers, oidc};

    let e2e = E2e::open("oidc-paced").await;
    let auth = e2e.bundle();
    let providers = Providers::over_wire(
        Arc::new(ScriptedWire::new()),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        ProviderEndpoints::closed(),
    );
    let login = OidcLogin::new(
        auth.federated.clone(),
        OidcHttp::new(providers.oidc.clone()),
        auth.oidc_states.clone(),
        auth.sessions.clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        droppedneedle_kernel::events::EventHub::new(),
    );
    auth.oidc_states
        .store_state("state-1", "verifier-1")
        .await
        .expect("state stores");
    providers
        .limiter(oidc::SOURCE)
        .expect("oidc has a rate row")
        .cool_down(std::time::Duration::from_secs(60));

    let refused = login
        .handle_callback(
            &OidcConfig {
                enabled: true,
                issuer: "https://idp.test".to_owned(),
                client_id: "client".to_owned(),
                client_secret: None,
                redirect_uri: "https://app.test/callback".to_owned(),
                scopes: "openid".to_owned(),
                ..OidcConfig::default()
            },
            "code",
            "state-1",
            None,
        )
        .await;
    assert!(
        matches!(refused, Err(FederatedError::Paced { .. })),
        "{refused:?}"
    );
    assert_eq!(
        auth.oidc_states.consume_state("state-1").await.unwrap(),
        Some("verifier-1".to_owned()),
        "the state was not spent"
    );
}

/// plex.tv turning a PIN start down answers the wait, not a bare 503.
#[tokio::test]
async fn a_declined_plex_start_says_how_long_to_wait() {
    let mock = serve(|_| {
        Router::new().route(
            "/pins",
            post(|| async {
                let mut wait = HeaderMap::new();
                wait.insert("retry-after", "7".parse().unwrap());
                (StatusCode::TOO_MANY_REQUESTS, wait)
            }),
        )
    })
    .await;
    let e2e = E2e::open("plex-paced").await.with_plex_tv(mock.clone());
    e2e.store
        .save_secret_blocking(PlexConnection {
            plex_url: mock,
            plex_token: Secret::new(PLEX_ADMIN_TOKEN),
            enabled: true,
            login_enabled: true,
            music_library_ids: Vec::new(),
        })
        .expect("plex settings save");

    // Once only: `call` would obey the answer's wait and ask again until the
    // tests' patience ran out.
    let (status, body, headers) =
        call_once(e2e.router(), "POST", "/api/v3/auth/plex/start", &[], None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"]["code"], "PROVIDER_UNAVAILABLE");
    assert_eq!(body["error"]["details"]["provider"], "plextv");
    assert_eq!(headers["retry-after"], "7");
}

/// OIDC discovery goes out on the `oidc` rate row at user priority. While
/// the row is resting it sends nothing and answers "try again", and a
/// callback is held before it spends its login state.
#[tokio::test]
async fn oidc_calls_are_paced_by_their_rate_row() {
    use droppedneedle_auth::federated::FederatedError;
    use droppedneedle_auth::federated::oidc_http::OidcHttp;
    use droppedneedle_providers::test_support::ScriptedWire;
    use droppedneedle_providers::{
        CallOutcome, ProviderEndpoints, Providers, RequestPriority, oidc,
    };

    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        "https://idp.test/.well-known/openid-configuration",
        200,
        &[],
        json!({
            "issuer": "https://idp.test",
            "authorization_endpoint": "https://idp.test/authorize",
            "token_endpoint": "https://idp.test/token",
            "jwks_uri": "https://idp.test/keys",
        })
        .to_string(),
    );
    let providers = Providers::over_wire(
        wire.clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        ProviderEndpoints::closed(),
    );
    let row = providers
        .limiter(oidc::SOURCE)
        .expect("oidc has a rate row");
    let idp = OidcHttp::new(providers.oidc.clone());

    row.cool_down(std::time::Duration::from_secs(60));
    for refused in [
        idp.room_for_callback().err(),
        idp.discover("https://idp.test").await.err(),
    ] {
        assert!(
            matches!(
                refused,
                Some(FederatedError::Paced {
                    provider: "oidc",
                    retry_after: Some(wait),
                }) if (1..=61).contains(&wait)
            ),
            "{refused:?}"
        );
    }
    assert!(wire.sent().is_empty(), "a resting row sends nothing");

    let fresh = Providers::over_wire(
        wire.clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        ProviderEndpoints::closed(),
    );
    let idp = OidcHttp::new(fresh.oidc.clone());
    assert!(idp.room_for_callback().is_ok());
    let doc = idp.discover("https://idp.test/").await.expect("discovery");
    assert_eq!(doc.token_endpoint, "https://idp.test/token");
    let calls: Vec<_> = fresh
        .limiter(oidc::SOURCE)
        .expect("oidc has a rate row")
        .calls()
        .into_iter()
        .map(|count| (count.priority, count.outcome, count.calls))
        .collect();
    assert_eq!(
        calls,
        vec![(RequestPriority::UserInitiated, CallOutcome::Ok, 1)],
        "discovery went through the oidc row"
    );
}

#[tokio::test]
async fn oidc_discovery_refuses_https_to_http_downgrade_and_imds_endpoints() {
    use droppedneedle_auth::federated::FederatedError;
    use droppedneedle_auth::federated::oidc_http::OidcHttp;
    use droppedneedle_providers::test_support::ScriptedWire;
    use droppedneedle_providers::{ProviderEndpoints, Providers};

    let cases = [
        (
            "downgraded authorization_endpoint",
            json!({
                "issuer": "https://idp.test",
                "authorization_endpoint": "http://127.0.0.1/authorize",
                "token_endpoint": "https://idp.test/token",
                "jwks_uri": "https://idp.test/keys",
            }),
        ),
        (
            "downgraded token_endpoint",
            json!({
                "issuer": "https://idp.test",
                "authorization_endpoint": "https://idp.test/authorize",
                "token_endpoint": "http://127.0.0.1/token",
                "jwks_uri": "https://idp.test/keys",
            }),
        ),
        (
            "downgraded jwks_uri",
            json!({
                "issuer": "https://idp.test",
                "authorization_endpoint": "https://idp.test/authorize",
                "token_endpoint": "https://idp.test/token",
                "jwks_uri": "http://127.0.0.1/keys",
            }),
        ),
        (
            "downgraded userinfo_endpoint",
            json!({
                "issuer": "https://idp.test",
                "authorization_endpoint": "https://idp.test/authorize",
                "token_endpoint": "https://idp.test/token",
                "jwks_uri": "https://idp.test/keys",
                "userinfo_endpoint": "http://127.0.0.1/userinfo",
            }),
        ),
        (
            "https IMDS v4 token_endpoint",
            json!({
                "issuer": "https://idp.test",
                "authorization_endpoint": "https://idp.test/authorize",
                "token_endpoint": "https://169.254.169.254/token",
                "jwks_uri": "https://idp.test/keys",
            }),
        ),
        (
            "https IMDS v6 jwks_uri",
            json!({
                "issuer": "https://idp.test",
                "authorization_endpoint": "https://idp.test/authorize",
                "token_endpoint": "https://idp.test/token",
                "jwks_uri": "https://[fd00:ec2::254]/keys",
            }),
        ),
    ];

    for (label, doc) in cases {
        let wire = Arc::new(ScriptedWire::new());
        wire.answer(
            "https://idp.test/.well-known/openid-configuration",
            200,
            &[],
            doc.to_string(),
        );
        let providers = Providers::over_wire(
            wire.clone(),
            Arc::new(droppedneedle_kernel::clock::SystemClock),
            ProviderEndpoints::closed(),
        );
        let idp = OidcHttp::new(providers.oidc.clone());
        let err = idp
            .discover("https://idp.test")
            .await
            .expect_err("unsafe discovery endpoint must be refused");
        assert!(
            matches!(err, FederatedError::NotConfigured(_)),
            "{label}: expected NotConfigured, got {err:?}"
        );
    }

    // Fragment on authorization_endpoint is stripped before authorize_url appends query params.
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        "https://idp.test/.well-known/openid-configuration",
        200,
        &[],
        json!({
            "issuer": "https://idp.test",
            "authorization_endpoint": "https://idp.test/authorize#smuggle",
            "token_endpoint": "https://idp.test/token#frag",
            "jwks_uri": "https://idp.test/keys#frag",
            "userinfo_endpoint": "https://idp.test/userinfo#frag",
        })
        .to_string(),
    );
    let providers = Providers::over_wire(
        wire,
        Arc::new(droppedneedle_kernel::clock::SystemClock),
        ProviderEndpoints::closed(),
    );
    let idp = OidcHttp::new(providers.oidc.clone());
    let doc = idp.discover("https://idp.test").await.expect("valid doc");
    assert_eq!(doc.authorization_endpoint, "https://idp.test/authorize");
    assert_eq!(doc.token_endpoint, "https://idp.test/token");
    assert_eq!(doc.jwks_uri, "https://idp.test/keys");
    assert_eq!(
        doc.userinfo_endpoint.as_deref(),
        Some("https://idp.test/userinfo")
    );

    // LiveProbes::oidc refuses IMDS on both http:// and https:// AND downgraded discovery endpoints.
    use droppedneedle::settings::verify::{LiveProbes, VerifyProbes};
    use droppedneedle_auth::federated::settings::InstallIds;
    use droppedneedle_kernel::http_client::HttpClientFactory;

    let http = HttpClientFactory::new().unwrap();
    let dir = crate::common::ScratchDir::new("oidc-probe-ssrf");
    let install = InstallIds::new(crate::common::config_store(&dir));
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        "https://idp.test/.well-known/openid-configuration",
        200,
        &[],
        json!({
            "issuer": "https://idp.test",
            "authorization_endpoint": "https://idp.test/authorize",
            "token_endpoint": "http://127.0.0.1/token",
            "jwks_uri": "https://idp.test/keys",
        })
        .to_string(),
    );
    let probe_providers = Providers::unpaced(wire.clone());
    let probes = LiveProbes::new(
        http.same_host_redirects().clone(),
        http.no_redirect().clone(),
        http.public_no_redirect().clone(),
        &probe_providers,
        install,
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    for imds in [
        "http://169.254.169.254",
        "https://169.254.169.254",
        "https://[fd00:ec2::254]",
        "http://100.100.100.200",
    ] {
        let verdict = probes.oidc(imds).await;
        assert!(!verdict.valid, "verify_oidc must refuse {imds}");
        assert!(
            !verdict.message.contains("169.254") && !verdict.message.contains("fd00"),
            "verify_oidc error must not echo blocked IP: {}",
            verdict.message
        );
    }
    assert!(
        wire.sent().is_empty(),
        "IMDS issuers must be refused before any network request"
    );
    let downgraded = probes.oidc("https://idp.test").await;
    assert!(
        !downgraded.valid,
        "verify_oidc must refuse downgraded discovery endpoints"
    );
    assert!(
        !downgraded.message.contains("127.0.0.1"),
        "verify_oidc error must not echo downgraded IP: {}",
        downgraded.message
    );

    // End-to-end /api/v3/auth/oidc/authorize with https IMDS issuer returns 503 fixed body.
    let e2e = E2e::open("oidc-imds-e2e").await;
    e2e.store
        .save_secret_blocking(OidcConnection {
            enabled: true,
            issuer: "https://169.254.169.254".to_owned(),
            client_id: OIDC_CLIENT.to_owned(),
            client_secret: Secret::new(OIDC_SECRET),
            scopes: "openid email profile".to_owned(),
            redirect_uri: "http://e2e.test/api/v3/auth/oidc/callback".to_owned(),
            auto_redirect: false,
            ..OidcConnection::default()
        })
        .expect("oidc saved");
    let (status, body, _) = call(
        e2e.router(),
        "POST",
        "/api/v3/auth/oidc/authorize",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(
        !body.to_string().contains("169.254.169.254"),
        "503 body must not leak blocked IP: {body}"
    );
}

// ---------------------------------------------------------------------------
// Jellyfin against a mock server
// ---------------------------------------------------------------------------

const JELLYFIN_ADMIN_KEY: &str = "jf-admin-key";

fn jellyfin_router(base: String) -> Router {
    async fn authenticate(
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Result<Json<Value>, StatusCode> {
        let auth = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        // Jellyfin 10.11 only reads the MediaBrowser `Authorization` header.
        if !auth.starts_with("MediaBrowser Client=\"DroppedNeedle\"") {
            return Err(StatusCode::BAD_REQUEST);
        }
        if body["Username"] != "jane" || body["Pw"] != "right-password" {
            return Err(StatusCode::UNAUTHORIZED);
        }
        Ok(Json(json!({
            "User": {"Id": "jf-jane", "Name": "Jane", "HasPrimaryImage": true},
            "AccessToken": "jf-token-jane",
        })))
    }
    async fn users(headers: HeaderMap) -> Result<Json<Value>, StatusCode> {
        let expected = format!("MediaBrowser Token=\"{JELLYFIN_ADMIN_KEY}\"");
        if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some(expected.as_str()) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        Ok(Json(json!([
            {"Id": "jf-jane", "Name": "Jane"},
            {"Id": "jf-bob", "Name": "Bob"},
            {"Name": "No id, skipped"},
        ])))
    }
    let _ = base;
    Router::new()
        .route("/Users/AuthenticateByName", post(authenticate))
        .route("/Users", get(users))
}

#[tokio::test]
async fn jellyfin_sign_in_links_the_media_account_and_feeds_the_import() {
    let e2e = E2e::open("jellyfin").await;
    let server = serve(jellyfin_router).await;
    let mut settings = JellyfinConnection {
        jellyfin_url: server,
        api_key: Secret::new(JELLYFIN_ADMIN_KEY),
        user_id: String::new(),
        enabled: true,
        login_enabled: true,
    };
    e2e.store
        .save_secret_blocking(settings.clone())
        .expect("jellyfin settings save");
    assert_eq!(providers(e2e.router()).await["jellyfin"], true);

    let login = |password: &'static str| {
        let app = e2e.router();
        async move {
            call(
                app,
                "POST",
                "/api/v3/auth/jellyfin/login",
                &[],
                Some(json!({"username": "jane", "password": password, "transport": "bearer"})),
            )
            .await
        }
    };
    let (status, _, _) = login("wrong-password").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body, _) = login("right-password").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["user"]["role"], "admin");
    let token = body["token"].as_str().expect("bearer token").to_owned();
    // Signing in linked the Jellyfin account for playback (v2 auto-link).
    let links = linked_accounts(e2e.router(), &token).await;
    assert_eq!(links.get("jellyfin").map(String::as_str), Some("Jane"));

    // The admin import lists the server's users, marks the signed-in one,
    // and imports the rest.
    let (status, body, _) = call(
        e2e.router(),
        "GET",
        "/api/v3/admin/import/jellyfin",
        &[("authorization", &bearer(&token))],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let candidates: HashMap<String, bool> = body["candidates"]
        .as_array()
        .expect("candidates")
        .iter()
        .map(|c| {
            (
                c["provider_uid"].as_str().unwrap_or("").to_owned(),
                c["already_imported"].as_bool().unwrap_or(false),
            )
        })
        .collect();
    assert_eq!(
        candidates,
        HashMap::from([("jf-jane".to_owned(), true), ("jf-bob".to_owned(), false)])
    );
    // An imported account starts as the new-account defaults say.
    e2e.store
        .save_blocking(NewAccounts {
            library_mode: LibraryMode::Own,
            adds_need_approval: true,
        })
        .expect("new account defaults save");
    let (status, body, _) = call(
        e2e.router(),
        "POST",
        "/api/v3/admin/import",
        &[("authorization", &bearer(&token))],
        Some(json!({"provider": "jellyfin", "provider_uids": ["jf-bob"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total_imported"], 1);
    let bob = &body["imported"][0];
    assert_eq!(
        (&bob["library_mode"], &bob["adds_need_approval"]),
        (&json!("own"), &json!(true)),
        "{body}"
    );

    // Login and admin user import need only the sign-in switch: with
    // Use Jellyfin off, both still work.
    settings.enabled = false;
    e2e.store
        .save_secret_blocking(settings.clone())
        .expect("settings save");
    assert_eq!(providers(e2e.router()).await["jellyfin"], true);
    let (status, body, _) = login("right-password").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body, _) = call(
        e2e.router(),
        "GET",
        "/api/v3/admin/import/jellyfin",
        &[("authorization", &bearer(&token))],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Switching Jellyfin login off closes sign-in and user import too.
    settings.login_enabled = false;
    e2e.store
        .save_secret_blocking(settings)
        .expect("settings save");
    assert_eq!(providers(e2e.router()).await["jellyfin"], false);
    let (status, _, _) = login("right-password").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body, _) = call(
        e2e.router(),
        "GET",
        "/api/v3/admin/import/jellyfin",
        &[("authorization", &bearer(&token))],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
}

/// While the boot setup code is required, a Jellyfin sign-in is refused
/// before the server is called and creates no account or link. After setup
/// it signs in a plain user.
#[tokio::test]
async fn jellyfin_cannot_become_first_admin_while_setup_code_is_required() {
    let code = OneTimeCode::mint().expect("setup code");
    let typed = code.spaced();
    let e2e = E2e::open("jellyfin-setup-code").await.with_setup_code(code);
    let server = serve(jellyfin_router).await;
    e2e.store
        .save_secret_blocking(JellyfinConnection {
            jellyfin_url: server,
            api_key: Secret::new(JELLYFIN_ADMIN_KEY),
            user_id: String::new(),
            enabled: true,
            login_enabled: true,
        })
        .expect("jellyfin settings save");
    let app = e2e.router_with_fresh_buckets();
    let login = |app: axum::Router| {
        call(
            app,
            "POST",
            "/api/v3/auth/jellyfin/login",
            &[],
            Some(json!({
                "username": "jane",
                "password": "right-password",
                "transport": "bearer",
            })),
        )
    };

    let (status, body, _) = login(app.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["message"], json!(SETUP_CODE_REQUIRED));
    assert_eq!(row_count(&e2e, "SELECT COUNT(*) FROM auth_users"), 0);
    assert_eq!(row_count(&e2e, "SELECT COUNT(*) FROM user_connections"), 0);

    let (status, body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/setup",
        &[],
        Some(json!({
            "username": "owner",
            "password": "a long fresh password",
            "code": typed,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // The first sign-in after setup makes an account as the new-account
    // defaults say.
    e2e.store
        .save_blocking(NewAccounts {
            library_mode: LibraryMode::Own,
            adds_need_approval: false,
        })
        .expect("new account defaults save");
    let (status, body, _) = login(app).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["user"]["role"], "user", "{body}");
    assert_eq!(body["user"]["library_mode"], "own", "{body}");
}

/// A 307 would send the sign-in password again to wherever it points, so
/// a Jellyfin that answers sign-in with a redirect to another address gets
/// nothing sent there: the sign-in fails, and says why.
#[tokio::test]
async fn a_jellyfin_sign_in_redirect_takes_no_password_elsewhere() {
    use droppedneedle_auth::federated::FederatedError;
    use droppedneedle_auth::federated::jellyfin_http::JellyfinHttp;
    use droppedneedle_testkit::scripted::ScriptedStatuses;

    let e2e = E2e::open("jellyfin-redirect").await;
    let elsewhere = ScriptedStatuses::default();
    let counted = elsewhere.clone();
    let target = serve(move |_| counted.layer(jellyfin_router(String::new()))).await;
    let server = serve(move |_| {
        Router::new().fallback(move || {
            let location = format!("{target}/Users/AuthenticateByName");
            async move {
                (
                    StatusCode::TEMPORARY_REDIRECT,
                    [(axum::http::header::LOCATION, location)],
                )
            }
        })
    })
    .await;
    e2e.store
        .save_secret_blocking(JellyfinConnection {
            jellyfin_url: server,
            api_key: Secret::new(JELLYFIN_ADMIN_KEY),
            user_id: String::new(),
            enabled: true,
            login_enabled: true,
        })
        .expect("jellyfin settings save");

    let (status, body, _) = call(
        e2e.router(),
        "POST",
        "/api/v3/auth/jellyfin/login",
        &[],
        Some(json!({"username": "jane", "password": "right-password", "transport": "bearer"})),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(elsewhere.requests(), 0, "the password went elsewhere");

    let http = droppedneedle_kernel::http_client::HttpClientFactory::new().expect("http");
    let refused = JellyfinHttp::new(http.same_host_redirects().clone(), e2e.store.clone())
        .authenticate_by_name("jane", "right-password")
        .await;
    let Err(FederatedError::ProviderUnavailable(message)) = refused else {
        panic!("a redirect signed in: {refused:?}");
    };
    assert!(message.contains("address it answers on"), "{message}");
    assert_eq!(elsewhere.requests(), 0, "the password went elsewhere");
}

// ---------------------------------------------------------------------------
// Plex against a mock plex.tv plus a mock media server
// ---------------------------------------------------------------------------

const PLEX_ADMIN_TOKEN: &str = "plex-admin-token";
const PLEX_MACHINE: &str = "machine-1";

fn plex_token(headers: &HeaderMap) -> &str {
    headers
        .get("x-plex-token")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
}

/// PIN ids count up from 42 like plex.tv's, so a test can guess them.
static NEXT_PIN: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(42);

/// `/user` reads of the paced account so far; plex.tv turns the first
/// two down for pace.
static PACED_READS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn plex_router(_base: String) -> Router {
    async fn create_pin(headers: HeaderMap) -> (StatusCode, Json<Value>) {
        assert!(headers.contains_key("x-plex-client-identifier"));
        let id = NEXT_PIN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        (StatusCode::CREATED, Json(json!({"id": id, "code": "ABCD"})))
    }
    async fn poll_pin(Path(id): Path<i64>) -> Json<Value> {
        // 43 is an outsider, 44 still pending, 45 an account plex.tv paces,
        // every other PIN the member.
        Json(match id {
            43 => json!({"id": 43, "authToken": "acct-outsider"}),
            44 => json!({"id": 44, "authToken": null}),
            45 => json!({"id": 45, "authToken": "acct-paced"}),
            _ => json!({"id": id, "authToken": "acct-member"}),
        })
    }
    async fn user(headers: HeaderMap) -> Result<Json<Value>, (StatusCode, HeaderMap)> {
        match plex_token(&headers) {
            "acct-paced" if PACED_READS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2 => {
                let mut wait = HeaderMap::new();
                wait.insert("retry-after", "0".parse().unwrap());
                Err((StatusCode::TOO_MANY_REQUESTS, wait))
            }
            "acct-paced" => Ok(Json(json!({"uuid": "plex-uuid-5", "username": "paced"}))),
            "acct-member" => Ok(Json(json!({
                "uuid": "plex-uuid-1", "email": "jane@example.com",
                "friendlyName": "Jane P", "thumb": "https://plex.test/jane.png",
            }))),
            "acct-outsider" => Ok(Json(json!({"uuid": "plex-uuid-9", "username": "stranger"}))),
            _ => Err((StatusCode::UNAUTHORIZED, HeaderMap::new())),
        }
    }
    async fn resources(headers: HeaderMap) -> Json<Value> {
        Json(match plex_token(&headers) {
            "acct-member" | "acct-paced" => json!([
                {"clientIdentifier": "phone-1", "provides": "player"},
                {"clientIdentifier": PLEX_MACHINE, "provides": "server", "accessToken": "srv-token-1"},
            ]),
            _ => json!([]),
        })
    }
    async fn identity(headers: HeaderMap) -> Result<Json<Value>, StatusCode> {
        if plex_token(&headers) != PLEX_ADMIN_TOKEN {
            return Err(StatusCode::UNAUTHORIZED);
        }
        Ok(Json(
            json!({"MediaContainer": {"machineIdentifier": PLEX_MACHINE}}),
        ))
    }
    async fn home_users(headers: HeaderMap) -> Result<Json<Value>, StatusCode> {
        if plex_token(&headers) != PLEX_ADMIN_TOKEN {
            return Err(StatusCode::UNAUTHORIZED);
        }
        Ok(Json(json!({"users": [
            {"uuid": "plex-uuid-1", "title": "Jane P"},
            {"uuid": "plex-uuid-3", "title": "Kid"},
        ]})))
    }
    async fn friends(headers: HeaderMap) -> Result<Json<Value>, StatusCode> {
        if plex_token(&headers) != PLEX_ADMIN_TOKEN {
            return Err(StatusCode::UNAUTHORIZED);
        }
        Ok(Json(
            json!([{"uuid": "plex-uuid-4", "username": "friend", "email": "f@example.com"}]),
        ))
    }
    Router::new()
        .route("/pins", post(create_pin))
        .route("/pins/{id}", get(poll_pin))
        .route("/user", get(user))
        .route("/resources", get(resources))
        .route("/identity", get(identity))
        .route("/home/users", get(home_users))
        .route("/friends", get(friends))
}

#[tokio::test]
async fn plex_pins_are_bound_to_their_starter_and_gate_membership() {
    let mock = serve(plex_router).await;
    let e2e = E2e::open("plex").await.with_plex_tv(mock.clone());
    let mut settings = PlexConnection {
        plex_url: mock,
        plex_token: Secret::new(PLEX_ADMIN_TOKEN),
        enabled: true,
        login_enabled: true,
        music_library_ids: Vec::new(),
    };
    e2e.store
        .save_secret_blocking(settings.clone())
        .expect("plex settings save");
    assert_eq!(providers(e2e.router()).await["plex"], true);
    // One app throughout: started PINs live in its memory.
    let app = e2e.router_with_fresh_buckets();
    let start = |path: &'static str, auth: Option<String>| {
        let app = app.clone();
        async move {
            let headers: Vec<(&str, String)> = auth
                .map(|auth| vec![("authorization", auth)])
                .unwrap_or_default();
            let headers: Vec<(&str, &str)> =
                headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
            let (status, body, _) = call(app, "POST", path, &headers, None).await;
            assert_eq!(status, StatusCode::OK, "{path}: {body}");
            (
                body["pin_id"].as_i64().expect("pin id"),
                body["pin_secret"].as_str().expect("pin secret").to_owned(),
                body["authorize_url"].as_str().expect("url").to_owned(),
            )
        }
    };
    let poll = |pin: i64, secret: String| {
        let app = app.clone();
        async move {
            call(
                app,
                "POST",
                "/api/v3/auth/plex/poll/login",
                &[],
                Some(json!({"pin_id": pin, "pin_secret": secret, "transport": "bearer"})),
            )
            .await
        }
    };

    let (member, member_secret, url) = start("/api/v3/auth/plex/start", None).await;
    assert!(
        url.starts_with("https://app.plex.tv/auth#?clientID=") && url.contains("&code=ABCD"),
        "{url}"
    );
    let (outsider, outsider_secret, _) = start("/api/v3/auth/plex/start", None).await;
    let (pending, pending_secret, _) = start("/api/v3/auth/plex/start", None).await;
    assert_eq!((member, outsider, pending), (42, 43, 44));

    let (status, body, _) = poll(pending, pending_secret.clone()).await;
    assert_eq!(
        (status, body["completed"].clone()),
        (StatusCode::OK, json!(false))
    );
    // Someone who guessed the PIN id but holds another PIN's secret (or
    // none) cannot finish this sign-in.
    let (status, _, _) = poll(member, pending_secret).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // An account without access to the configured server is refused.
    let (status, _, _) = poll(outsider, outsider_secret).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body, _) = poll(member, member_secret.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["completed"], true);
    assert_eq!(body["user"]["role"], "admin");
    // plex.tv does not vouch for the address, so it is not stored.
    assert_eq!(body["user"]["email"], Value::Null);
    let token = body["token"].as_str().expect("bearer token").to_owned();
    // The first approved poll consumed the PIN.
    let (status, _, _) = poll(member, member_secret).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let links = linked_accounts(app.clone(), &token).await;
    assert_eq!(links.get("plex").map(String::as_str), Some("Jane P"));

    // plex.tv turns the account read down for pace after the approval: the
    // poll stays pending and keeps the PIN, and the next one signs in. A
    // fresh app, so this server's own limit on sign-in calls has room.
    let paced_app = e2e.router();
    let (status, body, _) = call(
        paced_app.clone(),
        "POST",
        "/api/v3/auth/plex/start",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["pin_id"], 45);
    let claim = json!({"pin_id": 45, "pin_secret": body["pin_secret"], "transport": "bearer"});
    let (status, body, _) = call(
        paced_app.clone(),
        "POST",
        "/api/v3/auth/plex/poll/login",
        &[],
        Some(claim.clone()),
    )
    .await;
    assert_eq!(
        (status, body["completed"].clone()),
        (StatusCode::OK, json!(false)),
        "{body}"
    );
    let (status, body, _) = call(
        paced_app,
        "POST",
        "/api/v3/auth/plex/poll/login",
        &[],
        Some(claim),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["completed"], true);

    // Linking needs a session and stores the account server-side; the
    // answer carries only the name.
    let (status, _, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/plex/start/link",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (pin, secret, _) = start("/api/v3/auth/plex/start/link", Some(bearer(&token))).await;
    let (status, body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/plex/poll/link",
        &[("authorization", &bearer(&token))],
        Some(json!({"pin_id": pin, "pin_secret": secret})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"completed": true, "username": "Jane P"}));

    let (status, body, _) = call(
        app.clone(),
        "GET",
        "/api/v3/admin/import/plex",
        &[("authorization", &bearer(&token))],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut uids: Vec<(String, bool)> = body["candidates"]
        .as_array()
        .expect("candidates")
        .iter()
        .map(|c| {
            (
                c["provider_uid"].as_str().unwrap_or("").to_owned(),
                c["already_imported"].as_bool().unwrap_or(false),
            )
        })
        .collect();
    uids.sort();
    assert_eq!(
        uids,
        vec![
            ("plex-uuid-1".to_owned(), true),
            ("plex-uuid-3".to_owned(), false),
            ("plex-uuid-4".to_owned(), false),
        ]
    );

    // A configured server that cannot be reached fails the login instead
    // of skipping the membership check.
    let reachable = settings.plex_url.clone();
    settings.plex_url = "http://127.0.0.1:9".to_owned();
    e2e.store
        .save_secret_blocking(settings.clone())
        .expect("settings save");
    // A fresh app: the Plex rate budget of the first one is spent.
    let app = e2e.router();
    let (status, body, _) = call(app.clone(), "POST", "/api/v3/auth/plex/start", &[], None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/plex/poll/login",
        &[],
        Some(json!({"pin_id": body["pin_id"], "pin_secret": body["pin_secret"]})),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

    // With Plex login off, starting a login is refused outright.
    settings.plex_url = reachable;
    settings.login_enabled = false;
    e2e.store
        .save_secret_blocking(settings)
        .expect("settings save");
    let (status, _, _) = call(app, "POST", "/api/v3/auth/plex/start", &[], None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

/// A Plex mock for the setup-code test, with fixed ids: it never touches
/// the shared PIN counter the other Plex test pins its numbers to.
fn setup_code_plex_router() -> Router {
    async fn create_pin() -> (StatusCode, Json<Value>) {
        (
            StatusCode::CREATED,
            Json(json!({"id": 1001, "code": "SETUP"})),
        )
    }
    async fn poll_pin() -> Json<Value> {
        Json(json!({"id": 1001, "authToken": "acct-setup"}))
    }
    async fn user() -> Json<Value> {
        Json(json!({"uuid": "plex-setup-uuid", "friendlyName": "Setup User"}))
    }
    async fn identity() -> Json<Value> {
        Json(json!({"MediaContainer": {"machineIdentifier": PLEX_MACHINE}}))
    }
    async fn resources() -> Json<Value> {
        Json(json!([
            {"clientIdentifier": PLEX_MACHINE, "provides": "server", "accessToken": "srv-token-setup"},
        ]))
    }
    Router::new()
        .route("/pins", post(create_pin))
        .route("/pins/{id}", get(poll_pin))
        .route("/user", get(user))
        .route("/identity", get(identity))
        .route("/resources", get(resources))
}

/// While the boot setup code is required, a Plex sign-in is refused before
/// a PIN is minted, and a poll cannot create the first admin. After setup it
/// signs in a plain user.
#[tokio::test]
async fn plex_cannot_become_first_admin_while_setup_code_is_required() {
    let code = OneTimeCode::mint().expect("setup code");
    let typed = code.spaced();
    let mock = serve(|_| setup_code_plex_router()).await;
    let e2e = E2e::open("plex-setup-code")
        .await
        .with_plex_tv(mock.clone())
        .with_setup_code(code);
    e2e.store
        .save_secret_blocking(PlexConnection {
            plex_url: mock,
            plex_token: Secret::new(PLEX_ADMIN_TOKEN),
            enabled: true,
            login_enabled: true,
            music_library_ids: Vec::new(),
        })
        .expect("plex settings save");
    let app = e2e.router_with_fresh_buckets();

    let (status, body, _) = call(app.clone(), "POST", "/api/v3/auth/plex/start", &[], None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["message"], json!(SETUP_CODE_REQUIRED));

    // A poll from a PIN started elsewhere cannot become the first admin.
    let (status, body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/plex/poll/login",
        &[],
        Some(json!({"pin_id": 1, "pin_secret": "bogus", "transport": "bearer"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["message"], json!(SETUP_CODE_REQUIRED));
    assert_eq!(row_count(&e2e, "SELECT COUNT(*) FROM auth_users"), 0);
    assert_eq!(row_count(&e2e, "SELECT COUNT(*) FROM user_connections"), 0);

    let (status, body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/setup",
        &[],
        Some(json!({
            "username": "owner",
            "password": "a long fresh password",
            "code": typed,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let (status, body, _) = call(app.clone(), "POST", "/api/v3/auth/plex/start", &[], None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body, _) = call(
        app,
        "POST",
        "/api/v3/auth/plex/poll/login",
        &[],
        Some(json!({
            "pin_id": body["pin_id"],
            "pin_secret": body["pin_secret"],
            "transport": "bearer",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["completed"], true, "{body}");
    assert_eq!(body["user"]["role"], "user", "{body}");
}

/// Stored `plex_settings` rows that enable Plex login without a valid Plex
/// URL and non-blank token (for example, from an older database) fail closed:
/// boot logs a warning, `/auth/providers` hides Plex, `/auth/plex/start`
/// answers 503 without touching plex.tv, and `/auth/plex/poll/login` answers
/// 503 without creating an account.
#[tokio::test]
async fn plex_login_fails_closed_without_valid_url_and_token() {
    use crate::common::logs::capture_logs;
    use droppedneedle_kernel::runtime_config::Section as _;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let hits = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&hits);
    let mock = serve(move |_| {
        let counted = Arc::clone(&counted);
        Router::new().fallback(move || {
            let counted = Arc::clone(&counted);
            async move {
                counted.fetch_add(1, Ordering::SeqCst);
                StatusCode::INTERNAL_SERVER_ERROR
            }
        })
    })
    .await;

    let cases: &[(&str, &str, &str)] = &[
        ("blank url", "", PLEX_ADMIN_TOKEN),
        ("invalid url", "ftp://plex:32400", PLEX_ADMIN_TOKEN),
        ("blank token", &mock, ""),
        ("whitespace token", &mock, "   "),
    ];

    for (label, url, token) in cases {
        let e2e = E2e::open("plex-fail-closed")
            .await
            .with_plex_tv(mock.clone());
        // Seed with login_enabled: false so ConfigStore encrypts `token`, then
        // rewrite the stored row directly to simulate a pre-fix database row.
        e2e.store
            .save_secret_blocking(PlexConnection {
                plex_url: String::new(),
                plex_token: Secret::new(*token),
                enabled: false,
                login_enabled: false,
                music_library_ids: Vec::new(),
            })
            .expect("seed token");
        let mut raw: Value = serde_json::from_str(
            &e2e.store
                .stored_text(PlexConnection::KEY)
                .expect("stored plex row"),
        )
        .expect("stored json");
        raw["plex_url"] = json!(url);
        raw["login_enabled"] = json!(true);
        e2e.store
            .replace_stored_for_test(PlexConnection::KEY, &raw.to_string())
            .expect("write pre-fix row");

        let (app, logs) = capture_logs(|| e2e.router_with_fresh_buckets());
        assert!(
            logs.contains("Plex login is enabled without a valid Plex server URL and token"),
            "{label}: expected boot warning, got logs:\n{logs}"
        );

        assert_eq!(
            providers(app.clone()).await["plex"],
            false,
            "{label}: providers must hide plex"
        );

        let before = hits.load(Ordering::SeqCst);
        let (status, body, _) =
            call(app.clone(), "POST", "/api/v3/auth/plex/start", &[], None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{label}: {body}");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            before,
            "{label}: start must not call plex.tv"
        );

        let (status, body, _) = call(
            app,
            "POST",
            "/api/v3/auth/plex/poll/login",
            &[],
            Some(json!({"pin_id": 1, "pin_secret": "any", "transport": "bearer"})),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{label}: {body}");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            before,
            "{label}: poll must not call plex.tv"
        );
        assert_eq!(
            row_count(&e2e, "SELECT COUNT(*) FROM auth_users"),
            0,
            "{label}: no user created"
        );
    }
}

/// Keeping the Plex media integration switched off (`enabled: false`) while
/// enabling `login_enabled: true` with a valid server URL and token still
/// offers Plex login and enforces server membership.
#[tokio::test]
async fn plex_login_works_with_media_integration_off_and_enforces_membership() {
    use std::sync::atomic::{AtomicI64, Ordering};

    let pin_seq = Arc::new(AtomicI64::new(2001));
    let mock = serve(move |_| {
        let pin_seq = Arc::clone(&pin_seq);
        let create_pin = move || {
            let pin_seq = Arc::clone(&pin_seq);
            async move {
                let id = pin_seq.fetch_add(1, Ordering::SeqCst);
                (StatusCode::CREATED, Json(json!({"id": id, "code": "LGIN"})))
            }
        };
        let poll_pin = |Path(id): Path<i64>| async move {
            Json(match id {
                2001 => json!({"id": 2001, "authToken": "acct-outsider"}),
                _ => json!({"id": id, "authToken": "acct-member"}),
            })
        };
        let user = |headers: HeaderMap| async move {
            match plex_token(&headers) {
                "acct-member" => Ok(Json(json!({"uuid": "plex-login-only-member", "friendlyName": "Member"}))),
                "acct-outsider" => Ok(Json(json!({"uuid": "plex-login-only-outsider", "username": "outsider"}))),
                _ => Err(StatusCode::UNAUTHORIZED),
            }
        };
        let resources = |headers: HeaderMap| async move {
            Json(match plex_token(&headers) {
                "acct-member" => json!([
                    {"clientIdentifier": PLEX_MACHINE, "provides": "server", "accessToken": "srv-token-login-only"},
                ]),
                _ => json!([]),
            })
        };
        let identity = |headers: HeaderMap| async move {
            if plex_token(&headers) != PLEX_ADMIN_TOKEN {
                return Err(StatusCode::UNAUTHORIZED);
            }
            Ok(Json(json!({"MediaContainer": {"machineIdentifier": PLEX_MACHINE}})))
        };
        Router::new()
            .route("/pins", post(create_pin))
            .route("/pins/{id}", get(poll_pin))
            .route("/user", get(user))
            .route("/resources", get(resources))
            .route("/identity", get(identity))
    })
    .await;

    let e2e = E2e::open("plex-login-only")
        .await
        .with_plex_tv(mock.clone());
    e2e.store
        .save_secret_blocking(PlexConnection {
            plex_url: mock,
            plex_token: Secret::new(PLEX_ADMIN_TOKEN),
            enabled: false,
            login_enabled: true,
            music_library_ids: Vec::new(),
        })
        .expect("plex login-only settings save");

    let app = e2e.router_with_fresh_buckets();
    assert_eq!(providers(app.clone()).await["plex"], true);

    // Outsider is denied 403 and creates no account.
    let (status, outsider, _) =
        call(app.clone(), "POST", "/api/v3/auth/plex/start", &[], None).await;
    assert_eq!(status, StatusCode::OK, "{outsider}");
    let (status, body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/plex/poll/login",
        &[],
        Some(json!({
            "pin_id": outsider["pin_id"],
            "pin_secret": outsider["pin_secret"],
            "transport": "bearer",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(row_count(&e2e, "SELECT COUNT(*) FROM auth_users"), 0);

    // Server member succeeds 200 and gets a session.
    let (status, member, _) = call(app.clone(), "POST", "/api/v3/auth/plex/start", &[], None).await;
    assert_eq!(status, StatusCode::OK, "{member}");
    let (status, body, _) = call(
        app,
        "POST",
        "/api/v3/auth/plex/poll/login",
        &[],
        Some(json!({
            "pin_id": member["pin_id"],
            "pin_secret": member["pin_secret"],
            "transport": "bearer",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["completed"], true, "{body}");
    assert!(
        body["token"].as_str().is_some_and(|t| !t.is_empty()),
        "{body}"
    );
    assert_eq!(row_count(&e2e, "SELECT COUNT(*) FROM auth_users"), 1);
}

// ---------------------------------------------------------------------------
// Last.fm account linking against a mock web service
// ---------------------------------------------------------------------------

const LASTFM_KEY: &str = "lfm-key";
const LASTFM_SECRET: &str = "lfm-secret";
const LASTFM_SESSION_KEY: &str = "lfm-session-key";

fn lastfm_router(_base: String) -> Router {
    async fn api(Query(params): Query<HashMap<String, String>>) -> (StatusCode, Json<Value>) {
        let mut signed: Vec<(&String, &String)> = params
            .iter()
            .filter(|(key, _)| *key != "format" && *key != "api_sig")
            .collect();
        signed.sort();
        let mut text: String = signed.iter().map(|(k, v)| format!("{k}{v}")).collect();
        text.push_str(LASTFM_SECRET);
        let expected = format!("{:x}", md5::compute(text.as_bytes()));
        if params.get("api_sig") != Some(&expected)
            || params.get("api_key").map(String::as_str) != Some(LASTFM_KEY)
        {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({"error": 13, "message": "Invalid method signature supplied"})),
            );
        }
        match (
            params.get("method").map(String::as_str),
            params.get("token").map(String::as_str),
        ) {
            (Some("auth.getToken"), _) => (StatusCode::OK, Json(json!({"token": "lfm-token"}))),
            (Some("auth.getSession"), Some("lfm-token")) => (
                StatusCode::OK,
                Json(
                    json!({"session": {"name": "jane_lfm", "key": LASTFM_SESSION_KEY, "subscriber": 0}}),
                ),
            ),
            _ => (
                StatusCode::FORBIDDEN,
                Json(json!({"error": 14, "message": "Unauthorized Token"})),
            ),
        }
    }
    Router::new().route("/2.0/", get(api))
}

#[tokio::test]
async fn lastfm_links_with_the_instance_key_and_binds_tokens_to_the_user() {
    let mock = serve(lastfm_router).await;
    let e2e = E2e::open("lastfm")
        .await
        .with_lastfm(format!("{mock}/2.0/"));
    // v2 model: the admin saves one app key pair for the whole instance.
    e2e.store
        .save_secret_blocking(LastFmSettings {
            enabled: true,
            api_key: Secret::new(LASTFM_KEY),
            shared_secret: Secret::new(LASTFM_SECRET),
        })
        .expect("lastfm settings save");
    // One app throughout: pending sign-in tokens live in its memory.
    let app = e2e.router();
    let (status, body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/setup",
        &[],
        Some(json!({
            "username": "jane", "password": "correct horse battery staple",
            "display_name": "Jane", "transport": "bearer",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let jane_id = body["user"]["id"].as_str().expect("user id").to_owned();
    let jane = bearer(body["token"].as_str().expect("bearer token"));
    let (status, body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/admin/users",
        &[("authorization", &jane)],
        Some(json!({"username": "bob", "password": "another long passphrase"})),
    )
    .await;
    assert!(status.is_success(), "{status}: {body}");
    let (status, body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/login",
        &[],
        Some(json!({"username": "bob", "password": "another long passphrase", "transport": "bearer"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let bob = bearer(body["token"].as_str().expect("bearer token"));

    // Jane links without any key of her own, as in v2.
    let (status, body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/me/connections/lastfm/token",
        &[("authorization", &jane)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["auth_url"],
        "https://www.last.fm/api/auth/?api_key=lfm-key&token=lfm-token"
    );
    let session = |who: &str, token: &str| {
        let (app, who, token) = (app.clone(), who.to_owned(), token.to_owned());
        async move {
            call(
                app,
                "POST",
                "/api/v3/me/connections/lastfm/session",
                &[("authorization", &who)],
                Some(json!({ "token": token })),
            )
            .await
        }
    };
    // Bob cannot claim the token Jane asked for.
    let (status, _, _) = session(&bob, "lfm-token").await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, body, _) = session(&jane, "lfm-token").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["username"], "jane_lfm");

    let stored: Vec<String> = e2e.db().column(
        "SELECT connection_data FROM user_connections WHERE service = 'lastfm'",
        [],
    );
    assert_eq!(stored.len(), 1);
    assert!(
        !stored[0].contains(LASTFM_SESSION_KEY),
        "the session key is sealed at rest"
    );

    // Scrobbling signs with the instance pair, since Jane has none.
    let users = e2e.users();
    let store = PlaybackStore::new(
        e2e.db().clone(),
        Arc::new(droppedneedle_kernel::ids::UuidGenerator),
        droppedneedle_media::playback::listening::ListeningStore::new(
            e2e.db().clone(),
            users.crypto.clone(),
            Arc::new(droppedneedle_kernel::clock::SystemClock),
        ),
        droppedneedle_kernel::jobs::queue::JobQueue::new(
            e2e.db().clone(),
            Arc::new(droppedneedle_kernel::clock::SystemClock),
        ),
    );
    let signing = store
        .lastfm_session(&jane_id, &users.lastfm_switch)
        .expect("jane scrobbles");
    assert_eq!(
        (
            signing.api_key.as_str(),
            signing.shared_secret.as_str(),
            signing.session_key.as_str()
        ),
        (LASTFM_KEY, LASTFM_SECRET, LASTFM_SESSION_KEY)
    );
}

// ---------------------------------------------------------------------------
// Wire goldens and v2-import building blocks
// ---------------------------------------------------------------------------

/// The outbound sign-in bytes: the OIDC authorize URL (param order and
/// form encoding), the Emby auth header and the Plex auth URL.
#[test]
fn federated_wire_goldens_hold() {
    let config = OidcConfig {
        enabled: true,
        issuer: "https://idp.test".to_owned(),
        client_id: "droppedneedle".to_owned(),
        client_secret: None,
        redirect_uri: "https://music.test/api/v3/auth/oidc/callback".to_owned(),
        scopes: "openid profile email".to_owned(),
        ..OidcConfig::default()
    };
    let url = authorize_url(
        "https://idp.test/authorize",
        &config,
        &AuthorizeParams {
            state: "state 1",
            challenge: "ch+llenge",
            nonce: "n/1?a=b~c",
        },
    );
    assert_eq!(
        url,
        "https://idp.test/authorize?response_type=code&client_id=droppedneedle&redirect_uri=https%3A%2F%2Fmusic.test%2Fapi%2Fv3%2Fauth%2Foidc%2Fcallback&scope=openid+profile+email&state=state+1&code_challenge=ch%2Bllenge&code_challenge_method=S256&nonce=n%2F1%3Fa%3Db%7Ec",
        "authorize URL"
    );
    assert_eq!(
        emby_auth_header("dev-1"),
        "MediaBrowser Client=\"DroppedNeedle\", Device=\"DroppedNeedle\", DeviceId=\"dev-1\", Version=\"1.4.0\"",
        "emby auth header"
    );
    assert_eq!(
        plex_auth_url("client-1", "ABCD"),
        "https://app.plex.tv/auth#?clientID=client-1&code=ABCD&context%5Bdevice%5D%5Bproduct%5D=DroppedNeedle",
        "plex auth url"
    );
}

#[test]
fn claims_normalisation_keeps_v2_fallback_chain() {
    let base = RawClaims {
        sub: Some("s".to_owned()),
        ..RawClaims::default()
    };
    let name = |raw: RawClaims| normalise_claims(&raw).expect("claims").name;
    assert_eq!(name(base.clone()), "OIDC User");
    assert_eq!(
        name(RawClaims {
            email: Some("Local.Part@x.test".to_owned()),
            ..base.clone()
        }),
        "Local.Part"
    );
    assert_eq!(
        name(RawClaims {
            nickname: Some("nick".to_owned()),
            preferred_username: Some("pref".to_owned()),
            ..base.clone()
        }),
        "pref"
    );
    assert!(
        normalise_claims(&RawClaims::default()).is_err(),
        "sub is required"
    );
}

#[tokio::test]
async fn federated_username_derivation_prefers_email_local_part() {
    // Every provider runs the email-first rule, so jane.doe@ beats any
    // display name.
    assert_eq!(
        username_base(Some("jane.doe@example.com"), "Jane Q. Elsewhere"),
        "jane.doe"
    );
    assert_eq!(
        username_base(Some("no-at-sign"), "Display Name"),
        "Display-Name"
    );
    assert_eq!(username_base(None, "!!!"), "user");
    // v2's slug charset: other bytes become one `-`, ends trimmed.
    assert_eq!(slugify("a/b\\c@d:e"), "a-b-c-d-e");
    assert_eq!(slugify("!!!"), "");
    assert_eq!(slugify("-._-x-._-"), "x");
    let rig = AuthRig::new("federated-username").await;
    assert_eq!(
        derive_username(
            &rig.auth.federated,
            Some("jane.doe@example.com"),
            "Jane Q. Elsewhere"
        )
        .await
        .unwrap(),
        ("jane.doe".to_owned(), "jane.doe".to_owned())
    );
}

#[tokio::test]
async fn unverified_email_never_claims_an_existing_account() {
    let rig = AuthRig::new("federated-email").await;
    let users = &rig.auth.federated;
    let profile = |uid: &str, verified: bool| FederatedProfile {
        provider_uid: uid.to_owned(),
        display_name: "Sam".to_owned(),
        email: Some("sam@example.com".to_owned()),
        email_verified: verified,
        avatar_url: None,
        token_json: "{}".to_owned(),
    };
    let owner = find_or_create_federated_user(users, "oidc", &profile("u1", true))
        .await
        .unwrap();
    let intruder = find_or_create_federated_user(users, "plex", &profile("u2", false))
        .await
        .unwrap();
    assert_ne!(owner.id, intruder.id);
    assert_eq!(intruder.email, None, "an unverified address is not stored");
    assert_eq!(
        (owner.username.as_str(), intruder.username.as_str()),
        ("sam", "sam-2")
    );
    assert_eq!(intruder.role, "user");
    let linked = find_or_create_federated_user(users, "jellyfin", &profile("u3", true))
        .await
        .unwrap();
    assert_eq!(linked.id, owner.id, "a verified address links");
}

const _: () = assert!(!SESSIONS_SURVIVE_IMPORT);

#[tokio::test]
async fn old_sessions_die_on_import_while_new_logins_work() {
    let rig = AuthRig::new("federated-import").await;
    let user = rig.seed_user("imma", Role::User).await;
    let is_live = |token: String| {
        let sessions = rig.auth.sessions.clone();
        let now_unix = rig.platform.clock.now_unix();
        async move {
            sessions
                .lookup_valid(&tokens::hash_token(&token), now_unix)
                .await
                .expect("session lookup")
                .is_some()
        }
    };
    let issuer = &rig.auth.sessions;
    let live = issuer.issue_session(&user.id, None).await.unwrap();
    assert!(is_live(live.clone()).await);

    // A v2 export carries no sessions and the import writes none, so a
    // session from before it cannot be there afterwards. Revoking them here
    // puts the database in that state.
    rig.auth
        .sessions
        .revoke_all_for_user(&user.id)
        .await
        .expect("sessions revoke");
    assert!(!is_live(live).await);

    // A bcrypt hash of "pw" (cost 4), as a v2 export carries it.
    let stored = StoredPassword {
        scheme: "bcrypt".to_owned(),
        hash: "$2b$04$jasNbzyCrlGnpLmSJ93S8e3y4R4XBRilquRHOhpR6sUbBsNGR4Bku".to_owned(),
    };
    assert!(matches!(
        rig.auth.passwords.verify("pw", Some(&stored)),
        Verdict::Verified { .. }
    ));
    let relogin = issuer.issue_session(&user.id, None).await.unwrap();
    assert!(is_live(relogin).await);
}

#[tokio::test]
async fn imported_app_passwords_verify_on_both_compat_paths() {
    use droppedneedle_auth::compat_auth::jellyfin;
    use droppedneedle_auth::compat_auth::subsonic;

    let rig = AuthRig::new("federated-app-passwords").await;
    let user = rig.seed_user("imma", Role::User).await;
    rig.seed_app_password(&user.id, "imported-secret-1").await;
    let passwords = rig.compat_passwords();

    let salt = "salty";
    let token = subsonic::md5_hex(&format!("imported-secret-1{salt}"));
    let params = subsonic::SubsonicParams::new(vec![
        ("u", "imma"),
        ("t", &token),
        ("s", salt),
        ("c", "symfonium"),
    ]);
    let principal = subsonic::authenticate(&passwords, &params).await.unwrap();
    assert_eq!(principal.user_id, "user-imma");

    let hexed = format!("enc:{}", hex::encode(b"imported-secret-1"));
    let params = subsonic::SubsonicParams::new(vec![("u", "Imma"), ("p", &hexed)]);
    let principal = subsonic::authenticate(&passwords, &params).await.unwrap();
    assert_eq!(principal.user_id, "user-imma");

    let user = jellyfin::resolve_token(&passwords, Some("imported-secret-1"))
        .await
        .unwrap();
    assert_eq!(user.id, "user-imma");
}

#[tokio::test]
async fn plex_poll_connect_requires_admin() {
    use crate::auth_e2e::{login, setup_admin};

    // Private PIN counter so this test never collides with `plex_router`'s
    // shared PIN counter in `plex_pins_are_bound_to_their_starter_and_gate_membership`.
    fn connect_plex_router(_base: String) -> Router {
        use std::sync::atomic::{AtomicI64, Ordering};
        let next = Arc::new(AtomicI64::new(9001));
        let create_pin = {
            let next = Arc::clone(&next);
            move || {
                let id = next.fetch_add(1, Ordering::Relaxed);
                async move {
                    (
                        StatusCode::CREATED,
                        Json(json!({ "id": id, "code": "CONN" })),
                    )
                }
            }
        };
        let poll_pin = |axum::extract::Path(id): axum::extract::Path<i64>| async move {
            Json(json!({ "id": id, "authToken": "acct-connect" }))
        };
        Router::new()
            .route("/pins", post(create_pin))
            .route("/pins/{id}", get(poll_pin))
    }

    let mock = serve(connect_plex_router).await;
    let e2e = E2e::open("plex-poll-connect-admin")
        .await
        .with_plex_tv(mock.clone());
    let app = e2e.router_with_fresh_buckets();

    // First admin sets up the server and creates a second admin and a trusted user.
    let (admin1, admin1_token) =
        setup_admin(app.clone(), "admin1", "Correct-Horse-Battery-1!", "bearer").await;
    let admin1_id = admin1["id"].as_str().unwrap().to_owned();
    let admin1_auth = bearer(admin1_token.as_str().unwrap());

    for (username, role) in [("admin2", "admin"), ("curator", "trusted")] {
        let (status, body, _) = call(
            app.clone(),
            "POST",
            "/api/v3/admin/users",
            &[("authorization", &admin1_auth)],
            Some(json!({
                "username": username,
                "password": "Correct-Horse-Battery-2!",
                "role": role,
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }
    let (status, admin2_login, _) =
        login(app.clone(), "admin2", "Correct-Horse-Battery-2!", "bearer").await;
    assert_eq!(status, StatusCode::OK, "{admin2_login}");
    let admin2_auth = bearer(admin2_login["token"].as_str().unwrap());

    let (status, curator_login, _) =
        login(app.clone(), "curator", "Correct-Horse-Battery-2!", "bearer").await;
    assert_eq!(status, StatusCode::OK, "{curator_login}");
    let curator_auth = bearer(curator_login["token"].as_str().unwrap());

    // admin1 starts a connect PIN (pin 9001 resolves to "acct-connect" on the mock).
    let (status, started, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/plex/start/connect",
        &[("authorization", &admin1_auth)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let pin_id = started["pin_id"].as_i64().unwrap();
    let pin_secret = started["pin_secret"].as_str().unwrap().to_owned();

    // admin2 demotes admin1 to a plain user before admin1 polls for the raw auth token.
    let (status, body, _) = call(
        app.clone(),
        "PUT",
        &format!("/api/v3/admin/users/{admin1_id}/role"),
        &[("authorization", &admin2_auth)],
        Some(json!({ "role": "user" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Demoted admin1 MUST be refused with 403 and NEVER receive the raw auth_token.
    let (status, body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/plex/poll/connect",
        &[("authorization", &admin1_auth)],
        Some(json!({ "pin_id": pin_id, "pin_secret": pin_secret })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "demoted admin must be refused on plex/poll/connect: {body}"
    );
    assert!(
        body.get("auth_token").is_none(),
        "auth_token must not leak to demoted user: {body}"
    );

    // Trusted curator is also refused by the admin extractor.
    let (status, body, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/plex/poll/connect",
        &[("authorization", &curator_auth)],
        Some(json!({ "pin_id": pin_id, "pin_secret": pin_secret })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], json!("FORBIDDEN"), "{body}");

    // Active admin2 can still start and poll a connect PIN.
    let (status, started2, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/plex/start/connect",
        &[("authorization", &admin2_auth)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{started2}");
    let (status, polled2, _) = call(
        app.clone(),
        "POST",
        "/api/v3/auth/plex/poll/connect",
        &[("authorization", &admin2_auth)],
        Some(json!({
            "pin_id": started2["pin_id"],
            "pin_secret": started2["pin_secret"],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{polled2}");
    assert_eq!(polled2["completed"], json!(true));
    assert!(
        polled2["auth_token"]
            .as_str()
            .is_some_and(|t| !t.is_empty())
    );
}
