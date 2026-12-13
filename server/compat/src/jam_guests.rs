//! Jam guest links (`/share/jam/{jam}`) and the host's `/api/v3/jam/guests`
//! routes.
//!
//! Every public route passes through [`gate`] before reading a body, parsing a
//! song id or query parameter, or charging a rate limit:
//! 1. Path extraction, share links on (memory), and one `sig` query value
//!    verified in constant time via HMAC (`jam-guest-link`, 16 bytes hex) over
//!    the Jam id.
//! 2. On writes, the session origin check (`check_origin`) and, on `POST`,
//!    exact `application/json` media type (before any DB read or budget charge).
//! 3. One read (`JamService::at_door`) loading the live Jam, host role and
//!    shown name, miss counter, revision, and any guest matched by cookie hash,
//!    followed by `may_share` on the host's role now.
//! 4. One match deciding access and charging at most one payment from
//!    [`JamGuests`]'s own locked budget tables (never contending with
//!    Subsonic/Jellyfin limits).
//! 5. A 4 KiB / 5 s JSON body read, concurrency gates (1 permit for writes,
//!    2 for search), and `JamService`, which re-checks the guest row inside
//!    its own write.
//!
//! Every refusal answers the exact same empty 404. Fixed security headers are
//! stamped once by [`guest_headers_layer`] (and on compat 5xx answers in
//! `http::server_error_response`). Neither the door number nor the 6-digit
//! code is ever logged, `Debug`-printed, or placed in `JamChanged`.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::Body;
use axum::extract::rejection::PathRejection;
use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse as _, Response};
use axum::routing::{delete, get, post};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{Semaphore, SemaphorePermit};
use utoipa::ToSchema;

use crate::settings::LiveSettings;
use crate::shared::address::{ListenerConfig, share_address};
use crate::shared::ratelimit::{self, BucketSpec};
use crate::subsonic::params::decode_pairs;
use crate::subsonic::share::{self, may_share};
use crate::subsonic::share_page;
use droppedneedle_auth::session::{
    client_ip::ClientIp,
    cookies::{JAM_GUEST_COOKIE, push_set_cookie, secure_for_sign_in},
    extract::Transport,
    middleware::effective_origin,
    origin::{OriginDecision, check_origin},
    rate_limit::{BoundedMap, TokenBucket},
    tokens::{hash_token, mint_token, secret_eq},
};
use droppedneedle_auth::{Curator, User};
use droppedneedle_catalog::jam::{
    Door, GuestDoor, GuestView, JamError, JamService, MAX_GUEST_MISSES, Who,
};
use droppedneedle_kernel::{
    error::{ApiError, Unavailable},
    events::{JamChanged, JamPersonState},
    mount::{CompatRoutes, Routes, routes},
    runtime_config::Crypto,
};

const LINK_PURPOSE: &str = "jam-guest-link";
const LINK_SIG_BYTES: usize = 16;
const CODE_PURPOSE: &str = "jam-guest-code";
const GUEST_COOKIE_MAX_AGE_SECS: i64 = 7 * 24 * 60 * 60;
const MAX_BODY_BYTES: usize = 4 * 1024;
const BODY_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_NAME: usize = 40;
const BAD_NAME: &str = "Enter a name, up to 40 characters.";
const WRONG_CODE: &str = "That code didn't work. Check it with the host.";
const CANNOT_SHARE: &str =
    "Share links are off, or only admins and trusted users who may download can share";

const GUEST_READ: BucketSpec = BucketSpec {
    rate: 5.0,
    capacity: 20,
};
const GUEST_WRITE: BucketSpec = BucketSpec {
    rate: 0.1,
    capacity: 8,
};
const STRANGER_PAGE: BucketSpec = BucketSpec {
    rate: 30.0,
    capacity: 120,
};
const STRANGER_JOIN: BucketSpec = BucketSpec {
    rate: 5.0,
    capacity: 20,
};

/// Dedicated rate-limit tables for `/share/jam/`, locked independently from
/// Subsonic/Jellyfin limits so a stranger flood never contends with app traffic.
#[derive(Default)]
struct GuestLimits {
    read: BoundedMap<TokenBucket>,
    write: BoundedMap<TokenBucket>,
    stranger_page: BoundedMap<TokenBucket>,
    stranger_join: BoundedMap<TokenBucket>,
}

