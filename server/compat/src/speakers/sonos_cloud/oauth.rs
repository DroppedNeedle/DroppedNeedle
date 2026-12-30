//! Browser-bound Sonos Cloud OAuth: start, callback and sealed token storage.
//!
//! Mirrors Spotify's link flow: start mints two independent 32-byte CSPRNG
//! tokens (`state` for Sonos authorize and `nonce` kept only in an
//! `HttpOnly` cookie), stores a bounded single-use pending record in memory
//! with a 10-minute TTL, and verifies the cookie's state digest in constant
//! time before any Sonos call or database read. Both start and callback stamp
//! `Cache-Control: no-store` and `Pragma: no-cache`; every callback outcome is
//! a fixed redirect to `/profile?sonos=connected` or `?sonos=error` with a
//! fixed reason code and no upstream text.

use std::net::SocketAddr;

use axum::Json;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{
    HeaderMap, HeaderValue, StatusCode,
    header::{CACHE_CONTROL, ORIGIN, PRAGMA, REFERER},
};
use axum::response::{IntoResponse as _, Redirect, Response};
use base64::Engine as _;
use droppedneedle_auth::User;
use droppedneedle_auth::session::cookies::{self, SecureMark};
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::ValidQuery;
use droppedneedle_kernel::runtime_config::origin::Origin;
use droppedneedle_providers::sonos::AppKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;
use utoipa::{IntoParams, ToSchema};

use super::{CookieSlot, PendingSonos, STATE_TTL_MS};
use crate::speakers::SpeakerService;

/// OAuth callback path, as the callback's route annotation names it.
pub const SONOS_CALLBACK_PATH: &str = "/api/v3/sonos/oauth/callback";

/// How long a started Sonos sign-in stays valid, in seconds.
pub const STATE_TTL_SECS: i64 = STATE_TTL_MS / 1000;

/// Raw random bytes per minted OAuth `state` or cookie `nonce`.
const STATE_TOKEN_BYTES: usize = 32;
/// Unpadded base64url length for 32 random bytes (`ceil(32 * 4 / 3)`).
const STATE_TOKEN_LEN: usize = 43;
/// Lowercase SHA-256 hex digest length.
const STATE_HASH_LEN: usize = 64;
/// Upper bound on `query.state` hashed during in-memory verification.
const MAX_STATE_QUERY_LEN: usize = 128;

/// Where to send the person to connect their Sonos account.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SonosAuthUrlResponse {
    /// Sonos authorize page to open.
    pub auth_url: String,
}

/// OAuth callback query (`code`, `state`, `error`, all optional).
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SonosCallbackQuery {
    /// Authorization code from Sonos.
    pub code: Option<String>,
    /// Round-tripped state token.
    pub state: Option<String>,
    /// Provider-side error, when the user declined.
    pub error: Option<String>,
}

/// Exact cookie `Path` for `SONOS_STATE_COOKIE`.
#[must_use]
pub fn sonos_state_cookie_path(base_path: &str) -> String {
    format!("{}{SONOS_CALLBACK_PATH}", base_path.trim_end_matches('/'))
}

/// Mint one 32-byte CSPRNG token encoded as unpadded base64url (43 chars).
pub fn mint_oauth_token() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; STATE_TOKEN_BYTES];
    getrandom::fill(&mut bytes)?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

/// Lowercase SHA-256 hex digest of a state token.
fn hash_state(state: &str) -> String {
    hex::encode(Sha256::digest(state.as_bytes()))
}

/// Format the `HttpOnly` binding cookie value (`<sha256(state)>.<nonce>`).
#[must_use]
pub fn format_binding_cookie(state: &str, nonce: &str) -> String {
    format!("{}.{nonce}", hash_state(state))
}

/// Verify that `raw_cookie` binds `query_state` in constant time, returning
/// the cookie's secret `nonce` on success. Runs purely in memory.
#[must_use]
pub fn verify_binding_cookie<'a>(raw_cookie: &'a str, query_state: &str) -> Option<&'a str> {
    if query_state.is_empty() || query_state.len() > MAX_STATE_QUERY_LEN {
        return None;
    }
    let (cookie_state_hash, cookie_nonce) = raw_cookie.split_once('.')?;
    if cookie_state_hash.len() != STATE_HASH_LEN
        || cookie_nonce.len() != STATE_TOKEN_LEN
        || !cookie_nonce
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return None;
    }
    let expected_hash = hash_state(query_state);
    let same = cookie_state_hash.len() == expected_hash.len()
        && bool::from(cookie_state_hash.as_bytes().ct_eq(expected_hash.as_bytes()));
    same.then_some(cookie_nonce)
}

