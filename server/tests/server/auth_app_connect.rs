//! App connect: a native app signs in through the browser and trades a
//! one-time code and its PKCE verifier at an OAuth 2.0 token endpoint for
//! a registered client's configured credential.
//!
//! The journey runs the whole flow through `create_app` with a cookie
//! session, the origin check and the request limiter, and signs in to
//! Subsonic or the native API with the result. The refusal table drives the routes over the
//! auth rig and its manual clock.

use axum::{
    Router,
    body::Body,
    http::{HeaderMap, Request, StatusCode},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use droppedneedle_auth::app_connect::routes::*;
use droppedneedle_auth::app_connect::{AppConnectService, CODE_TTL_SECS};
use droppedneedle_auth::compat_auth::prod::CompatPasswords;
use droppedneedle_auth::compat_auth::subsonic::{SubsonicParams, authenticate};
use droppedneedle_auth::session::store::SessionKind;
use droppedneedle_auth::session::tokens::SESSION_MAX_AGE_SECS;
use droppedneedle_auth::users::Role;
use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_kernel::runtime_config::sections::AppConnect;
use ring::rand::{SecureRandom as _, SystemRandom};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt as _;

use crate::auth_e2e::{E2e, HOST, login, set_cookie_token, setup_admin};
use crate::common::auth::{AuthRig, test_principal, with_test_principal};

const CLIENT: &str = "my-player";
const REDIRECT: &str = "com.example.player:/connect";
const STATE: &str = "app state/1";
const ORIGIN: &str = "http://e2e.test";
const TOKEN: &str = "/api/v3/auth/app-connect/token";
const AUTHORIZE: &str = "/api/v3/auth/app-connect/authorize";

/// A fresh PKCE pair, made the way an app makes one: 32 random bytes as
/// the verifier, its SHA-256 as the challenge.
fn pkce() -> (String, String) {
    let mut bytes = [0u8; 32];
    SystemRandom::new().fill(&mut bytes).unwrap();
    let verifier = URL_SAFE_NO_PAD.encode(bytes);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

fn apps() -> AppConnect {
    // Instances configured before credential kinds existed stored exactly these fields.
    serde_json::from_value(json!({ "clients": [{
        "client_id": CLIENT,
        "name": "My Player",
        "redirect_uris": [REDIRECT],
    }] }))
    .unwrap()
}

fn connect_request(challenge: &str) -> Value {
    json!({
        "response_type": "code",
        "client_id": CLIENT,
        "redirect_uri": REDIRECT,
        "code_challenge": challenge,
        "code_challenge_method": "S256",
        "state": STATE,
        "name": "Pixel 9",
    })
}

/// The page's Allow body for an app-password app: the request and the
/// kind it showed.
fn authorize_body(challenge: &str) -> Value {
    let mut body = connect_request(challenge);
    body["confirmed_credential_kind"] = json!("app_password");
    body
}

fn encode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

/// `pairs` as a query string or form body.
fn form(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(key, value)| format!("{key}={}", encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// `request` as the `/connect` page's query.
fn request_uri(request: &Value) -> String {
    let pairs: Vec<(&str, &str)> = request
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str().unwrap()))
        .collect();
    format!("/api/v3/auth/app-connect/request?{}", form(&pairs))
}

/// The form an app sends to trade `code`.
fn trade_form(code: &str, verifier: &str) -> String {
    client_trade_form(CLIENT, code, verifier)
}

fn client_trade_form(client_id: &str, code: &str, verifier: &str) -> String {
    form(&[
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", REDIRECT),
        ("client_id", client_id),
        ("code_verifier", verifier),
    ])
}

/// The one query value `key` of a redirect, decoded.
fn param(redirect: &str, key: &str) -> Option<String> {
    let query = redirect.split_once('?')?.1;
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
}

enum Payload {
    None,
    Json(Value),
    Form(String),
}

async fn send(
    app: Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    payload: Payload,
) -> (StatusCode, Value, HeaderMap) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", HOST);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let body = match payload {
        Payload::None => Body::empty(),
        Payload::Json(json) => {
            builder = builder.header("content-type", "application/json");
            Body::from(json.to_string())
        }
        Payload::Form(form) => {
            builder = builder.header("content-type", "application/x-www-form-urlencoded");
            Body::from(form)
        }
    };
    let response = app.oneshot(builder.body(body).unwrap()).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        headers,
    )
}

fn refused(error: &str) -> (StatusCode, Value) {
    (StatusCode::BAD_REQUEST, json!({ "error": error }))
}