/// State shared by the six public `/share/jam/` routes and the three host
/// `/api/v3/jam/guests` routes.
#[derive(Clone)]
pub struct JamGuests {
    jams: JamService,
    crypto: Arc<Crypto>,
    settings: LiveSettings,
    listener: ListenerConfig,
    limits: Arc<Mutex<GuestLimits>>,
    started: Arc<Instant>,
    write_gate: Arc<Semaphore>,
    search_gate: Arc<Semaphore>,
}

impl JamGuests {
    pub fn new(
        jams: JamService,
        crypto: Arc<Crypto>,
        settings: LiveSettings,
        listener: ListenerConfig,
    ) -> Self {
        Self {
            jams,
            crypto,
            settings,
            listener,
            limits: Arc::new(Mutex::new(GuestLimits::default())),
            started: Arc::new(Instant::now()),
            write_gate: Arc::new(Semaphore::new(1)),
            search_gate: Arc::new(Semaphore::new(2)),
        }
    }

    fn door_code(&self, jam_id: &str, door: &str) -> String {
        let mut msg = Vec::with_capacity(jam_id.len() + 1 + door.len());
        msg.extend_from_slice(jam_id.as_bytes());
        msg.push(0);
        msg.extend_from_slice(door.as_bytes());
        let mac = self.crypto.mac(CODE_PURPOSE, &msg);
        let value = u64::from_be_bytes([
            mac[0], mac[1], mac[2], mac[3], mac[4], mac[5], mac[6], mac[7],
        ]);
        format!("{:06}", value % 1_000_000)
    }

    fn host_link(&self, door: GuestDoor) -> Option<JamGuestLink> {
        let number = door.door?;
        let sig = share::sign_mac(
            &self.crypto,
            LINK_PURPOSE,
            door.jam_id.as_bytes(),
            LINK_SIG_BYTES,
        );
        let path = format!("/share/jam/{}?sig={sig}", door.jam_id);
        let url =
            share_address(&self.settings, &self.listener, None).map(|base| format!("{base}{path}"));
        Some(JamGuestLink {
            url,
            path,
            code: self.door_code(&door.jam_id, &number),
            guests_wait: door.guests_wait,
        })
    }

    async fn host_door_for_share(&self, user_id: &str, role: &str) -> Result<GuestDoor, ApiError> {
        // Read the Jam before `may_share` so a caller outside a Jam gets 404, not 403.
        let door = self.jams.guest_door(user_id).await?;
        if !may_share(&self.settings.subsonic(), role) {
            return Err(ApiError::forbidden(CANNOT_SHARE));
        }
        Ok(door)
    }

    async fn guest_view_reply(&self, guest_id: i64) -> Result<Response, GuestErr> {
        #[derive(Serialize)]
        struct JoinedNow {
            status: &'static str,
            #[serde(flatten)]
            view: GuestView,
        }
        let view = self.jams.guest_view(guest_id).await?;
        Ok(Json(JoinedNow { status: "in", view }).into_response())
    }
}

/// The six public guest routes under `/share/jam/{jam}`, with an empty-404
/// wrong-method fallback of their own so no 405 leaks route existence.
pub fn public_routes(state: JamGuests) -> CompatRoutes {
    CompatRoutes::new()
        .at("/share/jam/{jam}", get(guest_page).head(guest_page))
        .at("/share/jam/{jam}/join", post(guest_join))
        .at("/share/jam/{jam}/now", get(guest_now))
        .at(
            "/share/jam/{jam}/songs",
            get(guest_search).post(guest_suggest),
        )
        .at("/share/jam/{jam}/songs/{song}", delete(guest_take_out))
        .method_not_allowed_fallback(|| async { StatusCode::NOT_FOUND })
        .with_state(state)
}

/// The three host routes on `/api/v3/jam/guests` (denied to all API keys in
/// `auth/src/session/scope.rs`).
pub fn routes() -> Routes<JamGuests> {
    Routes::new()
        .user(routes!(get_guest_link))
        .curator(routes!(open_guest_link))
        .user(routes!(close_guest_link))
}

/// Stamp the fixed security headers on every `/share/jam/` answer (called once
/// by [`guest_headers_layer`] and on 5xx by `http::server_error_response`).
pub(crate) fn stamp_guest_headers(headers: &mut HeaderMap) {
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::HeaderName::from_static("x-robots-tag"),
        HeaderValue::from_static("noindex"),
    );
}

/// Layer stamping the fixed headers across all six public routes and fallback.
pub(crate) async fn guest_headers_layer(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    stamp_guest_headers(response.headers_mut());
    response
}

// --- host routes -------------------------------------------------------------