/// Build the Sonos OAuth redirect URI from the configured public Speaker
/// address origin and deployment base path.
#[must_use]
pub fn redirect_uri(speaker_origin: &str, base_path: &str) -> String {
    let base = speaker_origin.trim().trim_end_matches('/');
    let base_path = base_path.trim_end_matches('/');
    format!("{base}{base_path}{SONOS_CALLBACK_PATH}")
}

fn insert_no_store(headers: &mut HeaderMap) {
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(PRAGMA, HeaderValue::from_static("no-cache"));
}

/// Single exit point for every Sonos callback redirect: normalizes
/// `base_path`, preserves `307 Temporary Redirect`, adds `no-store` /
/// `no-cache`, and clears both cookie names only when requested.
fn sonos_redirect(base_path: &str, suffix: &str, clear_cookie: bool) -> Response {
    let location = format!("{}{suffix}", base_path.trim_end_matches('/'));
    let mut response = Redirect::temporary(&location).into_response();
    insert_no_store(response.headers_mut());
    if clear_cookie {
        let path = sonos_state_cookie_path(base_path);
        for value in cookies::SONOS_STATE_COOKIE.clear(&path) {
            cookies::push_set_cookie(response.headers_mut(), &value);
        }
    }
    response
}

/// Check the browser's cookie jar for this request will carry
/// `SONOS_STATE_COOKIE` back to the callback URI. Runs whenever a browser
/// `Origin` or `Referer` header is present and fails closed when the source
/// header is unparseable (such as `Origin: null`).
fn check_cookie_jar_preflight(
    headers: &HeaderMap,
    callback_uri: &str,
    secure: SecureMark,
) -> Result<(), ApiError> {
    let origin = match headers.get(&ORIGIN) {
        Some(value) => Some(
            value
                .to_str()
                .map_err(|_| ApiError::invalid_input("The browser origin is not valid text."))?
                .trim(),
        ),
        None => None,
    };
    let referer = match headers.get(&REFERER) {
        Some(value) => Some(
            value
                .to_str()
                .map_err(|_| ApiError::invalid_input("The browser referrer is not valid text."))?
                .trim(),
        ),
        None => None,
    };
    let jar = if let Some(origin) = origin {
        Origin::from_url(origin).ok_or_else(|| {
            ApiError::invalid_input("The browser origin is not a valid web address.")
        })?
    } else if let Some(referer) = referer {
        Origin::from_url(referer).ok_or_else(|| {
            ApiError::invalid_input("The browser referrer is not a valid web address.")
        })?
    } else {
        return Ok(());
    };
    let Some(callback) = Origin::from_url(callback_uri) else {
        return Err(ApiError::invalid_input(
            "Speaker address is not a valid web address.",
        ));
    };
    if !jar.same_host(&callback) {
        return Err(ApiError::invalid_input(
            "Open DroppedNeedle at the configured Speaker address to connect Sonos.",
        ));
    }
    if secure.is_secure() && !callback.is_https() {
        return Err(ApiError::invalid_input(
            "The configured Speaker address must use https:// to connect Sonos.",
        ));
    }
    Ok(())
}

/// Start a browser-bound Sonos Cloud account link.
#[utoipa::path(
    post,
    tag = "speakers",
    path = "/api/v3/sonos/oauth/start",
    responses(
        (status = 200, description = "Sonos authorize URL", body = SonosAuthUrlResponse),
        (status = 400, description = "No public Speaker address is configured or the browser origin does not match"),
        (status = 409, description = "Sonos Cloud is turned off or not configured"),
        (status = 429, description = "Too many Sonos sign-ins are in progress")
    )
)]
pub async fn sonos_oauth_start(
    State(service): State<SpeakerService>,
    User(caller): User,
    request: Request,
) -> Result<Response, ApiError> {
    let cfg = service.sonos_settings();
    if !cfg.cloud_ready() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "SPEAKERS_DISABLED",
            "Sonos Cloud is turned off in Settings > Hardware.",
        ));
    }
    let callback_uri = redirect_uri(&cfg.speaker_address, &service.listener().base_path);
    let scheme = request.uri().scheme_str().unwrap_or("http");
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0);
    let from_trusted_proxy = service.listener().trusted_proxies.is_trusted(peer);
    let secure = cookies::secure_for_sign_in(
        scheme,
        request.headers(),
        from_trusted_proxy,
        service.compat_settings().stated(),
    );
    check_cookie_jar_preflight(request.headers(), &callback_uri, secure)?;
    let state = mint_oauth_token()
        .map_err(|error| ApiError::internal(format!("sonos state entropy: {error}")))?;
    let nonce = mint_oauth_token()
        .map_err(|error| ApiError::internal(format!("sonos nonce entropy: {error}")))?;
    let auth_url = service
        .cloud
        .client()
        .authorize_url(&cfg.client_id, &callback_uri, &state)
        .ok_or_else(|| ApiError::internal("sonos authorize address is not usable"))?;
    let slot = CookieSlot::from_secure(secure.is_secure());
    let pending = PendingSonos {
        slot,
        state: state.clone(),
        nonce: nonce.clone(),
        user_id: caller.user_id().to_owned(),
        redirect_uri: callback_uri,
        expires_at_ms: service.cloud.clock().now_ms().saturating_add(STATE_TTL_MS),
    };
    service
        .cloud
        .store_pending(pending)
        .map_err(ApiError::from)?;
    let mut response = Json(SonosAuthUrlResponse {
        auth_url: auth_url.into(),
    })
    .into_response();
    let cookie_value = format_binding_cookie(&state, &nonce);
    let cookie_path = sonos_state_cookie_path(&service.listener().base_path);
    for value in
        cookies::SONOS_STATE_COOKIE.set(&cookie_value, &cookie_path, STATE_TTL_SECS, secure)
    {
        cookies::push_set_cookie(response.headers_mut(), &value);
    }
    insert_no_store(response.headers_mut());
    Ok(response)
}

