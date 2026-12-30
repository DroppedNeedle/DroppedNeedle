//! Local LAN speaker media and cover endpoints (`/sonos/s/*`).
//!
//! Security & streaming contract:
//! - Mounted via `CompatRoutes` merged AFTER `limits_layer`, isolated under
//!   [`SpeakerRateLimits`](super::ratelimit::SpeakerRateLimits).
//! - Kill-switch first (`SonosSettings::local_ready()` -> else empty `404`).
//! - Inbound LAN guard: rejects forwarded headers from untrusted peers,
//!   resolves effective client IP via `droppedneedle_auth::session::client_ip`,
//!   and enforces `TargetPolicy::allows_peer_ip` (RFC 1918 / IPv6 ULA only in
//!   production; loopback rejected).
//! - Revocable per-session HMAC token carried ONLY in the query string (`?t=`),
//!   never in the logged URL path, bound to `(session_secret, session_id, item_id, kind)`.
//! - Verifies `users.get_by_id(&session.user_id)` on EVERY request for ALL users
//!   and enforces live `MAY_PLAY` for restricted users.
//! - Direct-playable tracks stream straight from the library file via
//!   `framing::frame`; converted tracks await `WholeFiles` via `watch` up to
//!   12 seconds before returning empty `503 Retry-After: 2`.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, Path, RawQuery, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use base64::Engine as _;
use droppedneedle_auth::session::client_ip::client_ip;
use droppedneedle_kernel::mount::CompatRoutes;
use droppedneedle_media::stream::engine::{MediaBody, StreamMedia, content_type_for_extension};
use droppedneedle_media::stream::framing::{self, FramedBody, StreamConditions};
use droppedneedle_media::stream::local_files::RestrictedTrack;
use droppedneedle_media::stream::whole::{
    CacheKey, PinnedWholeFile, Target, is_lossless_codec, sonos_needs_conversion,
};
use futures_util::StreamExt as _;
use hmac::{Hmac, KeyInit as _, Mac as _};
use sha2::Sha256;
use subtle::ConstantTimeEq as _;

use super::SpeakerService;
use super::ratelimit::SpeakerRateLimits;
use super::transport::SpeakerTrack;
use crate::http::unsized_empty_body;

type HmacSha256 = Hmac<Sha256>;

/// LAN speaker GET wait budget for in-flight `WholeFiles` conversion before
/// returning `503 Retry-After: 2` (Sonos local speakers skip tracks on early 503).
const LAN_CONVERT_WAIT: Duration = Duration::from_secs(12);

/// Forwarded headers that an untrusted peer must NEVER send to `/sonos/s/*`.
const FORWARDED_HEADERS: &[&str] = &[
    "x-forwarded-for",
    "forwarded",
    "x-real-ip",
    "cf-connecting-ip",
];

/// Compute a URL-safe base64 HMAC token bound to a revocable session secret.
#[must_use]
pub fn sign_item_token(
    session_secret: &[u8; 32],
    session_id: &str,
    item_id: &str,
    kind: &str,
) -> String {
    let Ok(mut mac) = HmacSha256::new_from_slice(session_secret) else {
        return String::new();
    };
    mac.update(session_id.as_bytes());
    mac.update(b"\0");
    mac.update(item_id.as_bytes());
    mac.update(b"\0");
    mac.update(kind.as_bytes());
    let tag = mac.finalize().into_bytes();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(tag)
}

/// Constant-time verification of a `?t=` query token.
#[must_use]
pub fn verify_item_token(
    session_secret: &[u8; 32],
    session_id: &str,
    item_id: &str,
    kind: &str,
    presented: &str,
) -> bool {
    let expected = sign_item_token(session_secret, session_id, item_id, kind);
    expected.len() == presented.len() && bool::from(expected.as_bytes().ct_eq(presented.as_bytes()))
}