/// A Jam's active guest link, shown only to the host.
#[derive(Clone, Serialize, ToSchema)]
pub struct JamGuestLink {
    /// Full link on the stated `https` public address; null when none is stated.
    pub url: Option<String>,
    /// Link below the server's address: `/share/jam/<jam>?sig=<signature>`.
    pub path: String,
    /// The current 6-digit join code.
    pub code: String,
    /// True once wrong codes reached the limit and right codes wait at the door.
    pub guests_wait: bool,
}

/// The host's guest link state.
#[derive(Clone, Serialize, ToSchema)]
pub struct JamGuestDoorResponse {
    /// The active link, or null when turned off.
    pub link: Option<JamGuestLink>,
}

/// Read the active guest link and 6-digit code for the Jam you host.
#[utoipa::path(get, tag = "jam", path = "/api/v3/jam/guests",
    responses(
        (status = 200, description = "The guest link, or null when off", body = JamGuestDoorResponse),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Not the host, or may not share (FORBIDDEN)"),
        (status = 404, description = "Not in a Jam (NOT_FOUND)"),
    ))]
pub async fn get_guest_link(
    State(state): State<JamGuests>,
    User(caller): User,
) -> Result<Json<JamGuestDoorResponse>, ApiError> {
    let door = state
        .host_door_for_share(caller.user_id(), caller.role().as_str())
        .await?;
    Ok(Json(JamGuestDoorResponse {
        link: state.host_link(door),
    }))
}

/// Make the Jam's guest link, or pick a new 6-digit code and clear the door.
#[utoipa::path(post, tag = "jam", path = "/api/v3/jam/guests",
    responses(
        (status = 200, description = "The active guest link and new code", body = JamGuestDoorResponse),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Not the host, or may not share (FORBIDDEN)"),
        (status = 404, description = "Not in a Jam (NOT_FOUND)"),
    ))]
pub async fn open_guest_link(
    State(state): State<JamGuests>,
    caller: Curator,
) -> Result<Json<JamGuestDoorResponse>, ApiError> {
    let caller = caller.into_principal();
    state
        .host_door_for_share(caller.user_id(), caller.role().as_str())
        .await?;
    let door = state.jams.open_guest_door(caller.user_id()).await?;
    Ok(Json(JamGuestDoorResponse {
        link: state.host_link(door),
    }))
}

/// Turn the Jam's guest link off, removing all guests and their waiting songs.
#[utoipa::path(delete, tag = "jam", path = "/api/v3/jam/guests",
    responses(
        (status = 200, description = "The updated Jam", body = JamChanged),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Not the host (FORBIDDEN)"),
        (status = 404, description = "Not in a Jam (NOT_FOUND)"),
    ))]
pub async fn close_guest_link(
    State(state): State<JamGuests>,
    User(caller): User,
) -> Result<Json<JamChanged>, ApiError> {
    Ok(Json(state.jams.close_guest_door(caller.user_id()).await?))
}

// --- public guest gate & helpers ---------------------------------------------

#[derive(Clone, Copy)]
enum GateKind {
    Page,
    Join,
    Now,
    Search,
    Suggest,
    TakeOut,
}

struct Passed {
    jam_id: String,
    door: Door,
    parts: Parts,
    body: Body,
}

enum GuestErr {
    NotFound,
    TooMany(u64),
    Conflict(&'static str),
    Api(Box<ApiError>),
}

impl From<ApiError> for GuestErr {
    fn from(err: ApiError) -> Self {
        Self::Api(Box::new(err))
    }
}

impl From<JamError> for GuestErr {
    fn from(err: JamError) -> Self {
        match err {
            JamError::NotFound | JamError::NotAllowed(_) | JamError::PlaysElsewhere => {
                Self::NotFound
            }
            JamError::Conflict(msg) | JamError::Invalid(msg) => Self::Conflict(msg),
            other @ (JamError::Db(_) | JamError::Library(_)) => Self::Api(Box::new(other.into())),
        }
    }
}

impl GuestErr {
    fn into_response(self) -> Response {
        match self {
            Self::NotFound => StatusCode::NOT_FOUND.into_response(),
            Self::TooMany(secs) => {
                let mut res = StatusCode::TOO_MANY_REQUESTS.into_response();
                if let Ok(value) = secs.to_string().parse() {
                    res.headers_mut().insert(header::RETRY_AFTER, value);
                }
                res
            }
            Self::Conflict(message) => {
                (StatusCode::CONFLICT, Json(json!({ "message": message }))).into_response()
            }
            Self::Api(err) => (*err).into_response(),
        }
    }
}

fn finish(res: Result<Response, GuestErr>) -> Response {
    res.unwrap_or_else(GuestErr::into_response)
}

fn is_json_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|ct| ct.split(';').next())
        .map(str::trim)
        .is_some_and(|mime| mime.eq_ignore_ascii_case("application/json"))
}