/// Sonos OAuth callback. Browser-bound via `SONOS_STATE_COOKIE`, outside the
/// session gate; every outcome redirects to the profile page with a fixed
/// reason code only.
#[utoipa::path(
    get,
    tag = "speakers",
    path = "/api/v3/sonos/oauth/callback",
    params(SonosCallbackQuery),
    responses((status = 307, description = "Redirect to the profile page"))
)]
pub async fn sonos_oauth_callback(
    State(service): State<SpeakerService>,
    headers: HeaderMap,
    ValidQuery(query): ValidQuery<SonosCallbackQuery>,
) -> Response {
    finish_sonos_link(&service, &headers, query).await
}

async fn finish_sonos_link(
    service: &SpeakerService,
    headers: &HeaderMap,
    query: SonosCallbackQuery,
) -> Response {
    let base_path = &service.listener().base_path;
    let raw_cookie = cookies::SONOS_STATE_COOKIE.read_marked(headers);
    if query.error.is_some() {
        let Some((cookie, is_secure)) = raw_cookie else {
            return sonos_redirect(base_path, "/profile?sonos=error", false);
        };
        let Some(state) = query.state.as_deref() else {
            return sonos_redirect(base_path, "/profile?sonos=error", true);
        };
        let Some(nonce) = verify_binding_cookie(&cookie, state) else {
            return sonos_redirect(base_path, "/profile?sonos=error", false);
        };
        let slot = CookieSlot::from_secure(is_secure);
        let _ = service.cloud.consume_pending(state, slot, nonce);
        return sonos_redirect(base_path, "/profile?sonos=error", true);
    }
    let (Some(code), Some(state)) = (query.code.as_deref(), query.state.as_deref()) else {
        return sonos_redirect(base_path, "/profile?sonos=error", false);
    };
    let Some((cookie, is_secure)) = raw_cookie else {
        return sonos_redirect(base_path, "/profile?sonos=error&reason=state", false);
    };
    let Some(nonce) = verify_binding_cookie(&cookie, state) else {
        return sonos_redirect(base_path, "/profile?sonos=error&reason=state", false);
    };
    let slot = CookieSlot::from_secure(is_secure);
    let Some(pending) = service.cloud.consume_pending(state, slot, nonce) else {
        return sonos_redirect(base_path, "/profile?sonos=error&reason=state", true);
    };
    let cfg = service.sonos_settings();
    if !cfg.cloud_ready() {
        return sonos_redirect(base_path, "/profile?sonos=error", true);
    }
    let client_id = cfg.client_id.clone();
    let client_secret = cfg.client_secret.expose().to_owned();
    let key = AppKey {
        id: &client_id,
        secret: &client_secret,
    };
    let grant = match service
        .cloud
        .client()
        .exchange_code(key, code, &pending.redirect_uri)
        .await
    {
        Ok(grant) => grant,
        Err(error) => {
            tracing::warn!(%error, "sonos token exchange failed");
            return sonos_redirect(base_path, "/profile?sonos=error&reason=token", true);
        }
    };
    if let Err(cause) = service.cloud.save_connection(&pending.user_id, grant).await {
        tracing::error!(%cause, "sonos link write failed");
        return sonos_redirect(base_path, "/profile?sonos=error", true);
    }
    sonos_redirect(base_path, "/profile?sonos=connected", true)
}