/// Format a signed LAN audio URL with the token in the query string (`?t=...`).
#[must_use]
pub fn sign_media_url(
    base_url: &str,
    session_id: &str,
    session_secret: &[u8; 32],
    item_id: &str,
    ext: &str,
) -> String {
    let token = sign_item_token(session_secret, session_id, item_id, "media");
    format!(
        "{}/sonos/s/{session_id}/media/{item_id}.{ext}?t={token}",
        base_url.trim_end_matches('/')
    )
}

/// Format a signed LAN cover URL with the token in the query string (`?t=...`).
#[must_use]
pub fn sign_cover_url(
    base_url: &str,
    session_id: &str,
    session_secret: &[u8; 32],
    item_id: &str,
) -> String {
    let token = sign_item_token(session_secret, session_id, item_id, "cover");
    format!(
        "{}/sonos/s/{session_id}/cover/{item_id}?t={token}",
        base_url.trim_end_matches('/')
    )
}

/// Extract `?t=` from raw query without logging or decoding other params.
pub(crate) fn query_token(raw_query: Option<&str>) -> Option<&str> {
    let q = raw_query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == "t"
            && !v.is_empty()
        {
            return Some(v);
        }
    }
    None
}

/// Build the `/sonos/*` router mounted outside `/api` session auth and
/// outside `CompatLimits` (wrapped in [`rate_limit_layer`] by `CompatSetup`).
pub fn routes(service: SpeakerService) -> CompatRoutes {
    CompatRoutes::new()
        .at(
            "/sonos/s/{session_id}/media/{item}",
            get(serve_media).head(serve_media),
        )
        .at(
            "/sonos/s/{session_id}/cover/{item}",
            get(serve_cover).head(serve_cover),
        )
        .at("/sonos/{*rest}", any(|| async { StatusCode::NOT_FOUND }))
        .method_not_allowed_fallback(|| async { StatusCode::NOT_FOUND })
        .with_state(service)
}

/// Axum middleware enforcing `SpeakerRateLimits` on all `/sonos/*` paths BEFORE
/// peer/token inspection and charging unknown/failure backoff on `404` responses.
pub(crate) async fn rate_limit_layer(
    State(service): State<SpeakerService>,
    request: Request,
    next: Next,
) -> Response {
    let raw_peer_ip = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip().to_canonical());
    let ip_key = SpeakerRateLimits::ip_key(raw_peer_ip);
    let is_webhook = request.uri().path() == "/sonos/events";
    let charged = if is_webhook {
        service.charge_webhook(&ip_key)
    } else {
        service.charge_ip_request(&ip_key)
    };
    if let Some(retry) = charged {
        return empty_429(retry);
    }
    let response = next.run(request).await;
    if !is_webhook
        && response.status() == StatusCode::NOT_FOUND
        && let Some(retry) = service.charge_unknown_ip(&ip_key)
    {
        return empty_429(retry);
    }
    response
}

/// Validate inbound LAN peer IP and forwarded headers.
fn check_lan_peer(
    service: &SpeakerService,
    peer_addr: Option<SocketAddr>,
    headers: &HeaderMap,
) -> Option<IpAddr> {
    let peer = peer_addr?;
    let trusted = &service.listener().trusted_proxies;
    if !trusted.is_trusted(Some(peer))
        && FORWARDED_HEADERS
            .iter()
            .any(|name| headers.contains_key(*name))
    {
        return None;
    }
    let effective = client_ip(peer, headers, trusted).to_canonical();
    if !service.target_policy().allows_peer_ip(effective) {
        return None;
    }
    Some(effective)
}

pub(crate) fn empty_404() -> Response {
    StatusCode::NOT_FOUND.into_response()
}

pub(crate) fn empty_429(retry_after: u64) -> Response {
    let mut resp = StatusCode::TOO_MANY_REQUESTS.into_response();
    if let Ok(val) = retry_after.to_string().parse() {
        resp.headers_mut().insert(header::RETRY_AFTER, val);
    }
    resp
}