/// The single gate for all six public guest routes. Nothing is read from the
/// database, parsed, or counted before `shares_enabled`, `sig`, and (on writes)
/// origin and JSON media type hold.
async fn gate(
    state: &JamGuests,
    jam_id: String,
    request: Request,
    kind: GateKind,
) -> Result<Passed, GuestErr> {
    let (parts, body) = request.into_parts();

    // 1. Share links on (memory) and single constant-time link signature.
    let settings = state.settings.subsonic();
    let sig = share::sig_of(parts.uri.query()).ok_or(GuestErr::NotFound)?;
    let sig_ok = share::verify_mac(
        &state.crypto,
        LINK_PURPOSE,
        jam_id.as_bytes(),
        LINK_SIG_BYTES,
        &sig,
    );
    if !settings.shares_enabled || !sig_ok {
        return Err(GuestErr::NotFound);
    }

    // 2. Writes: session origin check and exact JSON media type on POST,
    // before any DB read or rate-limit payment.
    let parts = if matches!(kind, GateKind::Join | GateKind::Suggest | GateKind::TakeOut) {
        let probe = Request::from_parts(parts, Body::empty());
        let target = effective_origin(&probe, &state.listener.trusted_proxies);
        let (parts, _) = probe.into_parts();
        let origin_ok = check_origin(
            &parts.headers,
            target.as_ref(),
            &state.settings.public_addresses(),
            &parts.method,
            Transport::Cookie,
        ) == OriginDecision::Allow;
        if !origin_ok || (parts.method == Method::POST && !is_json_content_type(&parts.headers)) {
            return Err(GuestErr::NotFound);
        }
        parts
    } else {
        parts
    };

    // 3. Single read: live Jam, link on, host role & name, misses, rev, guest;
    // then confirm the host may still share.
    let token_hash = JAM_GUEST_COOKIE
        .read(&parts.headers)
        .map(|raw| hash_token(&raw));
    let door = state
        .jams
        .at_door(&jam_id, token_hash.as_deref())
        .await?
        .ok_or(GuestErr::NotFound)?;
    if !may_share(&settings, &door.host_role) {
        return Err(GuestErr::NotFound);
    }

    // 4. Access check and ONE payment from the guests' own locked tables.
    let now = state.started.elapsed().as_secs_f64();
    let retry = {
        let mut limits = state.limits.lock().unwrap_or_else(|p| p.into_inner());
        let ip = || ratelimit::client_key(parts.extensions.get::<ClientIp>().map(|c| c.0));
        match (&door.guest, kind) {
            (Some(guest), GateKind::Suggest | GateKind::TakeOut)
                if guest.state == JamPersonState::Joined =>
            {
                ratelimit::acquire(&mut limits.write, &guest.id.to_string(), GUEST_WRITE, now)
            }
            (Some(guest), GateKind::Search) if guest.state == JamPersonState::Joined => {
                ratelimit::acquire(&mut limits.read, &guest.id.to_string(), GUEST_READ, now)
            }
            (Some(guest), GateKind::Page | GateKind::Join | GateKind::Now) => {
                ratelimit::acquire(&mut limits.read, &guest.id.to_string(), GUEST_READ, now)
            }
            (None, GateKind::Page) => {
                ratelimit::acquire(&mut limits.stranger_page, &ip(), STRANGER_PAGE, now)
            }
            (None, GateKind::Join) => {
                ratelimit::acquire(&mut limits.stranger_join, &ip(), STRANGER_JOIN, now)
            }
            _ => return Err(GuestErr::NotFound),
        }
    };
    if let Some(retry_after) = retry {
        return Err(GuestErr::TooMany(retry_after));
    }

    Ok(Passed {
        jam_id,
        door,
        parts,
        body,
    })
}

async fn permit(gate: &Semaphore) -> Result<SemaphorePermit<'_>, GuestErr> {
    gate.acquire()
        .await
        .map_err(|err| ApiError::unavailable(Unavailable::ServerBusy, err).into())
}

