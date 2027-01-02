//! Compat HTTP edge: the Subsonic axum adapter plus the shared layers.
//!
//! Before routing, [`preflight`] answers preflights pre-auth and
//! [`canonicalize_case`] fixes path case. [`stamp_cors`] adds the compat
//! CORS headers (`*`, creds off) to every answer. Inside the routers, the
//! rate limits run: media, artwork and sync reads are exempt, a public-IP bucket covers
//! unauthenticated routes, principal buckets cover signed-in callers, and
//! auth-failure backoff applies. Auth itself lives inside the protocol paths
//! (the Subsonic handler, the Jellyfin sign-in layer), never in the `/api`
//! session middleware: compat mounts outside it.
//!
//! Quirk (v2): rejects match v2 exactly. Subsonic answers a failed envelope
//! code 0 ("Rate limit exceeded") over HTTP 200 plus `Retry-After`; Jellyfin
//! answers an empty 429 plus `Retry-After`.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::body::Body;
use axum::extract::{ConnectInfo, MatchedPath, Path, RawQuery, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::get;

use crate::jellyfin::QueryTokens;
use crate::settings::LiveSettings;
use crate::setup::CompatAudio;
use crate::shared::address::{ListenerConfig, base_address, share_address};
use crate::shared::{auth, cors, path_case, ratelimit, redact};
use crate::subsonic::error::SubsonicError;
use crate::subsonic::params::{MAX_REQUEST_PARAMETER_BYTES, SubsonicParameters};
use crate::subsonic::principal::SubsonicVerifier;
use crate::subsonic::store::SubsonicStore;
use crate::subsonic::value::{
    Rendered, SubsonicFormat, parse_format, render_error, render_unknown_method, sniff_format,
};
use crate::subsonic::{
    Credentials, Ctx, Settings, classify, endpoint, failure, normalize_endpoint,
};
use crate::subsonic::{picture, share, share_page};
use droppedneedle_auth::compat_auth::jellyfin::{MAX_AUTH_VALUE_LENGTH, extract_token};
use droppedneedle_auth::compat_auth::prod::{CompatPasswords, SecretMatch};
use droppedneedle_auth::compat_auth::subsonic::decode_subsonic_password;
use droppedneedle_auth::session::client_ip::ClientIp;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::config::TrustedProxies;
use droppedneedle_kernel::mount::CompatRoutes;
use droppedneedle_providers::soundiiz::SoundiizClient;

/// Stamp the compat CORS headers on a response. The app also stamps every
/// answer on a compat path, so native 404/405s there are indistinguishable
/// from disabled-protocol 404s (no enablement enumeration via CORS).
pub fn stamp_cors(response: &mut Response) {
    let headers = response.headers_mut();
    for (name, value) in cors::HEADERS {
        headers.insert(name, value);
    }
}

// The app calls the two functions below before routing. A layer cannot do
// their work: axum layers run after route matching, so a rewritten URI
// would never match again, and the app's 405 fallback takes OPTIONS before
// any compat layer sees it.

/// The answer to a compat preflight, 204 before auth, or `None` when
/// `request` is not one.
pub fn preflight(request: &Request) -> Option<Response> {
    if !cors::is_preflight(request.method().as_str(), request.uri().path()) {
        return None;
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    *response.status_mut() =
        StatusCode::from_u16(cors::PREFLIGHT_STATUS).unwrap_or(StatusCode::NO_CONTENT);
    stamp_cors(&mut response);
    Some(response)
}

/// Rewrite a case-variant compat path (Feishin posts lowercase Jellyfin
/// paths) to its casing in `templates`, the ones the compat routes
/// recorded, keeping the query.
pub fn canonicalize_case(templates: &[&str], request: &mut Request) {
    let Some(canon) = path_case::canonicalize(templates, request.uri().path()) else {
        return;
    };
    let target = match request.uri().query() {
        Some(query) => format!("{canon}?{query}"),
        None => canon,
    };
    if let Ok(uri) = target.parse() {
        *request.uri_mut() = uri;
    }
}

/// Jellyfin token resolution stashed by [`limits_layer`] so
/// `jellyfin::router::sign_in` reuses the already-resolved [`SecretMatch`]
/// instead of running a second SQLite + SHA-256 lookup.
#[derive(Clone)]
pub(crate) struct ResolvedToken(pub SecretMatch);

/// Rate-limit layer state: the shared buckets, a monotonic clock origin,
/// the app passwords for principal labeling, and the Subsonic settings for
/// shaped rejects.
#[derive(Clone)]
pub struct CompatLimits {
    /// Shared buckets.
    pub limits: Arc<Mutex<ratelimit::CompatRateLimits>>,
    /// Clock origin for bucket timestamps.
    pub started: Arc<Instant>,
    /// App passwords, to find the bucket a Jellyfin token takes.
    pub passwords: CompatPasswords,
    /// Server name/version for Subsonic limit envelopes, read per request.
    pub settings: LiveSettings,
    /// Peers whose `X-Forwarded-For` names the client; loopback by default.
    pub trusted_proxies: TrustedProxies,
}

impl CompatLimits {
    /// Wrap the buckets, the app passwords, and the settings.
    pub fn new(passwords: CompatPasswords, settings: LiveSettings) -> Self {
        Self {
            limits: Arc::new(Mutex::new(ratelimit::CompatRateLimits::new())),
            started: Arc::new(Instant::now()),
            passwords,
            settings,
            trusted_proxies: TrustedProxies::default(),
        }
    }

    /// Key buckets and lockouts by the client behind these proxies
    /// (`TRUSTED_PROXY_IPS`).
    #[must_use]
    pub fn with_trusted_proxies(mut self, trusted: TrustedProxies) -> Self {
        self.trusted_proxies = trusted;
        self
    }

    fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ratelimit::CompatRateLimits> {
        self.limits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Client ip for limit labeling: the trusted-proxy verdict over the TCP
/// peer, else `unknown` when served without connect info.
fn limit_ip(request: &Request, trusted: &TrustedProxies) -> Option<IpAddr> {
    request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| {
            droppedneedle_auth::session::client_ip::client_ip(info.0, request.headers(), trusted)
        })
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// The envelope format and callback from the raw query, for answers made
/// before the parameters decode (limit rejects and malformed requests
/// must not fail on a malformed `f`).
fn sniff_query(raw_query: Option<&str>) -> (SubsonicFormat, Option<String>) {
    let pairs = raw_query.unwrap_or("").split('&').collect::<Vec<_>>();
    let values = |key: &str| {
        pairs
            .iter()
            .filter_map(|pair| {
                let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                (name == key).then_some(value)
            })
            .collect::<Vec<_>>()
    };
    sniff_format(&values("f"), &values("callback"))
}

/// Protocol-shaped limit reject with `Retry-After` and compat CORS headers.
/// The open picture address answers an empty 429: a picture loader would keep
/// an envelope as a broken picture.
fn limit_reject(
    low: &str,
    raw_query: Option<&str>,
    retry_after: u64,
    settings: &Settings,
) -> Response {
    let mut response = if low.starts_with("/subsonic") && low != picture::PATH {
        let (format, callback) = sniff_query(raw_query);
        let rendered = render_error(
            0,
            "Rate limit exceeded",
            format,
            callback.as_deref(),
            &settings.server_name,
            &settings.server_version,
        );
        rendered_response(&rendered, false)
    } else {
        StatusCode::TOO_MANY_REQUESTS.into_response()
    };
    if let Ok(value) = retry_after.to_string().parse() {
        response
            .headers_mut()
            .insert(axum::http::header::RETRY_AFTER, value);
    }
    stamp_cors(&mut response);
    response
}

/// The answer to any 5xx on a compat path, written by the app's request
/// boundary. It keeps the status and `Retry-After`, adds compat CORS and
/// drops every other header and the body. Subsonic answers its failed
/// envelope (code 0, the fixed message) in the format the query asks for,
/// with no body for HEAD; the open picture address and Jellyfin answer
/// status only, as every Jellyfin error here does. The query is read for
/// `f` and `callback` only.
pub fn server_error_response(
    path: &str,
    head_only: bool,
    raw_query: Option<&str>,
    status: StatusCode,
    retry_after: Option<axum::http::HeaderValue>,
    settings: &Settings,
) -> Response {
    let low = path.to_lowercase();
    let mut response = if low.starts_with("/subsonic") && low != picture::PATH {
        let (format, callback) = sniff_query(raw_query);
        let rendered = render_error(
            crate::subsonic::error::GENERIC,
            droppedneedle_kernel::error::FIXED_INTERNAL_MESSAGE,
            format,
            callback.as_deref(),
            &settings.server_name,
            &settings.server_version,
        );
        rendered_response(&rendered, head_only)
    } else {
        Response::new(Body::empty())
    };
    *response.status_mut() = status;
    if let Some(value) = retry_after {
        response
            .headers_mut()
            .insert(axum::http::header::RETRY_AFTER, value);
    }
    if low.starts_with("/share/jam/") {
        crate::jam_guests::stamp_guest_headers(response.headers_mut());
    }
    stamp_cors(&mut response);
    response
}

/// The answer to any 5xx on a speaker path (`/sonos/`), written by the app's
/// request boundary. Keeps the status and `Retry-After` with an empty body
/// and no compat wildcard CORS.
pub fn speaker_server_error_response(
    status: StatusCode,
    retry_after: Option<axum::http::HeaderValue>,
) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    if let Some(value) = retry_after {
        response
            .headers_mut()
            .insert(axum::http::header::RETRY_AFTER, value);
    }
    response
}

/// Rate-limit layer. Every request except `/share/` pages first takes the
/// auth-failure lockout pre-check (no `/share/` page takes a password, so
/// wrong app passwords on the same address do not close them;
/// `stream`/`download` still take it so they are not a brute-force bypass
/// around backoff). Media, artwork and sync reads then skip the token buckets, and
/// `/share/jam/` skips the layer's public-IP bucket because its own `gate`
/// verifies the link signature first and then charges at most one bucket
/// from the dedicated guest table. The public-IP bucket applies only to
/// unauthenticated routes: the Subsonic public endpoint, share links under
/// `/share/`, and the public rows of the Jellyfin route table. Signed-in
/// Jellyfin callers take their principal bucket here (labeled by a token
/// lookup with no use stamp), and a revoked app password takes a bucket of
/// its own; Subsonic principal buckets run post-verify in the adapter.
/// Jellyfin 401s feed backoff on the way out, except one marked
/// [`auth::RevokedCredential`]: a device still sending a revoked app
/// password is not guessing, and must not lock out others on its address.
/// A refused token or sign-in body counts once a minute per address when
/// repeated, so a stale device does not lock its address out either; a
/// token repeated inside that minute takes the address's repeat bucket
/// before it is looked up again. Subsonic denials record in the adapter.
pub async fn limits_layer(
    State(state): State<CompatLimits>,
    mut request: Request,
    next: Next,
) -> Response {
    let path_low = request.uri().path().to_lowercase();
    let method = request.method().clone();
    let exempt = ratelimit::skips_buckets_lower(&path_low);
    let client = limit_ip(&request, &state.trusted_proxies);
    // The Subsonic adapter keys its post-verify buckets on the same value.
    if let Some(client) = client {
        request.extensions_mut().insert(ClientIp(client));
    }
    let ip = ratelimit::client_key(client);
    let now = state.now();
    let is_share = path_low.starts_with("/share/");
    let is_jam_guest = path_low.starts_with("/share/jam/");
    if !is_share && let Some(retry_after) = auth::auth_locked_out(&mut state.lock(), &ip, now) {
        return limit_reject(
            &path_low,
            request.uri().query(),
            retry_after,
            &state.settings.subsonic(),
        );
    }
    let is_jellyfin = path_low.starts_with("/jellyfin");
    let anonymous = if is_jellyfin {
        // The template axum matched, so the route table and the router
        // never disagree on which route this is.
        request
            .extensions()
            .get::<MatchedPath>()
            .is_some_and(|matched| auth::jellyfin_is_anonymous(method.as_str(), matched.as_str()))
    } else if is_share {
        true
    } else {
        auth::subsonic_is_public(path_low.rsplit('/').next().unwrap_or(""))
    };
    if !exempt
        && !is_jam_guest
        && anonymous
        && let Some(retry_after) = state.lock().public_retry_after(&ip, now)
    {
        return limit_reject(
            &path_low,
            request.uri().query(),
            retry_after,
            &state.settings.subsonic(),
        );
    }
    // What a Jellyfin caller presented, as the keyed hash that folds
    // repeats of one refused credential: the sign-in body, read only once
    // the public bucket let it through, or the token.
    let sign_in_req = is_jellyfin && is_sign_in(&request);
    let jellyfin_token = if is_jellyfin && !sign_in_req {
        label_token(&request)
    } else {
        None
    };
    let presented = if !is_jellyfin {
        None
    } else if sign_in_req {
        let (parts, body) = request.into_parts();
        let body = sign_in_body(body).await;
        let fingerprint = state
            .lock()
            .fingerprint(&[b"jellyfin:sign-in".as_slice(), &body[..]]);
        request = Request::from_parts(parts, Body::from(body));
        Some(fingerprint)
    } else {
        jellyfin_token.as_deref().map(|token| {
            state
                .lock()
                .fingerprint(&[b"jellyfin:token".as_slice(), token.as_bytes()])
        })
    };
    // Media too: this stands in for the lockout, which media also takes.
    let repeat = match presented {
        Some(fingerprint) if !anonymous => {
            auth::repeat_limited(&mut state.lock(), &ip, fingerprint, now)
        }
        _ => None,
    };
    if let Some(retry_after) = repeat {
        return limit_reject(
            &path_low,
            request.uri().query(),
            retry_after,
            &state.settings.subsonic(),
        );
    }
    if !exempt
        && !anonymous
        && let Some(token) = jellyfin_token.as_deref()
        && token.len() <= MAX_AUTH_VALUE_LENGTH
        && let Ok(matched) = state.passwords.match_secret(token).await
    {
        let principal = match &matched {
            SecretMatch::Live(user) => Some(auth::principal_label(Some(&user.id), &ip)),
            SecretMatch::Revoked(app_password_id) => Some(auth::revoked_label(app_password_id)),
            SecretMatch::Unknown => None,
        };
        request.extensions_mut().insert(ResolvedToken(matched));
        if let Some(principal) = principal {
            let mutation = ratelimit::is_mutation_request_lower(method.as_str(), &path_low);
            if let Some(retry_after) = state
                .lock()
                .principal_retry_after(&principal, mutation, now)
            {
                return limit_reject(
                    &path_low,
                    request.uri().query(),
                    retry_after,
                    &state.settings.subsonic(),
                );
            }
        }
    }
    let mut response = next.run(request).await;
    if is_jellyfin
        && response.status() == StatusCode::UNAUTHORIZED
        && response
            .extensions()
            .get::<auth::RevokedCredential>()
            .is_none()
    {
        let mut limits = state.lock();
        let _ = match presented {
            Some(fingerprint) => auth::record_credential_denial(&mut limits, &ip, fingerprint, now),
            None => auth::record_auth_denial(&mut limits, &ip, now),
        };
    }
    stamp_cors(&mut response);
    response
}

/// Whether `request` is a Jellyfin `AuthenticateByName`, by the template
/// axum matched.
fn is_sign_in(request: &Request) -> bool {
    request.method() == axum::http::Method::POST
        && request
            .extensions()
            .get::<MatchedPath>()
            .is_some_and(|matched| matched.as_str() == "/jellyfin/Users/AuthenticateByName")
}

/// The sign-in body, read under the handler's own 64 KiB cap. One that
/// cannot be read comes back empty, which the handler refuses with the 400
/// it gives an unreadable body. The exact bytes identify the credential:
/// never coarser than the username and password in them, so a new guess
/// never passes for a repeat.
async fn sign_in_body(body: Body) -> axum::body::Bytes {
    axum::body::to_bytes(body, 64 * 1024)
        .await
        .unwrap_or_default()
}

/// Extract a Jellyfin request token for limit labeling. Synchronous: the
/// request borrow never crosses an await (`Request<Body>` is not `Sync`).
fn label_token(request: &Request) -> Option<String> {
    // A malformed query token has no label: sign-in answers it 401.
    let query = QueryTokens::read(request.uri().query()).ok()?;
    extract_token(&query.request(request.headers()))
}

/// Empty body with no exact size hint so axum does not stamp `Content-Length: 0`
/// on `HEAD` transcodes or `204`/`304` responses that intentionally omit it.
pub(crate) fn unsized_empty_body() -> Body {
    Body::from_stream(futures_util::stream::empty::<
        Result<axum::body::Bytes, std::convert::Infallible>,
    >())
}

/// Map a rendered Subsonic outcome onto a response. Buffered `HEAD` answers
/// carry exact `Content-Length` unless the handler already set it or the status
/// forbids a length (`204`/`304`); live streams carry no synthetic length.
pub fn rendered_response(rendered: &Rendered, head_only: bool) -> Response {
    let status = StatusCode::from_u16(rendered.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut builder = Response::builder().status(status);
    let live = rendered.stream.as_ref().and_then(|stream| stream.take());
    let no_length_status = matches!(status, StatusCode::NOT_MODIFIED | StatusCode::NO_CONTENT);
    let mut has_content_length = false;
    let mut has_content_type = false;
    for (name, value) in &rendered.headers {
        if name.eq_ignore_ascii_case("content-length") {
            has_content_length = true;
        }
        if name.eq_ignore_ascii_case("content-type") {
            has_content_type = true;
        }
        builder = builder.header(name.as_str(), value.as_str());
    }
    if !has_content_type
        && !no_length_status
        && !rendered.content_type.is_empty()
        && let Ok(content_type) = rendered.content_type.parse::<axum::http::HeaderValue>()
    {
        builder = builder.header(axum::http::header::CONTENT_TYPE, content_type);
    }
    let body = if head_only {
        if !has_content_length && !no_length_status && live.is_none() && !rendered.body.is_empty() {
            builder = builder.header(
                axum::http::header::CONTENT_LENGTH,
                rendered.body.len().to_string(),
            );
            has_content_length = true;
        }
        if has_content_length {
            Body::empty()
        } else {
            unsized_empty_body()
        }
    } else if let Some(chunks) = live {
        // Streamed audio; a Content-Length header, when set, is exact.
        Body::from_stream(chunks)
    } else if no_length_status {
        unsized_empty_body()
    } else if has_content_length || rendered.body.is_empty() {
        Body::from(rendered.body.clone())
    } else {
        // Unsized body keeps axum from stamping Content-Length on buffered
        // responses whose handler did not emit one (Subsonic XML/JSON goldens).
        let bytes = rendered.body.clone();
        Body::from_stream(futures_util::stream::once(async move {
            Ok::<_, std::convert::Infallible>(bytes)
        }))
    };
    builder
        .body(body)
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Subsonic router state: the verifier, store and audio plus the shared
/// buckets.
#[derive(Clone)]
pub struct SubsonicState {
    /// App-password verifier.
    pub verifier: SubsonicVerifier,
    /// Library store.
    pub store: SubsonicStore,
    /// Audio over the stream engine.
    pub audio: CompatAudio,
    /// Server settings (kill switch, names, transcode policy), read per
    /// request.
    pub settings: LiveSettings,
    /// Shared buckets (same handle as the limits layer).
    pub limits: Arc<Mutex<ratelimit::CompatRateLimits>>,
    /// Clock origin for bucket timestamps.
    pub started: Arc<Instant>,
    /// App passwords, to tell a revoked one from a guess.
    pub passwords: CompatPasswords,
    /// How apps reach this server, for the address in picture links.
    pub listener: ListenerConfig,
    /// Wall time, stamped on each request.
    pub clock: Arc<dyn Clock>,
    /// Soundiiz import links, for a share page's "Save to" press.
    pub soundiiz: SoundiizClient,
}

impl SubsonicState {
    /// Wrap the verifier, store, audio, the limits layer's buckets, clock
    /// origin and app passwords, listener and the Soundiiz client; wall
    /// time is the store's clock.
    pub fn new(
        verifier: SubsonicVerifier,
        store: SubsonicStore,
        audio: CompatAudio,
        settings: LiveSettings,
        limits: &CompatLimits,
        listener: ListenerConfig,
        soundiiz: SoundiizClient,
    ) -> Self {
        Self {
            verifier,
            clock: store.clock().clone(),
            store,
            audio,
            settings,
            limits: limits.limits.clone(),
            started: limits.started.clone(),
            passwords: limits.passwords.clone(),
            listener,
            soundiiz,
        }
    }

    fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    fn lock_limits(&self) -> std::sync::MutexGuard<'_, ratelimit::CompatRateLimits> {
        self.limits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The `/subsonic` routes. Unknown HTTP methods answer the code-0
/// envelope (never the native 405).
pub fn subsonic_routes(state: SubsonicState) -> CompatRoutes {
    CompatRoutes::new()
        .at(
            "/subsonic/rest/{endpoint}",
            get(subsonic_dispatch)
                .post(subsonic_dispatch)
                .head(subsonic_dispatch),
        )
        .at(picture::PATH, get(subsonic_picture).head(subsonic_picture))
        .at("/share/fonts/{file}", get(share_font).head(share_font))
        .at(
            "/share/{token}",
            get(share_page).head(share_page).post(share_save),
        )
        .at("/share/{token}/{index}", get(share_song).head(share_song))
        .at(
            "/share/{token}/{index}/cover",
            get(share_cover).head(share_cover),
        )
        .method_not_allowed_fallback(subsonic_method_not_allowed)
        .with_state(state)
}

/// Unknown-method fallback: a failed envelope with code 0 and the message
/// "Unknown method", or an empty 404 under the share pages.
async fn subsonic_method_not_allowed(
    State(state): State<SubsonicState>,
    request: Request,
) -> Response {
    // The public share pages answer every refusal with the same empty 404,
    // which names no server.
    if share::is_share_path(request.uri().path()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let (format, callback) = sniff_query(request.uri().query());
    let settings = state.settings.subsonic();
    rendered_response(
        &render_error(
            0,
            "Unknown method",
            format,
            callback.as_deref(),
            &settings.server_name,
            &settings.server_version,
        ),
        false,
    )
}

/// The open picture address: no sign-in, only a signed album or artist
/// link (see [`picture`]). Every refusal is the same empty 404, and none
/// counts as a failed sign-in.
async fn subsonic_picture(
    State(state): State<SubsonicState>,
    RawQuery(raw_query): RawQuery,
    request: Request,
) -> Response {
    let head = request.method() == axum::http::Method::HEAD;
    match picture::open(
        &state.store,
        &state.settings.subsonic(),
        raw_query.as_deref(),
    )
    .await
    {
        picture::Opened::Picture(rendered) => rendered_response(&rendered, head),
        picture::Opened::Closed => StatusCode::NOT_FOUND.into_response(),
        picture::Opened::Failed => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// A share's answer as a response: an empty 404 for every refusal.
fn share_response(opened: share::Opened, head: bool) -> Response {
    match opened {
        share::Opened::Page(rendered) => rendered_response(&rendered, head),
        share::Opened::Closed => StatusCode::NOT_FOUND.into_response(),
        share::Opened::Failed => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// The parts of a share address: the share id, the song index when there
/// is one, and the signature. A path that does not decode is `None`, so it
/// gets the same empty 404 as any other refusal.
fn share_parts(
    path: Result<Path<Vec<String>>, axum::extract::rejection::PathRejection>,
    raw_query: Option<&str>,
) -> Option<(String, Option<usize>, String)> {
    let Path(parts) = path.ok()?;
    let sig = share::sig_of(raw_query)?;
    match parts.as_slice() {
        [id] => Some((id.clone(), None, sig)),
        [id, index] => Some((id.clone(), Some(index.parse().ok()?), sig)),
        _ => None,
    }
}

/// A share's page: no sign-in, only a signed share link (see [`share`]).
async fn share_page(
    State(state): State<SubsonicState>,
    path: Result<Path<Vec<String>>, axum::extract::rejection::PathRejection>,
    RawQuery(raw_query): RawQuery,
    request: Request,
) -> Response {
    let head = request.method() == axum::http::Method::HEAD;
    let Some((id, None, sig)) = share_parts(path, raw_query.as_deref()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let settings = state.settings.subsonic();
    share_response(
        share::page(
            &state.store,
            &settings,
            &id,
            &sig,
            head,
            share_address(&state.settings, &state.listener, None).as_deref(),
        )
        .await,
        head,
    )
}

/// Longest "Save to" form body read: one short field.
const SAVE_BODY_BYTES: usize = 64;

/// A "Save to" press on a share's page (see [`share::save`]): a 303 to a
/// Soundiiz import link, or the same empty 404 as every refusal.
async fn share_save(
    State(state): State<SubsonicState>,
    path: Result<Path<Vec<String>>, axum::extract::rejection::PathRejection>,
    RawQuery(raw_query): RawQuery,
    request: Request,
) -> Response {
    let settings = state.settings.subsonic();
    if !settings.shares_enabled || !settings.share_saves_enabled {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some((id, None, sig)) = share_parts(path, raw_query.as_deref()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if state.store.share_links().open(&id, &sig).is_none() {
        tracing::debug!("share link refused: signature does not match");
        return StatusCode::NOT_FOUND.into_response();
    }
    let form_content_type = header(request.headers(), "content-type")
        .and_then(|value| value.split(';').next())
        .map(str::trim)
        .is_some_and(|ct| ct.eq_ignore_ascii_case("application/x-www-form-urlencoded"));
    if !form_content_type {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Ok(body) = axum::body::to_bytes(request.into_body(), SAVE_BODY_BYTES).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(to) = share::save_to(&body) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    share_response(
        share::save(
            &state.store,
            &state.soundiiz,
            &settings,
            &id,
            &sig,
            to,
            share_address(&state.settings, &state.listener, None).as_deref(),
        )
        .await,
        false,
    )
}

/// A font the share pages use, so they need nothing outside `/share/`.
/// Like every `/share/` address it is the empty 404 while share links are
/// off.
async fn share_font(
    State(state): State<SubsonicState>,
    path: Result<Path<String>, axum::extract::rejection::PathRejection>,
) -> Response {
    use axum::http::header;
    let font = path
        .ok()
        .filter(|_| state.settings.subsonic().shares_enabled)
        .and_then(|Path(file)| share_page::font(&file));
    match font {
        Some(bytes) => (
            [
                (header::CONTENT_TYPE, "font/woff2"),
                (header::CACHE_CONTROL, "public, max-age=604800"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                (header::CONTENT_SECURITY_POLICY, share::MEDIA_POLICY),
            ],
            bytes,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// One of a share's songs, with ranges.
async fn share_song(
    State(state): State<SubsonicState>,
    path: Result<Path<Vec<String>>, axum::extract::rejection::PathRejection>,
    RawQuery(raw_query): RawQuery,
    request: Request,
) -> Response {
    let head = request.method() == axum::http::Method::HEAD;
    let Some((id, Some(index), sig)) = share_parts(path, raw_query.as_deref()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let range = header(request.headers(), "range").map(str::to_owned);
    let request = share::SongRequest {
        id: &id,
        sig: &sig,
        index,
        range: range.as_deref(),
        head_only: head,
    };
    let opened = share::song(
        &state.store,
        &state.audio,
        &state.settings.subsonic(),
        request,
    )
    .await;
    share_response(opened, head)
}

/// The cover of one of a share's songs.
async fn share_cover(
    State(state): State<SubsonicState>,
    path: Result<Path<Vec<String>>, axum::extract::rejection::PathRejection>,
    RawQuery(raw_query): RawQuery,
    request: Request,
) -> Response {
    let head = request.method() == axum::http::Method::HEAD;
    let Some((id, Some(index), sig)) = share_parts(path, raw_query.as_deref()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let settings = state.settings.subsonic();
    share_response(
        share::cover(
            &state.store,
            &settings,
            &id,
            &sig,
            index,
            share::cover_size(raw_query.as_deref()),
        )
        .await,
        head,
    )
}

/// Flatten a JSON object body into scalar params (reportPlayback only).
fn flatten_json_object(body: &[u8]) -> Vec<(String, String)> {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return Vec::new();
    };
    let Some(object) = value.as_object() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, value) in object {
        let text = match value {
            serde_json::Value::String(text) => Some(text.clone()),
            serde_json::Value::Number(number) => Some(number.to_string()),
            serde_json::Value::Bool(flag) => Some(flag.to_string()),
            _ => None,
        };
        if let Some(text) = text {
            out.push((key.clone(), text));
        }
    }
    out
}

/// Decode the query, a form body, and a JSON body for reportPlayback into
/// one parameter list. A body over the cap, bad percent-encoding or a
/// parameter over its limits is code 10.
async fn decode_params(
    body: Body,
    raw_query: Option<&str>,
    content_type: &str,
    name: &str,
) -> Result<(SubsonicParameters, Vec<u8>), SubsonicError> {
    let refused = || SubsonicError::code_only(10);
    let body = axum::body::to_bytes(body, MAX_REQUEST_PARAMETER_BYTES + 1)
        .await
        .map_err(|_| refused())?;
    if body.len() > MAX_REQUEST_PARAMETER_BYTES {
        return Err(refused());
    }
    let bad_encoding = |_| SubsonicError::new(10, "Invalid request parameter encoding");
    let mut pairs = crate::subsonic::params::decode_pairs(raw_query.unwrap_or("").as_bytes())
        .map_err(bad_encoding)?;
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    if mime == "application/x-www-form-urlencoded" && !body.is_empty() {
        pairs.append(&mut crate::subsonic::params::decode_pairs(&body).map_err(bad_encoding)?);
    } else if mime == "application/json" && name == "reportplayback" && !body.is_empty() {
        pairs.extend(flatten_json_object(&body));
    }
    crate::subsonic::params::check_limits(&pairs).map_err(|_| refused())?;
    Ok((SubsonicParameters::new(pairs), body.to_vec()))
}

/// One Subsonic request: decode params, read the format once, gate
/// enablement, verify (enforcing principal limits and recording
/// failures), then run the method from the endpoint table and render.
async fn subsonic_dispatch(
    State(state): State<SubsonicState>,
    Path(endpoint_name): Path<String>,
    RawQuery(raw_query): RawQuery,
    request: Request,
) -> Response {
    let picture_base = base_address(&request, &state.listener, &state.settings);
    let share_base = share_address(&state.settings, &state.listener, picture_base.as_deref());
    let (parts, body) = request.into_parts();
    let method = parts.method.to_string();
    let head_only = method == "HEAD";
    let settings = &state.settings.subsonic();
    let name = normalize_endpoint(&endpoint_name);
    let content_type = header(&parts.headers, "content-type").unwrap_or("");
    let decoded = decode_params(body, raw_query.as_deref(), content_type, &name).await;
    // The format every answer below is written in: a unique valid `f`
    // among the decoded parameters, or in the raw query when they did not
    // decode.
    let (format, callback) = match &decoded {
        Ok((params, _)) => sniff_format(&params.all("f"), &params.all("callback")),
        Err(_) => sniff_query(raw_query.as_deref()),
    };
    let envelope = |code: u8, message: &str| {
        rendered_response(
            &render_error(
                code,
                message,
                format,
                callback.as_deref(),
                &settings.server_name,
                &settings.server_version,
            ),
            head_only,
        )
    };
    let fail = |err: SubsonicError| {
        let (rendered, fault) = failure(err, &name, format, callback.as_deref(), settings);
        let mut response = rendered_response(&rendered, head_only);
        if let Some(fault) = fault {
            response.extensions_mut().insert(fault);
        }
        response
    };
    // Enablement first: a disabled API leaks no method existence.
    if !settings.enabled {
        return envelope(0, "The Subsonic API is disabled on this server.");
    }
    let (params, body) = match decoded {
        Ok(decoded) => decoded,
        Err(err) => return envelope(err.code, &err.message),
    };
    let method_entry = endpoint(&name);
    let ip = ratelimit::client_key(parts.extensions.get::<ClientIp>().map(|client| client.0));
    let now = state.now();
    let record_denial = |fingerprint: Option<u64>| {
        let mut limits = state.lock_limits();
        let _ = match fingerprint {
            Some(fingerprint) => auth::record_credential_denial(&mut limits, &ip, fingerprint, now),
            None => auth::record_auth_denial(&mut limits, &ip, now),
        };
    };
    let limited = |retry_after: u64| {
        let mut response = envelope(0, "Rate limit exceeded");
        if let Ok(value) = retry_after.to_string().parse() {
            response
                .headers_mut()
                .insert(axum::http::header::RETRY_AFTER, value);
        }
        response
    };
    // Principal buckets + backoff run here (post-verify); the lockout
    // pre-check and, for the public endpoint, the public bucket ran in the
    // limits layer.
    let principal = if method_entry.is_some_and(|entry| entry.public) {
        None
    } else {
        let credentials = match classify(&params) {
            Ok(Some(credentials)) => credentials,
            Ok(None) => {
                record_denial(None);
                return fail(SubsonicError::code_only(10));
            }
            Err(denied) => {
                record_denial(None);
                return fail(denied);
            }
        };
        let fingerprint = subsonic_presented(&credentials)
            .map(|presented| state.lock_limits().fingerprint(&presented));
        // A repeat of a credential this address had refused takes the
        // address's repeat bucket before it is checked again, media
        // included: it stands in for the lockout, which media also takes.
        let repeat = fingerprint.and_then(|fingerprint| {
            auth::repeat_limited(&mut state.lock_limits(), &ip, fingerprint, now)
        });
        if let Some(retry_after) = repeat {
            return limited(retry_after);
        }
        match state.verifier.verify(&credentials).await {
            Ok(principal) => {
                let label = auth::principal_label(Some(principal.user_id()), &ip);
                let path = format!("/subsonic/rest/{endpoint_name}");
                let exempt = ratelimit::skips_buckets(&path);
                let mutation = ratelimit::is_mutation_request(&method, &path);
                let retry_after = if exempt {
                    None
                } else {
                    state
                        .lock_limits()
                        .principal_retry_after(&label, mutation, now)
                };
                if let Some(retry_after) = retry_after {
                    return limited(retry_after);
                }
                Some(principal)
            }
            Err(denied) => {
                // Code 0 is a server-side failure (the credential store
                // broke), not a wrong guess: it must not count toward the
                // caller's lockout. Nor does a revoked app password: whoever
                // sends it once held a working one.
                if denied.code != droppedneedle_auth::compat_auth::subsonic::GENERIC
                    && !presents_revoked(&state.passwords, &credentials).await
                {
                    record_denial(fingerprint);
                }
                return fail(denied);
            }
        }
    };
    // Strict decoding of `f` and `callback`: a repeat or a bad value is
    // code 10. Quirk (v2): only a unique valid value is read.
    let strict = params
        .string_max("f", Some("xml"), 16)
        .and_then(|requested| parse_format(requested.as_deref()))
        .and_then(|_| params.string_max("callback", None, 128));
    if let Err(err) = strict {
        return fail(err);
    }
    let Some(method_entry) = method_entry else {
        return rendered_response(&render_unknown_method(), head_only);
    };
    let scoped_store = principal
        .as_ref()
        .map(|principal| state.store.for_caller(&principal.profile));
    let scoped_audio = principal.as_ref().map(|principal| {
        state
            .audio
            .for_caller(principal.user_id(), principal.profile.restricted())
    });
    let conditions =
        droppedneedle_media::stream::framing::StreamConditions::from_headers(&parts.headers);
    let ctx = Ctx {
        endpoint_name: name.clone(),
        params,
        principal,
        store: scoped_store.as_ref().unwrap_or(&state.store),
        audio: scoped_audio.as_ref().unwrap_or(&state.audio),
        settings,
        format,
        callback: callback.clone(),
        method: method.clone(),
        range: conditions.range.map(str::to_owned),
        if_match: conditions.if_match.map(std::borrow::Cow::into_owned),
        if_none_match: conditions.if_none_match.map(std::borrow::Cow::into_owned),
        if_range: conditions.if_range.map(str::to_owned),
        content_type: Some(content_type.to_owned()).filter(|mime| !mime.is_empty()),
        body,
        now_unix: state.clock.now_ms() as f64 / 1000.0,
        picture_base,
        share_base,
    };
    match crate::subsonic::run(method_entry, &ctx).await {
        Ok(rendered) => rendered_response(&rendered, head_only),
        Err(err) => fail(err),
    }
}

/// The parts that identify a refused Subsonic credential, so a repeat from
/// one address counts once a minute. A token (`t` + `s`) has none: its salt
/// changes every request, so each one counts.
fn subsonic_presented(credentials: &Credentials) -> Option<Vec<&[u8]>> {
    match credentials {
        Credentials::Password {
            username, password, ..
        } => Some(vec![
            b"subsonic:password",
            username.as_bytes(),
            password.as_bytes(),
        ]),
        Credentials::ApiKey { key } => Some(vec![b"subsonic:api-key", key.as_bytes()]),
        Credentials::Token { .. } => None,
    }
}

/// Whether refused credentials carry a revoked app password, by the same
/// lookup Jellyfin's sign-in uses. A token (`t` + `s`) is never classed
/// revoked: telling which secret made it would mean decrypting and trying
/// every revoked one, and `reset-key` leaves none to try. A store failure
/// answers `false`, so the denial counts.
async fn presents_revoked(passwords: &CompatPasswords, credentials: &Credentials) -> bool {
    let secret = match credentials {
        Credentials::Password { password, .. } => decode_subsonic_password(password),
        Credentials::ApiKey { key } => key.clone(),
        Credentials::Token { .. } => return false,
    };
    matches!(
        passwords.match_secret(&secret).await,
        Ok(SecretMatch::Revoked(_))
    )
}

/// Redact a compat request target for access logs. Every persisted
/// target routes through here (the journey-trace recorder is the wiring
/// proof: `trace_redacts_credentials_from_recorded_uris`), and any future
/// target logging must do the same. Live request spans stay path-only
/// (never the query) per the middleware posture, so secrets never reach
/// the logs on either path.
pub fn redact_target(target: &str) -> String {
    redact::redact_request_target(target)
}