pub(crate) fn empty_503_retry_after(seconds: u64) -> Response {
    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
    if let Ok(val) = seconds.to_string().parse() {
        resp.headers_mut().insert(header::RETRY_AFTER, val);
    }
    resp
}

pub(crate) struct VerifiedAccess {
    pub(crate) session_id: String,
    pub(crate) user_id: String,
    pub(crate) restricted: bool,
    pub(crate) track: SpeakerTrack,
    pub(crate) max_bit_depth: u8,
}

enum AuthOutcome {
    Ok(VerifiedAccess),
    Deny(Response),
}

async fn authorize_speaker_request(
    service: &SpeakerService,
    peer_addr: Option<SocketAddr>,
    headers: &HeaderMap,
    session_id: &str,
    item_id: &str,
    kind: &str,
    raw_query: Option<&str>,
) -> AuthOutcome {
    // 1. Kill-switch first: off or unreadable -> empty 404.
    let cfg = service.sonos_settings();
    if !cfg.local_ready() {
        return AuthOutcome::Deny(empty_404());
    }

    // 2. Inbound LAN guard (rejects untrusted forwarded headers & non-LAN IPs).
    let Some(_effective_ip) = check_lan_peer(service, peer_addr, headers) else {
        return AuthOutcome::Deny(empty_404());
    };

    // 3. Token verification in memory before any DB/disk read.
    let Some(token) = query_token(raw_query) else {
        return AuthOutcome::Deny(empty_404());
    };
    let Some((user_id, track, max_bit_depth)) = service
        .verify_session_item(session_id, item_id, kind, token)
        .await
    else {
        return AuthOutcome::Deny(empty_404());
    };

    // 4. Per-session media rate limit.
    if let Some(retry) = service.charge_session(session_id) {
        return AuthOutcome::Deny(empty_429(retry));
    }

    // 5. Verify user still exists for ALL users and honors live `local_admin_only`.
    // Only revoke on `Ok(None)` (deleted user); fail closed on transient DB errors
    // without destroying an otherwise valid session.
    let user = match service.users().users.get_by_id(&user_id).await {
        Ok(Some(user)) => user,
        Ok(None) => {
            service.revoke_user(&user_id).await;
            return AuthOutcome::Deny(empty_404());
        }
        Err(_) => return AuthOutcome::Deny(empty_503_retry_after(2)),
    };
    if cfg.local_admin_only && !user.role.is_curator() {
        service.revoke_session(session_id, "disabled").await;
        return AuthOutcome::Deny(empty_404());
    }
    let restricted = user.library.restricted(user.role);

    AuthOutcome::Ok(VerifiedAccess {
        session_id: session_id.to_owned(),
        user_id,
        restricted,
        track,
        max_bit_depth,
    })
}

async fn serve_media(
    State(service): State<SpeakerService>,
    Path((session_id, raw_item)): Path<(String, String)>,
    RawQuery(raw_query): RawQuery,
    request: Request,
) -> Response {
    let head_only = request.method() == Method::HEAD;
    let peer_addr = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0);
    let headers = request.headers().clone();
    drop(request);
    let item_id = raw_item
        .rsplit_once('.')
        .map_or(raw_item.as_str(), |(stem, _)| stem);
    let access = match authorize_speaker_request(
        &service,
        peer_addr,
        &headers,
        &session_id,
        item_id,
        "media",
        raw_query.as_deref(),
    )
    .await
    {
        AuthOutcome::Ok(access) => access,
        AuthOutcome::Deny(resp) => return resp,
    };
    stream_verified_track(&service, access, &headers, head_only, LAN_CONVERT_WAIT).await
}