/// The whole flow through the real app: off until an admin lists the app,
/// a cookie session allows it (with the origin check), the app trades the
/// code with no session, Subsonic takes the result, signing in again on the
/// device replaces it, and the limiter holds the public trade to its own
/// budget.
#[tokio::test]
async fn journey_app_connect_through_the_app() {
    let e2e = E2e::open("app-connect").await;
    let app = e2e.router();
    let (owner, session) =
        setup_admin(app.clone(), "e2e-owner", "e2e-owner-password-1", "cookie").await;
    let cookie = format!("droppedneedle_sid={}", session.as_str().unwrap());
    let signed_in = [("cookie", cookie.as_str()), ("origin", ORIGIN)];
    let (verifier, challenge) = pkce();
    let compat = CompatPasswords::new(e2e.users(), e2e.crypto());

    let trade = |code: &str| {
        send(
            app.clone(),
            "POST",
            TOKEN,
            &[],
            Payload::Form(trade_form(code, &verifier)),
        )
    };
    let (status, body, _) = trade("never-issued").await;
    assert_eq!((status, body), refused("invalid_client"), "off");

    // The admin lists the app. The harness gives the settings route a store
    // of its own, so the app's store gets it directly, as the one
    // production store would.
    let (status, body, _) = send(
        app.clone(),
        "PUT",
        "/api/v3/settings/app-connect",
        &signed_in,
        Payload::Json(serde_json::to_value(apps()).unwrap()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    e2e.store.save_blocking(apps()).unwrap();

    let (status, view, _) = send(
        app.clone(),
        "GET",
        &request_uri(&connect_request(&challenge)),
        &signed_in,
        Payload::None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(
        view,
        json!({
            "client_id": CLIENT,
            "client_name": "My Player",
            "credential_kind": "app_password",
            "device_name": "Pixel 9",
            "password_name": "My Player · Pixel 9",
            "replaces_existing": false,
            "at_limit": false,
            "cancel_redirect": "com.example.player:/connect?error=access_denied&state=app%20state%2F1",
        })
    );

    // A cookie allow from another origin is refused by the session gate.
    let (status, _, _) = send(
        app.clone(),
        "POST",
        AUTHORIZE,
        &[("cookie", &cookie), ("origin", "http://evil.test")],
        Payload::Json(authorize_body(&challenge)),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let allow = || async {
        let (status, allowed, headers) = send(
            app.clone(),
            "POST",
            AUTHORIZE,
            &signed_in,
            Payload::Json(authorize_body(&challenge)),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{allowed}");
        assert_eq!(headers["cache-control"], "no-store");
        let redirect = allowed["redirect"].as_str().unwrap();
        assert!(redirect.starts_with("com.example.player:/connect?code="));
        assert_eq!(param(redirect, "state").as_deref(), Some(STATE));
        param(redirect, "code").unwrap()
    };
    let code = allow().await;
    let (status, minted, headers) = trade(&code).await;
    assert_eq!(status, StatusCode::OK, "{minted}");
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(headers["pragma"], "no-cache");
    assert_eq!(minted["token_type"], json!("Bearer"));
    assert_eq!(minted["username"], json!("e2e-owner"));
    assert!(minted.get("expires_in").is_none());
    assert_eq!(minted["credential_kind"], json!("app_password"));
    let first = minted["access_token"].as_str().unwrap().to_owned();

    // A code trades once.
    let (status, body, _) = trade(&code).await;
    assert_eq!((status, body), refused("invalid_grant"));

    // Listed under the user's app passwords like one made by hand, and
    // Subsonic takes it as the user.
    let (_, listed, _) = send(
        app.clone(),
        "GET",
        "/api/v3/me/app-passwords",
        &signed_in,
        Payload::None,
    )
    .await;
    assert_eq!(
        listed["app_passwords"][0]["name"],
        json!("My Player · Pixel 9"),
        "{listed}"
    );
    let principal = authenticate(
        &compat,
        &SubsonicParams::new(vec![("apiKey", first.as_str())]),
    )
    .await
    .expect("the access token is an app password");
    assert_eq!(principal.user_id, owner["id"].as_str().unwrap());

    // Signing in again on the same device replaces the password.
    let code = allow().await;
    let (status, minted, _) = trade(&code).await;
    assert_eq!(status, StatusCode::OK, "{minted}");
    let second = minted["access_token"].as_str().unwrap();
    assert!(
        authenticate(
            &compat,
            &SubsonicParams::new(vec![("apiKey", first.as_str())])
        )
        .await
        .is_err(),
        "the old one is revoked"
    );
    assert!(
        authenticate(&compat, &SubsonicParams::new(vec![("apiKey", second)]))
            .await
            .is_ok()
    );

    // The public trade has its own small budget per address.
    let mut limited = None;
    for _ in 0..20 {
        let (status, _, headers) = trade("guess").await;
        if status == StatusCode::TOO_MANY_REQUESTS {
            limited = Some(headers);
            break;
        }
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    assert!(
        limited
            .expect("the trade is limited")
            .contains_key("retry-after")
    );
}

struct Rig {
    rig: AuthRig,
    service: AppConnectService,
}

impl Rig {
    async fn new(tag: &str) -> Self {
        let rig = AuthRig::new(tag).await;
        rig.config.save_blocking(apps()).unwrap();
        let service = AppConnectService::new(rig.deps.clone(), rig.config.live());
        Self { rig, service }
    }

    fn router(&self, user_id: &str, kind: SessionKind) -> Router {
        let app = Routes::new()
            .user(routes!(app_connect_request_handler))
            .user(routes!(app_connect_authorize_handler))
            .public(routes!(app_connect_token_handler))
            .with_state(self.service.clone())
            .into_router();
        with_test_principal(app, test_principal(user_id, Role::User, "sess-1", kind))
    }

    async fn call(
        &self,
        user_id: &str,
        method: &str,
        uri: &str,
        payload: Payload,
    ) -> (StatusCode, Value) {
        let (status, body, _) = send(
            self.router(user_id, SessionKind::Standard),
            method,
            uri,
            &[],
            payload,
        )
        .await;
        (status, body)
    }

    /// Allow a request with `challenge` for `user_id`; the code handed back.
    async fn code_for(&self, user_id: &str, challenge: &str) -> String {
        let (status, body) = self
            .call(
                user_id,
                "POST",
                AUTHORIZE,
                Payload::Json(authorize_body(challenge)),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        param(body["redirect"].as_str().unwrap(), "code").unwrap()
    }

    async fn trade(&self, form: String) -> (StatusCode, Value) {
        self.call("nobody", "POST", TOKEN, Payload::Form(form))
            .await
    }

    async fn live_names(&self, user_id: &str) -> Vec<String> {
        let rows = self.rig.deps.app_passwords.list_active_by_user(user_id);
        rows.await
            .unwrap()
            .into_iter()
            .map(|row| row.name)
            .collect()
    }
}

/// Each way a trade or an allow is refused, and that a refused trade burns
/// its code and mints nothing.
#[tokio::test]
async fn app_connect_refusals() {
    let rig = Rig::new("app-connect-refusals").await;
    let molly = rig.rig.seed_user("molly", Role::User).await;
    let other = rig.rig.seed_user("other", Role::User).await;
    let (verifier, challenge) = pkce();
    let (other_verifier, _) = pkce();

    // Wrong verifier, then the right one: the code went with the first try.
    let code = rig.code_for(&molly.id, &challenge).await;
    assert_eq!(
        rig.trade(trade_form(&code, &other_verifier)).await,
        refused("invalid_grant")
    );
    assert_eq!(
        rig.trade(trade_form(&code, &verifier)).await,
        refused("invalid_grant"),
        "a refused trade burns the code"
    );

    // Expired after two minutes.
    let code = rig.code_for(&molly.id, &challenge).await;
    rig.rig.clock().advance(CODE_TTL_SECS * 1000);
    assert_eq!(
        rig.trade(trade_form(&code, &verifier)).await,
        refused("invalid_grant")
    );

    // A code traded at another address than it was sent to.
    let code = rig.code_for(&molly.id, &challenge).await;
    let elsewhere = form(&[
        ("grant_type", "authorization_code"),
        ("code", &code),
        ("redirect_uri", "com.example.player:/other"),
        ("client_id", CLIENT),
        ("code_verifier", &verifier),
    ]);
    assert_eq!(rig.trade(elsewhere).await, refused("invalid_grant"));

    // A code mints for the user who allowed it, whoever trades it, and
    // no other account gains a password.
    let code = rig.code_for(&molly.id, &challenge).await;
    let (status, body) = rig.trade(trade_form(&code, &verifier)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["username"], json!("molly"));
    assert_eq!(rig.live_names(&molly.id).await, ["My Player · Pixel 9"]);
    assert!(rig.live_names(&other.id).await.is_empty());

    // An unlisted address is refused with nothing handed back.
    let mut unlisted = connect_request(&challenge);
    unlisted["redirect_uri"] = json!("https://evil.example/");
    let (status, body) = rig
        .call(&molly.id, "GET", &request_uri(&unlisted), Payload::None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["details"], Value::Null, "{body}");
    let mut unlisted_allow = unlisted;
    unlisted_allow["confirmed_credential_kind"] = json!("app_password");
    let (status, _) = rig
        .call(&molly.id, "POST", AUTHORIZE, Payload::Json(unlisted_allow))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A listed app that asks for something other than a code gets the
    // error handed back to it.
    let mut implicit = connect_request(&challenge);
    implicit["response_type"] = json!("token");
    let (status, body) = rig
        .call(&molly.id, "GET", &request_uri(&implicit), Payload::None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"]["details"]["redirect"],
        json!("com.example.player:/connect?error=unsupported_response_type&state=app%20state%2F1")
    );

    // A device session cannot mint a permanent credential.
    let (status, _, _) = send(
        rig.router(&molly.id, SessionKind::Companion),
        "POST",
        AUTHORIZE,
        &[],
        Payload::Json(authorize_body(&challenge)),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // What is not a trade.
    let code = rig.code_for(&molly.id, &challenge).await;
    let password_grant = trade_form(&code, &verifier)
        .replace("grant_type=authorization_code", "grant_type=password");
    assert_eq!(
        rig.trade(password_grant).await,
        refused("unsupported_grant_type")
    );
    let twice = format!("{}&code=again", trade_form(&code, &verifier));
    assert_eq!(rig.trade(twice).await, refused("invalid_request"));
    let as_json = json!({
        "grant_type": "authorization_code",
        "code": code,
        "redirect_uri": REDIRECT,
        "client_id": CLIENT,
        "code_verifier": verifier,
    });
    assert_eq!(
        rig.call("nobody", "POST", TOKEN, Payload::Json(as_json))
            .await,
        refused("invalid_request")
    );
    let stranger = trade_form(&code, &verifier).replace(CLIENT, "stranger");
    assert_eq!(rig.trade(stranger).await, refused("invalid_client"));
    assert_eq!(
        rig.live_names(&molly.id).await,
        ["My Player · Pixel 9"],
        "nothing refused minted"
    );

    // Off: the page's routes are 404 and every app is unknown.
    rig.rig.config.save_blocking(AppConnect::default()).unwrap();
    let (status, _) = rig
        .call(
            &molly.id,
            "GET",
            &request_uri(&connect_request(&challenge)),
            Payload::None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = rig
        .call(
            &molly.id,
            "POST",
            AUTHORIZE,
            Payload::Json(authorize_body(&challenge)),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        rig.trade(trade_form("any", &verifier)).await,
        refused("invalid_client")
    );
}

fn native_apps(client_ids: &[&str]) -> AppConnect {
    // Use the settings wire representation an instance admin saves.
    let clients: Vec<_> = client_ids
        .iter()
        .map(|id| {
            json!({
                "client_id": id,
                "name": "My Player",
                "redirect_uris": [REDIRECT],
                "credential_kind": "device_session",
            })
        })
        .collect();
    serde_json::from_value(json!({ "clients": clients })).unwrap()
}

/// Follow the handoff and return the bearer header exactly as a native client would use it.
async fn native_bearer(app: &Router, browser: &[(&str, &str)], client_id: &str) -> String {
    let (verifier, challenge) = pkce();
    let mut request = connect_request(&challenge);
    request["client_id"] = json!(client_id);
    let (status, view, _) = send(
        app.clone(),
        "GET",
        &request_uri(&request),
        browser,
        Payload::None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["credential_kind"], "device_session");
    request["confirmed_credential_kind"] = view["credential_kind"].clone();
    let (status, allowed, headers) = send(
        app.clone(),
        "POST",
        AUTHORIZE,
        browser,
        Payload::Json(request),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["cache-control"], "no-store");
    let redirect = allowed["redirect"].as_str().expect("redirect");
    assert_eq!(param(redirect, "state").as_deref(), Some(STATE));
    let code = param(redirect, "code").expect("code in redirect");
    let (status, token, headers) = send(
        app.clone(),
        "POST",
        TOKEN,
        &[],
        Payload::Form(client_trade_form(client_id, &code, &verifier)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(headers["pragma"], "no-cache");
    assert_eq!(token["token_type"], "Bearer");
    assert_eq!(token["expires_in"], SESSION_MAX_AGE_SECS);
    assert_eq!(token["credential_kind"], "device_session");
    format!(
        "Bearer {}",
        token["access_token"].as_str().expect("access token")
    )
}

#[tokio::test]
async fn journey_app_connect_device_session() {
    const SECOND: &str = "another-player";
    let (e2e, clock) = E2e::with_manual_clock("native-app-connect").await;
    let app = e2e.router();
    let (_, session) = setup_admin(app.clone(), "owner", "owner-password-1234", "bearer").await;
    let admin_bearer = format!("Bearer {}", session.as_str().unwrap());
    let admin = [("authorization", admin_bearer.as_str())];
    let (status, listener, _) = send(
        app.clone(),
        "POST",
        "/api/v3/admin/users",
        &admin,
        Payload::Json(json!({"username": "listener", "password": "listener-password-1234"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _, headers) =
        login(app.clone(), "listener", "listener-password-1234", "cookie").await;
    assert_eq!(status, StatusCode::OK);
    let cookie = format!(
        "droppedneedle_sid={}",
        set_cookie_token(&headers).expect("cookie")
    );
    let browser = [("cookie", cookie.as_str()), ("origin", ORIGIN)];
    e2e.store
        .save_blocking(native_apps(&[CLIENT, SECOND]))
        .unwrap();

    // A manually minted session can have exactly the same visible label.
    let (status, manual, _) = send(
        app.clone(),
        "POST",
        "/api/v3/auth/device-sessions",
        &browser,
        Payload::Json(json!({"label": "My Player · Pixel 9"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let manual = format!("Bearer {}", manual["token"].as_str().unwrap());

    // Same display name and device name across two separate registrations.
    let first = native_bearer(&app, &browser, CLIENT).await;
    // These are separate sign-ins. Allow the per-address budget to refill
    // between them, as it would while a person opens the next app.
    clock.advance(3_000);
    let second = native_bearer(&app, &browser, SECOND).await;
    clock.advance(3_000);
    let replacement = native_bearer(&app, &browser, CLIENT).await;
    let me = |bearer: String| {
        let app = app.clone();
        async move {
            let (status, body, _) = send(
                app,
                "GET",
                "/api/v3/me",
                &[("authorization", &bearer)],
                Payload::None,
            )
            .await;
            (status, body["id"].clone())
        }
    };
    assert_eq!(me(first).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(
        me(second.clone()).await,
        (StatusCode::OK, listener["id"].clone())
    );
    assert_eq!(
        me(replacement.clone()).await,
        (StatusCode::OK, listener["id"].clone())
    );
    let (_, listed, _) = send(
        app.clone(),
        "GET",
        "/api/v3/me/app-passwords",
        &browser,
        Payload::None,
    )
    .await;
    assert_eq!(listed["app_passwords"], json!([]));

    // Identify the current device session using that device's own token.
    let device = [("authorization", replacement.as_str())];
    let (status, _, _) = send(
        app.clone(),
        "GET",
        "/api/v3/admin/users",
        &device,
        Payload::None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "the app keeps the listener's role"
    );

    let (status, listed, _) = send(
        app.clone(),
        "GET",
        "/api/v3/auth/sessions",
        &device,
        Payload::None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let sessions = listed["sessions"].as_array().unwrap();
    assert_eq!(
        sessions
            .iter()
            .filter(|row| row["kind"] == "companion")
            .count(),
        3
    );
    let current = sessions.iter().find(|row| row["current"] == true).unwrap();
    assert_eq!(current["kind"], "companion");
    let uri = format!("/api/v3/auth/sessions/{}", current["id"].as_str().unwrap());
    let (status, _, _) = send(
        app.clone(),
        "POST",
        "/api/v3/auth/device-sessions",
        &device,
        Payload::Json(json!({"label": "another device"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _, _) = send(app.clone(), "DELETE", &uri, &admin, Payload::None).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "own-session revocation is scoped to the caller"
    );
    let (status, _, _) = send(app.clone(), "DELETE", &uri, &browser, Payload::None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(me(replacement).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(me(second).await.0, StatusCode::OK);
    assert_eq!(me(manual).await.0, StatusCode::OK);
}

#[tokio::test]
async fn app_connect_consent_is_bound_to_the_registered_kind() {
    let rig = Rig::new("app-connect-credential-kind").await;
    let user = rig.rig.seed_user("molly", Role::User).await;
    let (verifier, challenge) = pkce();
    let password_code = rig.code_for(&user.id, &challenge).await;
    rig.rig
        .config
        .save_blocking(native_apps(&[CLIENT]))
        .unwrap();
    assert_eq!(
        rig.trade(trade_form(&password_code, &verifier)).await,
        refused("invalid_grant")
    );

    // A stale confirmation is rejected even when the client ID and
    // redirect have stayed the same.
    let mut request = connect_request(&challenge);
    request["confirmed_credential_kind"] = json!("app_password");
    let (status, _, _) = send(
        rig.router(&user.id, SessionKind::Standard),
        "POST",
        AUTHORIZE,
        &[],
        Payload::Json(request.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    request["confirmed_credential_kind"] = json!("device_session");
    let (status, _, _) = send(
        rig.router(&user.id, SessionKind::Companion),
        "POST",
        AUTHORIZE,
        &[],
        Payload::Json(request.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, allowed) = rig
        .call(&user.id, "POST", AUTHORIZE, Payload::Json(request))
        .await;
    assert_eq!(status, StatusCode::OK);
    let code = param(allowed["redirect"].as_str().unwrap(), "code").unwrap();
    rig.rig.config.save_blocking(apps()).unwrap();
    assert_eq!(
        rig.trade(trade_form(&code, &verifier)).await,
        refused("invalid_grant")
    );
    assert!(rig.live_names(&user.id).await.is_empty());
}

/// The consent view reports the cap, but grants already issued still have to
/// obey it when their token trades arrive together.
#[tokio::test]
async fn app_connect_device_session_limit() {
    let rig = Rig::new("app-connect-device-cap").await;
    let user = rig.rig.seed_user("molly", Role::User).await;
    rig.rig
        .config
        .save_blocking(native_apps(&[CLIENT]))
        .unwrap();

    let allow = |name: String| {
        let rig = &rig;
        let user_id = &user.id;
        async move {
            let (verifier, challenge) = pkce();
            let mut request = connect_request(&challenge);
            request["name"] = json!(name);
            request["confirmed_credential_kind"] = json!("device_session");
            let (status, allowed) = rig
                .call(user_id, "POST", AUTHORIZE, Payload::Json(request))
                .await;
            assert_eq!(status, StatusCode::OK);
            let code = param(allowed["redirect"].as_str().unwrap(), "code").unwrap();
            trade_form(&code, &verifier)
        }
    };
    for n in 0..24 {
        assert_eq!(
            rig.trade(allow(format!("Device {n}")).await).await.0,
            StatusCode::OK
        );
    }
    let a = allow("Next device".to_owned()).await;
    let b = allow("Another device".to_owned()).await;
    let (a, b) = tokio::join!(rig.trade(a), rig.trade(b));
    let (success, failure) = if a.0 == StatusCode::OK {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(success.0, StatusCode::OK);
    assert_eq!(failure, refused("invalid_grant"));

    let mut request = connect_request(&pkce().1);
    let view = |request: Value| {
        let rig = &rig;
        let user_id = &user.id;
        async move {
            rig.call(user_id, "GET", &request_uri(&request), Payload::None)
                .await
        }
    };
    request["name"] = json!("Brand new");
    let (status, page) = view(request.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["at_limit"], true);
    request["name"] = json!("Device 0");
    let (status, page) = view(request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["replaces_existing"], true);
    assert_eq!(page["at_limit"], false);
    assert_eq!(
        rig.trade(allow("Device 0".to_owned()).await).await.0,
        StatusCode::OK
    );
}

const DEVICE: &str = "/api/v3/auth/app-connect/device";
const DEVICE_REQUEST: &str = "/api/v3/auth/app-connect/device/request";
const DEVICE_DECISION: &str = "/api/v3/auth/app-connect/device/decision";

fn device_apps() -> AppConnect {
    let mut apps = native_apps(&[CLIENT, "browser-only", "another-device"]);
    apps.clients[0].device_authorization = true;
    apps.clients[0].redirect_uris.clear();
    apps.clients[2].device_authorization = true;
    apps
}

async fn start_device(app: &Router, client: &str) -> (StatusCode, Value) {
    start_device_named(app, client, "Living Room TV").await
}

async fn start_device_named(app: &Router, client: &str, name: &str) -> (StatusCode, Value) {
    let body = Payload::Form(form(&[("client_id", client), ("name", name)]));
    let (status, result, headers) = send(
        app.clone(),
        "POST",
        &format!("https://{HOST}{DEVICE}"),
        &[],
        body,
    )
    .await;
    if status == StatusCode::OK {
        assert_eq!(headers["cache-control"], "no-store");
    }
    (status, result)
}

async fn status_of(
    app: &Router,
    method: &str,
    uri: &str,
    auth: &[(&str, &str)],
    body: Payload,
) -> StatusCode {
    send(app.clone(), method, uri, auth, body).await.0
}

async fn approve_device(app: &Router, approver: &[(&str, &str)], grant: &Value) {
    let view = device_consent(app, approver, grant).await;
    assert_eq!(
        status_of(
            app,
            "POST",
            DEVICE_DECISION,
            approver,
            device_decision(&view, true)
        )
        .await,
        StatusCode::NO_CONTENT
    );
}

async fn mint_device(
    app: &Router,
    clock: &droppedneedle_kernel::test_support::ManualClock,
    approver: &[(&str, &str)],
    client: &str,
    name: &str,
) -> String {
    let (status, grant) = start_device_named(app, client, name).await;
    assert_eq!(status, StatusCode::OK, "{grant}");
    approve_device(app, approver, &grant).await;
    clock.advance(5_000);
    let (status, token) = poll_device(app, client, &grant).await;
    assert_eq!(status, StatusCode::OK, "{token}");
    format!("Bearer {}", token["access_token"].as_str().unwrap())
}

async fn me_status(app: &Router, bearer: &str) -> StatusCode {
    status_of(
        app,
        "GET",
        "/api/v3/me",
        &[("authorization", bearer)],
        Payload::None,
    )
    .await
}

async fn current_session_id(app: &Router, auth: &[(&str, &str)]) -> String {
    let (_, listed, _) = send(
        app.clone(),
        "GET",
        "/api/v3/auth/sessions",
        auth,
        Payload::None,
    )
    .await;
    listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["current"] == true)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn poll_device(app: &Router, client: &str, grant: &Value) -> (StatusCode, Value) {
    let (status, body, headers) = send(
        app.clone(),
        "POST",
        TOKEN,
        &[],
        Payload::Form(form(&[
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ("client_id", client),
            ("device_code", grant["device_code"].as_str().unwrap()),
        ])),
    )
    .await;
    assert_eq!(headers["cache-control"], "no-store");
    (status, body)
}

async fn device_consent(app: &Router, browser: &[(&str, &str)], grant: &Value) -> Value {
    let (status, view, headers) = send(
        app.clone(),
        "POST",
        DEVICE_REQUEST,
        browser,
        Payload::Json(json!({"user_code":grant["user_code"].as_str().unwrap().replace('-', " ").to_lowercase()})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(headers["cache-control"], "no-store");
    view
}

fn device_decision(view: &Value, approved: bool) -> Payload {
    Payload::Json(json!({
        "user_code": view["user_code"],
        "request_id": view["request_id"],
        "approved": approved,
    }))
}

#[tokio::test]
async fn device_authorization_is_per_client_and_trades_once_after_browser_approval() {
    let (e2e, clock) = E2e::with_manual_clock("device-authorization").await;
    e2e.store.save_blocking(device_apps()).unwrap();
    let public_address = format!("https://{HOST}");
    e2e.store
        .save_blocking(
            droppedneedle_kernel::runtime_config::sections::PublicAddress {
                origins: vec![public_address.clone()],
            },
        )
        .unwrap();
    let app = e2e.router();
    let (_, admin) = setup_admin(app.clone(), "owner", "owner-password-1234", "bearer").await;
    let admin = format!("Bearer {}", admin.as_str().unwrap());
    let (status, _, _) = send(
        app.clone(),
        "POST",
        "/api/v3/admin/users",
        &[("authorization", admin.as_str())],
        Payload::Json(json!({"username": "ben", "password": "ben-password-1234"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, ben, _) = login(app.clone(), "ben", "ben-password-1234", "bearer").await;
    let ben = format!("Bearer {}", ben["token"].as_str().unwrap());
    let (status, _, headers) = login(app.clone(), "owner", "owner-password-1234", "cookie").await;
    assert_eq!(status, StatusCode::OK);
    let cookie = format!("droppedneedle_sid={}", set_cookie_token(&headers).unwrap());
    let browser = [
        ("cookie", cookie.as_str()),
        ("origin", public_address.as_str()),
    ];

    for (query, enabled) in [
        ("?client_id=my-player", true),
        ("?client_id=browser-only", false),
        ("?client_id=unknown", false),
        ("", false),
    ] {
        let (_, output, _) = send(
            app.clone(),
            "GET",
            &format!("{public_address}/api/v3/auth/providers{query}"),
            &[],
            Payload::None,
        )
        .await;
        assert_eq!(output["device_authorization"], enabled, "{query}");
    }
    let (status, _) = start_device(&app, "browser-only").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, grant) = start_device(&app, CLIENT).await;
    assert_eq!(status, StatusCode::OK, "{grant}");
    assert_eq!(
        grant["verification_uri"],
        format!("{public_address}/connect/device")
    );
    assert_eq!(
        grant["verification_uri_complete"],
        format!(
            "{public_address}/connect/device#code={}",
            grant["user_code"].as_str().unwrap()
        )
    );
    assert!(
        !grant["verification_uri_complete"]
            .as_str()
            .unwrap()
            .contains(grant["device_code"].as_str().unwrap())
    );

    assert_eq!(
        poll_device(&app, CLIENT, &grant).await,
        refused("slow_down")
    );
    clock.advance(10_000);
    assert_eq!(
        poll_device(&app, "another-device", &grant).await,
        refused("invalid_grant")
    );
    assert_eq!(
        poll_device(&app, CLIENT, &grant).await,
        refused("authorization_pending")
    );
    let view = device_consent(&app, &browser, &grant).await;
    assert_eq!(view["client_name"], "My Player");
    assert_eq!(view["device_name"], "Living Room TV");
    // The consent binds to the approver's session: another account holding
    // the code and the request id cannot decide it.
    let (status, _, _) = send(
        app.clone(),
        "POST",
        DEVICE_DECISION,
        &[("authorization", ben.as_str())],
        device_decision(&view, true),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = send(
        app.clone(),
        "POST",
        DEVICE_DECISION,
        &[
            ("cookie", cookie.as_str()),
            ("origin", "https://elsewhere.invalid"),
        ],
        device_decision(&view, true),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        status_of(
            &app,
            "POST",
            DEVICE_DECISION,
            &browser,
            device_decision(&view, true)
        )
        .await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        status_of(
            &app,
            "POST",
            DEVICE_DECISION,
            &browser,
            device_decision(&view, true)
        )
        .await,
        StatusCode::NOT_FOUND
    );
    clock.advance(10_000);
    let (status, token) = poll_device(&app, CLIENT, &grant).await;
    assert_eq!(status, StatusCode::OK, "{token}");
    assert_eq!(token["credential_kind"], "device_session");
    assert_eq!(token["username"], "owner");
    assert_eq!(
        poll_device(&app, CLIENT, &grant).await,
        refused("invalid_grant")
    );

    let bearer = format!("Bearer {}", token["access_token"].as_str().unwrap());
    let device = [("authorization", bearer.as_str())];
    let (status, _, _) = send(app.clone(), "GET", "/api/v3/me", &device, Payload::None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = send(
        app.clone(),
        "POST",
        DEVICE_REQUEST,
        &device,
        Payload::Json(json!({"user_code":grant["user_code"]})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Flag off: an ineligible companion gets 403 for both a live code and an
    // unknown one (no 404 vs 403 oracle).
    clock.advance(60_000);
    let (_, live_while_off) = start_device_named(&app, CLIENT, "Second TV").await;
    for code in [live_while_off["user_code"].as_str().unwrap(), "234567"] {
        let body = Payload::Json(json!({"user_code": code}));
        assert_eq!(
            status_of(&app, "POST", DEVICE_REQUEST, &device, body).await,
            StatusCode::FORBIDDEN
        );
    }
    let (_, sessions, _) = send(
        app.clone(),
        "GET",
        "/api/v3/auth/sessions",
        &browser,
        Payload::None,
    )
    .await;
    let id = sessions["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|session| session["label"] == "My Player · Living Room TV")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let uri = format!("/api/v3/auth/sessions/{id}");
    assert_eq!(
        status_of(&app, "DELETE", &uri, &browser, Payload::None).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(me_status(&app, &bearer).await, StatusCode::UNAUTHORIZED);

    // With the device allowance full, approving is refused at once, as on
    // `/connect`, instead of spending the grant on a poll that cannot mint.
    let fill = e2e.router_with_fresh_buckets();
    for n in 0..25 {
        let (verifier, challenge) = pkce();
        let mut request = connect_request(&challenge);
        request["client_id"] = json!("browser-only");
        request["name"] = json!(format!("Phone {n}"));
        request["confirmed_credential_kind"] = json!("device_session");
        let (status, allowed, _) = send(
            fill.clone(),
            "POST",
            AUTHORIZE,
            &browser,
            Payload::Json(request),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{allowed}");
        let code = param(allowed["redirect"].as_str().unwrap(), "code").unwrap();
        let (status, _, _) = send(
            fill.clone(),
            "POST",
            TOKEN,
            &[],
            Payload::Form(client_trade_form("browser-only", &code, &verifier)),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    clock.advance(60_000);
    let (status, full) = start_device(&app, CLIENT).await;
    assert_eq!(status, StatusCode::OK, "{full}");
    let view = device_consent(&app, &browser, &full).await;
    assert_eq!(view["at_limit"], true);
    let (status, refusal, _) = send(
        app,
        "POST",
        DEVICE_DECISION,
        &browser,
        device_decision(&view, true),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refusal}");
    assert_eq!(refusal["error"]["details"]["at_limit"], true);

    // --- In-app approval from a signed-in device session ---
    // Expire the 25 allowance filler devices and start fresh for this section.
    clock.advance(31 * 86_400_000);
    let (status, _, headers) = login(fill.clone(), "owner", "owner-password-1234", "cookie").await;
    assert_eq!(status, StatusCode::OK);
    let cookie = format!("droppedneedle_sid={}", set_cookie_token(&headers).unwrap());
    let browser = [
        ("cookie", cookie.as_str()),
        ("origin", public_address.as_str()),
    ];

    const PREFIX_CLIENT: &str = "my-player-2";
    let in_app_clients = |enabled: bool| {
        let mut apps = device_apps();
        apps.clients[0].in_app_approval = enabled;
        let mut prefix = apps.clients[0].clone();
        prefix.client_id = PREFIX_CLIENT.to_owned();
        apps.clients.push(prefix);
        apps
    };
    e2e.store.save_blocking(in_app_clients(true)).unwrap();

    let (_, manual_body, _) = send(
        fill.clone(),
        "POST",
        "/api/v3/auth/device-sessions",
        &browser,
        Payload::Json(json!({"label": "Manual Script"})),
    )
    .await;
    let manual = format!("Bearer {}", manual_body["token"].as_str().unwrap());

    let phone1 = mint_device(&fill, &clock, &browser, CLIENT, "Phone 1").await;
    let prefix_phone = mint_device(&fill, &clock, &browser, PREFIX_CLIENT, "Phone 1").await;
    let phone1_auth = [("authorization", phone1.as_str())];
    let prefix_auth = [("authorization", prefix_phone.as_str())];

    // Same app, flag on: phone approves TV and TV trades a working session.
    let tv1 = mint_device(&fill, &clock, &phone1_auth, CLIENT, "Living Room TV").await;
    assert_eq!(me_status(&fill, &tv1).await, StatusCode::OK);
    let tv1_auth = [("authorization", tv1.as_str())];

    // Refusals: child (lookup + decision), manual token, prefix collision, own key.
    let (_, pending_own) = start_device_named(&fill, CLIENT, "Bedroom TV").await;
    let (_, pending_prefix) = start_device_named(&fill, PREFIX_CLIENT, "Other TV").await;
    let (_, pending_self) = start_device_named(&fill, CLIENT, "Phone 1").await;
    let manual_auth = [("authorization", manual.as_str())];
    for (label, auth, code) in [
        ("child", tv1_auth, &pending_own["user_code"]),
        ("manual", manual_auth, &pending_own["user_code"]),
        ("prefix->base", prefix_auth, &pending_own["user_code"]),
        ("base->prefix", phone1_auth, &pending_prefix["user_code"]),
        ("own-key", phone1_auth, &pending_self["user_code"]),
    ] {
        let body = Payload::Json(json!({"user_code": code}));
        assert_eq!(
            status_of(&fill, "POST", DEVICE_REQUEST, &auth, body).await,
            StatusCode::FORBIDDEN,
            "{label}"
        );
    }
    let decision = Payload::Json(
        json!({"user_code": pending_own["user_code"], "request_id": "any", "approved": true}),
    );
    assert_eq!(
        status_of(&fill, "POST", DEVICE_DECISION, &tv1_auth, decision).await,
        StatusCode::FORBIDDEN,
        "child decision"
    );

    // Turning in_app_approval off between approval and trade yields invalid_grant.
    let (_, toggle_off) = start_device_named(&fill, CLIENT, "Kitchen Speaker").await;
    approve_device(&fill, &phone1_auth, &toggle_off).await;
    e2e.store.save_blocking(in_app_clients(false)).unwrap();
    clock.advance(5_000);
    assert_eq!(
        poll_device(&fill, CLIENT, &toggle_off).await,
        refused("invalid_grant")
    );
    e2e.store.save_blocking(in_app_clients(true)).unwrap();

    // Revoking approver cascades to child, and a pending grant approved by it
    // fails trade without revoking an existing live session on the target key.
    let existing_tv = mint_device(&fill, &clock, &browser, CLIENT, "Bedroom TV").await;
    let (_, pending_replace) = start_device_named(&fill, CLIENT, "Bedroom TV").await;
    approve_device(&fill, &phone1_auth, &pending_replace).await;
    let phone1_id = current_session_id(&fill, &phone1_auth).await;
    let uri = format!("/api/v3/auth/sessions/{phone1_id}");
    assert_eq!(
        status_of(&fill, "DELETE", &uri, &browser, Payload::None).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(me_status(&fill, &phone1).await, StatusCode::UNAUTHORIZED);
    assert_eq!(me_status(&fill, &tv1).await, StatusCode::UNAUTHORIZED);
    clock.advance(5_000);
    assert_eq!(
        poll_device(&fill, CLIENT, &pending_replace).await,
        refused("invalid_grant")
    );
    assert_eq!(me_status(&fill, &existing_tv).await, StatusCode::OK);

    // Phone sign-out (`POST /api/v3/auth/logout`) also cascades to its child.
    let phone_logout = mint_device(&fill, &clock, &browser, CLIENT, "Phone Logout").await;
    let phone_logout_auth = [("authorization", phone_logout.as_str())];
    let tv_logout = mint_device(&fill, &clock, &phone_logout_auth, CLIENT, "Den TV").await;
    assert_eq!(
        status_of(
            &fill,
            "POST",
            "/api/v3/auth/logout",
            &phone_logout_auth,
            Payload::None
        )
        .await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        me_status(&fill, &phone_logout).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(me_status(&fill, &tv_logout).await, StatusCode::UNAUTHORIZED);

    // Same-device phone replacement keeps the child; revoking the replaced
    // parent id returns 404 without touching the live child.
    let phone2 = mint_device(&fill, &clock, &browser, CLIENT, "Phone 2").await;
    let phone2_auth = [("authorization", phone2.as_str())];
    let phone2_id = current_session_id(&fill, &phone2_auth).await;
    let tv2 = mint_device(&fill, &clock, &phone2_auth, CLIENT, "Garage TV").await;
    let phone2_new = mint_device(&fill, &clock, &browser, CLIENT, "Phone 2").await;
    assert_eq!(me_status(&fill, &phone2).await, StatusCode::UNAUTHORIZED);
    assert_eq!(me_status(&fill, &phone2_new).await, StatusCode::OK);
    assert_eq!(me_status(&fill, &tv2).await, StatusCode::OK);
    let uri = format!("/api/v3/auth/sessions/{phone2_id}");
    assert_eq!(
        status_of(&fill, "DELETE", &uri, &browser, Payload::None).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(me_status(&fill, &tv2).await, StatusCode::OK);

    // Swept expired parent leaves child alive and still 403 on approve.
    let phone3 = mint_device(&fill, &clock, &browser, CLIENT, "Phone 3").await;
    let phone3_auth = [("authorization", phone3.as_str())];
    clock.advance(20 * 86_400_000);
    let tv3 = mint_device(&fill, &clock, &phone3_auth, CLIENT, "Patio TV").await;
    clock.advance(11 * 86_400_000);
    assert_eq!(
        login(fill.clone(), "owner", "owner-password-1234", "cookie")
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(me_status(&fill, &phone3).await, StatusCode::UNAUTHORIZED);
    assert_eq!(me_status(&fill, &tv3).await, StatusCode::OK);
    let (_, after_sweep) = start_device_named(&fill, CLIENT, "Study TV").await;
    let tv3_auth = [("authorization", tv3.as_str())];
    let body = Payload::Json(json!({"user_code": after_sweep["user_code"]}));
    assert_eq!(
        status_of(&fill, "POST", DEVICE_REQUEST, &tv3_auth, body).await,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn denied_expired_or_changed_device_requests_never_issue_a_session() {
    let (e2e, clock) = E2e::with_manual_clock("device-denial").await;
    e2e.store.save_blocking(device_apps()).unwrap();
    e2e.store
        .save_blocking(
            droppedneedle_kernel::runtime_config::sections::PublicAddress {
                origins: vec![format!("https://{HOST}")],
            },
        )
        .unwrap();
    let app = e2e.router();
    let (_, session) = setup_admin(app.clone(), "owner", "owner-password-1234", "bearer").await;
    let browser = format!("Bearer {}", session.as_str().unwrap());
    let browser = [("authorization", browser.as_str())];

    let (status, grant) = start_device(&app, CLIENT).await;
    assert_eq!(status, StatusCode::OK);
    let view = device_consent(&app, &browser, &grant).await;
    let (status, _, _) = send(
        app.clone(),
        "POST",
        DEVICE_DECISION,
        &browser,
        device_decision(&view, false),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    clock.advance(5_000);
    assert_eq!(
        poll_device(&app, CLIENT, &grant).await,
        refused("access_denied")
    );
    let (_, expired) = start_device(&app, CLIENT).await;
    clock.advance(300_000);
    assert_eq!(
        poll_device(&app, CLIENT, &expired).await,
        refused("expired_token")
    );

    let (_, changed) = start_device(&app, CLIENT).await;
    approve_device(&app, &browser, &changed).await;
    let mut updated = device_apps();
    updated.clients[0].name = "Renamed app".to_owned();
    e2e.store.save_blocking(updated).unwrap();
    clock.advance(5_000);
    assert_eq!(
        poll_device(&app, CLIENT, &changed).await,
        refused("invalid_grant")
    );
}

#[tokio::test]
async fn device_approval_requires_a_configured_https_origin_and_limits_code_attempts() {
    let e2e = E2e::open_held("device-code-attempts").await;
    e2e.store.save_blocking(device_apps()).unwrap();
    let app = e2e.router();
    let (status, _) = start_device(&app, CLIENT).await;
    assert_eq!(status, StatusCode::CONFLICT);
    e2e.store
        .save_blocking(
            droppedneedle_kernel::runtime_config::sections::PublicAddress {
                origins: vec![format!("https://{HOST}")],
            },
        )
        .unwrap();
    let (status, _, _) = send(
        app.clone(),
        "POST",
        DEVICE,
        &[],
        Payload::Form(form(&[("client_id", CLIENT)])),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (_, session) = setup_admin(app.clone(), "owner", "owner-password-1234", "bearer").await;
    let browser = format!("Bearer {}", session.as_str().unwrap());
    let browser = [("authorization", browser.as_str())];
    for _ in 0..5 {
        let (status, _, _) = send(
            app.clone(),
            "POST",
            DEVICE_REQUEST,
            &browser,
            Payload::Json(json!({"user_code":"bad"})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    let (status, _, headers) = send(
        app,
        "POST",
        DEVICE_REQUEST,
        &browser,
        Payload::Json(json!({"user_code":"bad"})),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(headers.contains_key("retry-after"));
}