async fn read_json<T: for<'de> Deserialize<'de>>(body: Body) -> Result<T, GuestErr> {
    let bytes = tokio::time::timeout(BODY_TIMEOUT, axum::body::to_bytes(body, MAX_BODY_BYTES + 1))
        .await
        .map_err(|_| GuestErr::NotFound)?
        .map_err(|_| GuestErr::NotFound)?;
    if bytes.len() > MAX_BODY_BYTES {
        return Err(GuestErr::NotFound);
    }
    serde_json::from_slice(&bytes).map_err(|_| GuestErr::NotFound)
}

fn query_value(raw_query: Option<&str>, key: &str) -> Option<String> {
    decode_pairs(raw_query.unwrap_or("").as_bytes())
        .ok()?
        .into_iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

// --- public handlers ---------------------------------------------------------

async fn guest_page(
    State(state): State<JamGuests>,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> Response {
    finish(
        async {
            let Path(jam_id) = path.map_err(|_| GuestErr::NotFound)?;
            let passed = gate(&state, jam_id, request, GateKind::Page).await?;
            let (csp, body) = share_page::jam_page();
            let payload = if passed.parts.method == Method::HEAD {
                Body::empty()
            } else {
                Body::from(body)
            };
            Ok(Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                .header(header::CONTENT_SECURITY_POLICY, csp)
                .header(header::CONTENT_LENGTH, body.len())
                .body(payload)
                .map_err(ApiError::internal)?)
        }
        .await,
    )
}

async fn guest_join(
    State(state): State<JamGuests>,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> Response {
    #[derive(Deserialize)]
    struct JoinBody {
        name: String,
        code: String,
    }
    finish(
        async {
            let Path(jam_id) = path.map_err(|_| GuestErr::NotFound)?;
            let passed = gate(&state, jam_id, request, GateKind::Join).await?;
            let input: JoinBody = read_json(passed.body).await?;
            let label = |s| {
                if s == JamPersonState::Waiting {
                    "waiting"
                } else {
                    "in"
                }
            };
            if let Some(guest) = &passed.door.guest {
                return Ok(Json(json!({ "status": label(guest.state) })).into_response());
            }
            let name = valid_name(&input.name).ok_or(GuestErr::Conflict(BAD_NAME))?;
            let code: String = input
                .code
                .chars()
                .filter(|ch| !ch.is_ascii_whitespace())
                .collect();
            let code_ok = secret_eq(&state.door_code(&passed.jam_id, &passed.door.door), &code);
            if !code_ok && passed.door.misses >= MAX_GUEST_MISSES {
                return Err(GuestErr::Conflict(WRONG_CODE));
            }
            let _permit = permit(&state.write_gate).await?;
            let raw_token = mint_token().map_err(ApiError::internal)?;
            let knocked = state
                .jams
                .knock(
                    &passed.jam_id,
                    &passed.door.door,
                    code_ok,
                    &name,
                    &hash_token(&raw_token),
                )
                .await?;
            let peer = passed
                .parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|info| info.0);
            let mark = secure_for_sign_in(
                passed.parts.uri.scheme_str().unwrap_or("http"),
                &passed.parts.headers,
                state.listener.trusted_proxies.is_trusted(peer),
                state.settings.stated(),
            );
            let cookie_path = format!(
                "{}/share/jam/{}",
                state.listener.base_path.trim_end_matches('/'),
                passed.jam_id
            );
            let mut response = Json(json!({ "status": label(knocked.state) })).into_response();
            for cookie in
                JAM_GUEST_COOKIE.set(&raw_token, &cookie_path, GUEST_COOKIE_MAX_AGE_SECS, mark)
            {
                push_set_cookie(response.headers_mut(), &cookie);
            }
            Ok(response)
        }
        .await,
    )
}

async fn guest_now(
    State(state): State<JamGuests>,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> Response {
    finish(
        async {
            let Path(jam_id) = path.map_err(|_| GuestErr::NotFound)?;
            let passed = gate(&state, jam_id, request, GateKind::Now).await?;
            let guest = passed.door.guest.ok_or(GuestErr::NotFound)?;
            if let Some(rev) =
                query_value(passed.parts.uri.query(), "rev").and_then(|val| val.parse::<i64>().ok())
                && rev == passed.door.revision
            {
                return Ok(StatusCode::NO_CONTENT.into_response());
            }
            if guest.state == JamPersonState::Waiting {
                return Ok(Json(json!({
                    "status": "waiting",
                    "revision": passed.door.revision,
                    "host_name": passed.door.host_name,
                }))
                .into_response());
            }
            state.guest_view_reply(guest.id).await
        }
        .await,
    )
}

async fn guest_search(
    State(state): State<JamGuests>,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> Response {
    finish(
        async {
            let Path(jam_id) = path.map_err(|_| GuestErr::NotFound)?;
            let passed = gate(&state, jam_id, request, GateKind::Search).await?;
            let query = query_value(passed.parts.uri.query(), "q").unwrap_or_default();
            let _permit = permit(&state.search_gate).await?;
            let songs = state.jams.find(&query).await?;
            Ok(Json(json!({ "songs": songs })).into_response())
        }
        .await,
    )
}

async fn guest_suggest(
    State(state): State<JamGuests>,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> Response {
    #[derive(Deserialize)]
    struct SuggestBody {
        track: String,
    }
    finish(
        async {
            let Path(jam_id) = path.map_err(|_| GuestErr::NotFound)?;
            let passed = gate(&state, jam_id, request, GateKind::Suggest).await?;
            let guest_id = passed.door.guest.ok_or(GuestErr::NotFound)?.id;
            let input: SuggestBody = read_json(passed.body).await?;
            let _permit = permit(&state.write_gate).await?;
            state
                .jams
                .add(Who::Guest(guest_id), &[input.track], false)
                .await?;
            state.guest_view_reply(guest_id).await
        }
        .await,
    )
}

async fn guest_take_out(
    State(state): State<JamGuests>,
    path: Result<Path<(String, String)>, PathRejection>,
    request: Request,
) -> Response {
    finish(
        async {
            let Path((jam_id, song_raw)) = path.map_err(|_| GuestErr::NotFound)?;
            let passed = gate(&state, jam_id, request, GateKind::TakeOut).await?;
            let guest_id = passed.door.guest.ok_or(GuestErr::NotFound)?.id;
            let song_id = song_raw
                .parse::<i64>()
                .ok()
                .filter(|id| *id > 0)
                .ok_or(GuestErr::NotFound)?;
            let _permit = permit(&state.write_gate).await?;
            state
                .jams
                .remove(Who::Guest(guest_id), vec![song_id])
                .await?;
            state.guest_view_reply(guest_id).await
        }
        .await,
    )
}

// --- guest name normalization ------------------------------------------------

/// Clean a guest's typed name: strip control and Unicode invisible format
/// characters, collapse whitespace runs to one space, trim, and require 1..=40 chars.
fn valid_name(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut in_space = true;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !in_space {
                out.push(' ');
                in_space = true;
            }
        } else if !ch.is_control() && !is_format(ch) {
            out.push(ch);
            in_space = false;
        }
    }
    let trimmed = out.trim_end();
    (1..=MAX_NAME)
        .contains(&trimmed.chars().count())
        .then(|| trimmed.to_owned())
}

/// Unicode invisible format characters (`Cf`): direction overrides,
/// zero-width joiners/spaces, BOM, and tag characters.
fn is_format(c: char) -> bool {
    matches!(
        u32::from(c),
        0xAD | 0x600..=0x605 | 0x61C | 0x6DD | 0x70F | 0x890..=0x891 | 0x8E2 | 0x180E
            | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F
            | 0xFEFF | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A | 0xE0001 | 0xE0020..=0xE007F
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_strips_format_chars_collapses_spaces_and_holds_length() {
        assert_eq!(valid_name("  Sam "), Some("Sam".to_owned()));
        assert_eq!(valid_name("  Sam   Lee\t "), Some("Sam Lee".to_owned()));
        assert_eq!(valid_name("Zoë"), Some("Zoë".to_owned()));
        assert_eq!(valid_name("   "), None);
        assert_eq!(valid_name("\u{200B}\u{202E}   "), None);
        assert_eq!(valid_name("a\u{7}b"), Some("ab".to_owned()));
        assert_eq!(valid_name("Ho\u{202E}tsoh"), Some("Hotsoh".to_owned()));
        assert_eq!(valid_name("Ho\u{200B}st"), Some("Host".to_owned()));
        assert_eq!(valid_name("می\u{200C}خواهم"), Some("میخواهم".to_owned()));
        assert_eq!(valid_name("👩\u{200D}🎤"), Some("👩🎤".to_owned()));
        assert_eq!(
            valid_name(&"x".repeat(MAX_NAME)),
            Some("x".repeat(MAX_NAME))
        );
        assert_eq!(valid_name(&"x".repeat(MAX_NAME + 1)), None);
    }
}