/// Resolve, open, optionally convert and stream one authorized track.
pub(crate) async fn stream_verified_track(
    service: &SpeakerService,
    access: VerifiedAccess,
    headers: &HeaderMap,
    head_only: bool,
    convert_wait: Duration,
) -> Response {
    let conditions = StreamConditions::from_headers(headers);

    // Resolve and open local library file (enforcing MAY_PLAY when restricted).
    let opened = if access.restricted {
        match service
            .library_files()
            .track_for_restricted(&access.user_id, &access.track.track_id)
            .await
        {
            Ok(RestrictedTrack::Allowed(file)) => {
                match service.library_files().open_catalog_file(file).await {
                    Ok(opened) => opened,
                    Err(_) => return empty_404(),
                }
            }
            _ => return empty_404(),
        }
    } else {
        match service
            .library_files()
            .locate_track(&access.track.track_id)
            .await
        {
            Ok(opened) => opened,
            Err(_) => return empty_404(),
        }
    };

    let needs_convert = access.track.converted
        || sonos_needs_conversion(
            &access.track.codec,
            access.track.sample_rate,
            access.track.bit_depth,
            access.track.channels,
            access.max_bit_depth,
        );
    if needs_convert {
        let target = Target::up_to_48k(
            access.track.sample_rate,
            access.track.bit_depth,
            is_lossless_codec(&access.track.codec),
            access.max_bit_depth,
        );
        let key = CacheKey::from_metadata(&access.track.track_id, &opened.metadata, target);
        // Drop the source file descriptor before awaiting conversion.
        drop(opened.file);
        let pinned = match service
            .whole_files()
            .get_or_wait(
                key,
                opened.located,
                target,
                access.user_id.clone(),
                convert_wait,
            )
            .await
        {
            Ok(pinned) => pinned,
            Err(err) if err.is_retryable() => return empty_503_retry_after(2),
            Err(_) => return empty_404(),
        };
        service.note_media_activity(&access.session_id).await;
        return frame_pinned_file(pinned, conditions, head_only).await;
    }

    let content_type = content_type_for_extension(&access.track.format)
        .unwrap_or("application/octet-stream")
        .to_owned();
    let total_len = opened.metadata.len();
    let etag = framing::file_etag(&opened.metadata);
    service.note_media_activity(&access.session_id).await;
    let media = StreamMedia {
        content_type,
        total_len,
        transcoded: false,
        estimated_len: None,
        etag: Some(etag),
        body: MediaBody::OpenFile(opened.file),
        lease: None,
    };
    framed_to_response(
        framing::frame(media, conditions, head_only, false),
        head_only,
    )
}

async fn frame_pinned_file(
    pinned: PinnedWholeFile,
    conditions: StreamConditions<'_>,
    head_only: bool,
) -> Response {
    let total_len = pinned.size();
    let etag = pinned.etag().to_owned();
    let file = match pinned.open().await {
        Ok(file) => file,
        Err(_) => return empty_404(),
    };
    let media = StreamMedia {
        content_type: "audio/flac".to_owned(),
        total_len,
        transcoded: false,
        estimated_len: None,
        etag: Some(etag),
        body: MediaBody::OpenFile(file),
        lease: None,
    };
    let framed = framing::frame(media, conditions, head_only, false);
    match framed {
        Ok(framed) => {
            let mut resp = build_pinned_framed_response(framed, head_only, pinned);
            stamp_nosniff(resp.headers_mut());
            resp
        }
        Err(err) => framing_error_response(err),
    }
}

fn framed_to_response(
    result: Result<framing::Framed, droppedneedle_media::stream::error::StreamError>,
    head_only: bool,
) -> Response {
    match result {
        Ok(framed) => {
            let mut resp = build_framed_response(framed, head_only);
            stamp_nosniff(resp.headers_mut());
            resp
        }
        Err(err) => framing_error_response(err),
    }
}

fn build_framed_response(framed: framing::Framed, head_only: bool) -> Response {
    let body = if head_only {
        if framed.headers.contains_key(header::CONTENT_LENGTH) {
            Body::empty()
        } else {
            unsized_empty_body()
        }
    } else {
        match framed.body {
            FramedBody::Empty => Body::empty(),
            FramedBody::Bytes(bytes) => Body::from(bytes),
            FramedBody::Stream(chunks) => Body::from_stream(chunks),
        }
    };
    let mut resp = Response::new(body);
    *resp.status_mut() = framed.status;
    *resp.headers_mut() = framed.headers;
    resp
}

fn build_pinned_framed_response(
    framed: framing::Framed,
    head_only: bool,
    pin: PinnedWholeFile,
) -> Response {
    let body = if head_only {
        if framed.headers.contains_key(header::CONTENT_LENGTH) {
            Body::empty()
        } else {
            unsized_empty_body()
        }
    } else {
        match framed.body {
            FramedBody::Empty => Body::empty(),
            FramedBody::Bytes(bytes) => Body::from(bytes),
            FramedBody::Stream(chunks) => {
                // Keep PinnedWholeFile alive until the entire HTTP stream ends.
                let held = futures_util::stream::unfold((chunks, pin), |(mut s, p)| async move {
                    let next = s.next().await?;
                    Some((next, (s, p)))
                });
                Body::from_stream(held)
            }
        }
    };
    let mut resp = Response::new(body);
    *resp.status_mut() = framed.status;
    *resp.headers_mut() = framed.headers;
    resp
}

fn framing_error_response(err: droppedneedle_media::stream::error::StreamError) -> Response {
    use droppedneedle_media::stream::error::StreamError;
    match err {
        StreamError::Unsatisfiable { total_len } => {
            let mut resp = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            if let Ok(val) = HeaderValue::from_str(&format!("bytes */{total_len}")) {
                resp.headers_mut().insert(header::CONTENT_RANGE, val);
            }
            resp
        }
        StreamError::PreconditionFailed => StatusCode::PRECONDITION_FAILED.into_response(),
        _ => empty_404(),
    }
}

fn stamp_nosniff(headers: &mut HeaderMap) {
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
}

async fn serve_cover(
    State(service): State<SpeakerService>,
    Path((session_id, item_id)): Path<(String, String)>,
    RawQuery(raw_query): RawQuery,
    request: Request,
) -> Response {
    let head_only = request.method() == Method::HEAD;
    let peer_addr = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0);
    let headers = request.headers().clone();
    drop(request);
    let access = match authorize_speaker_request(
        &service,
        peer_addr,
        &headers,
        &session_id,
        &item_id,
        "cover",
        raw_query.as_deref(),
    )
    .await
    {
        AuthOutcome::Ok(access) => access,
        AuthOutcome::Deny(resp) => return resp,
    };
    serve_verified_cover(&service, access, head_only).await
}

/// Serve one authorized track's album cover, enforcing live `MAY_PLAY`.
pub(crate) async fn serve_verified_cover(
    service: &SpeakerService,
    access: VerifiedAccess,
    head_only: bool,
) -> Response {
    // Enforce MAY_PLAY on covers too for restricted users.
    if access.restricted {
        match service
            .library_files()
            .track_for_restricted(&access.user_id, &access.track.track_id)
            .await
        {
            Ok(RestrictedTrack::Allowed(_)) => {}
            _ => return empty_404(),
        }
    }

    let Ok(Some((bytes, content_type))) = service
        .library()
        .album_cover(&access.track.album_id, Some("500"))
        .await
    else {
        return empty_404();
    };
    let len = bytes.len();
    let body = if head_only {
        Body::empty()
    } else {
        Body::from(bytes)
    };
    let mut resp = Response::new(body);
    let headers = resp.headers_mut();
    if let Ok(ct) = HeaderValue::from_str(&content_type) {
        headers.insert(header::CONTENT_TYPE, ct);
    }
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    stamp_nosniff(headers);
    resp
}
