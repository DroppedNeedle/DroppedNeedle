//! Sonos Cloud Queue v2.3 endpoints and signed webhook receiver.
//!
//! The speakers fetch the queue, audio, covers and report progress from these
//! public `/sonos/q/*` routes; Sonos posts playback and volume events to
//! `POST /sonos/events`. Every route shares `SpeakerService`'s kill-switch,
//! revocable per-session HMAC tokens (carried in `?t=` query strings so they
//! never enter middleware path logs), TTL expiry, live user check, `MAY_PLAY`
//! enforcement, `WholeFiles` 8 s conversion wait, `CompatPlayback` counting
//! and SSE broadcasts.
//!
//! Webhook verification is exact: `X-Sonos-Event-Signature` must equal
//! URL-safe base64 (no padding) of SHA-256 over the concatenation of
//! `X-Sonos-Event-Seq-Id`, `X-Sonos-Namespace`, `X-Sonos-Type`,
//! `X-Sonos-Target-Type`, `X-Sonos-Target-Value`, `client_key`,
//! `client_secret`, compared in constant time before any body is read.

use std::collections::HashSet;
use std::time::Duration;

use axum::Json;
use axum::body::to_bytes;
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use axum::routing::{get, post};
use base64::Engine as _;
use droppedneedle_kernel::events::{SonosChanged, UserNotice};
use droppedneedle_kernel::extract::ValidQuery;
use droppedneedle_kernel::mount::CompatRoutes;
use droppedneedle_media::playback::rules::meets_subsonic_threshold;
use droppedneedle_providers::sonos::models::{PlaybackState, PlaybackStatus, Volume};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;

use super::super::media_routes::{
    VerifiedAccess, empty_404, empty_429, empty_503_retry_after, query_token, serve_verified_cover,
    sign_item_token, stream_verified_track,
};
use super::super::transport::{SpeakerTrack, SpeakerTransportKind};
use super::super::{ActiveSession, SpeakerService};
use super::CloudSonosTransport;
use crate::playback::Reporter;

/// Cloud audio GET wait budget for in-flight `WholeFiles` conversion before
/// returning `503 Retry-After: 2`.
const CLOUD_CONVERT_WAIT: Duration = Duration::from_secs(8);

/// Largest webhook or `timePlayed` report body read.
const MAX_BODY_BYTES: usize = 64 * 1024;

/// Context version of the Cloud Queue v2.3 container.
const CONTEXT_VERSION: &str = "1";

/// Service name shown in the Sonos app.
const SERVICE_NAME: &str = "DroppedNeedle";

/// Maximum tracks on either side of an itemWindow request.
const MAX_WINDOW: usize = 50;

/// Default tracks on either side when the speaker names no window size.
const DEFAULT_WINDOW: usize = 10;

/// Headers covered by the Sonos webhook signature, in order.
const SIGNED_HEADERS: [&str; 5] = [
    "x-sonos-event-seq-id",
    "x-sonos-namespace",
    "x-sonos-type",
    "x-sonos-target-type",
    "x-sonos-target-value",
];

/// The event signature header.
const SIGNATURE_HEADER: &str = "x-sonos-event-signature";

/// The app that holds a room lost it to another.
const EVICTED: &str = "ERROR_SESSION_EVICTED";

/// Mounted `/sonos/q/*` and `/sonos/events` routes (outside the session gate,
/// wrapped in `SpeakerRateLimits` by `CompatSetup`).
pub fn routes(service: SpeakerService) -> CompatRoutes {
    CompatRoutes::new()
        .at("/sonos/q/{queue}/v2.3/context", get(context))
        .at("/sonos/q/{queue}/v2.3/itemWindow", get(item_window))
        .at("/sonos/q/{queue}/v2.3/version", get(version))
        .at("/sonos/q/{queue}/v2.3/timePlayed", post(time_played))
        .at(
            "/sonos/q/{queue}/media/{item}",
            get(serve_media).head(serve_media),
        )
        .at(
            "/sonos/q/{queue}/cover/{item}",
            get(serve_cover).head(serve_cover),
        )
        .at("/sonos/events", post(sonos_events))
        .with_state(service)
}

fn no_store(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, no-transform"),
    );
    response
}

fn answer(result: Result<Response, Response>) -> Response {
    no_store(match result {
        Ok(response) => response,
        Err(response) => response,
    })
}

fn empty_400() -> Response {
    StatusCode::BAD_REQUEST.into_response()
}

fn empty_401() -> Response {
    StatusCode::UNAUTHORIZED.into_response()
}

fn empty_413() -> Response {
    StatusCode::PAYLOAD_TOO_LARGE.into_response()
}

struct QueueAccess {
    user_id: String,
    restricted: bool,
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|token| !token.is_empty())
}

fn queue_token(raw_query: Option<&str>, headers: &HeaderMap) -> Option<String> {
    if let Some(token) = query_token(raw_query) {
        return Some(token.to_owned());
    }
    bearer_token(headers).map(str::to_owned)
}

fn denied(response: Response) -> Box<Response> {
    Box::new(response)
}

async fn authorize_queue(
    service: &SpeakerService,
    queue: &str,
    raw_query: Option<&str>,
    headers: &HeaderMap,
) -> Result<QueueAccess, Box<Response>> {
    if !service.cloud_enabled() {
        return Err(denied(empty_404()));
    }
    let Some(token) = queue_token(raw_query, headers) else {
        return Err(denied(empty_404()));
    };
    let Some(user_id) = service.verify_cloud_queue_token(queue, &token).await else {
        return Err(denied(empty_404()));
    };
    if let Some(retry) = service.charge_session(queue) {
        return Err(denied(empty_429(retry)));
    }
    let user = match service.users().users.get_by_id(&user_id).await {
        Ok(Some(user)) => user,
        Ok(None) => {
            service.revoke_user(&user_id).await;
            return Err(denied(empty_404()));
        }
        Err(_) => return Err(denied(empty_503_retry_after(2))),
    };
    let restricted = user.library.restricted(user.role);
    Ok(QueueAccess {
        user_id,
        restricted,
    })
}

async fn authorize_media(
    service: &SpeakerService,
    queue: &str,
    item_id: &str,
    kind: &str,
    raw_query: Option<&str>,
) -> Result<VerifiedAccess, Box<Response>> {
    if !service.cloud_enabled() {
        return Err(denied(empty_404()));
    }
    let Some(token) = query_token(raw_query) else {
        return Err(denied(empty_404()));
    };
    let Some((user_id, track, max_bit_depth)) = service
        .verify_cloud_session_item(queue, item_id, kind, token)
        .await
    else {
        return Err(denied(empty_404()));
    };
    if let Some(retry) = service.charge_session(queue) {
        return Err(denied(empty_429(retry)));
    }
    let user = match service.users().users.get_by_id(&user_id).await {
        Ok(Some(user)) => user,
        Ok(None) => {
            service.revoke_user(&user_id).await;
            return Err(denied(empty_404()));
        }
        Err(_) => return Err(denied(empty_503_retry_after(2))),
    };
    let restricted = user.library.restricted(user.role);
    Ok(VerifiedAccess {
        session_id: queue.to_owned(),
        user_id,
        restricted,
        track,
        max_bit_depth,
    })
}

struct QueueSnapshot {
    version_name: String,
    base_url: String,
    secret: [u8; 32],
    tracks: Vec<SpeakerTrack>,
    current_index: usize,
}

async fn queue_version_snapshot(service: &SpeakerService, queue: &str) -> Option<String> {
    let now_ms = service.clock.now_ms();
    let reg = service.sessions.read().await;
    let session = reg.by_id.get(queue)?;
    if session.binding.transport != SpeakerTransportKind::SonosCloud || session.is_expired(now_ms) {
        return None;
    }
    Some(CloudSonosTransport::queue_version_name(
        queue,
        session.queue.version,
    ))
}

async fn queue_snapshot(service: &SpeakerService, queue: &str) -> Option<QueueSnapshot> {
    let now_ms = service.clock.now_ms();
    let reg = service.sessions.read().await;
    let session = reg.by_id.get(queue)?;
    if session.binding.transport != SpeakerTransportKind::SonosCloud || session.is_expired(now_ms) {
        return None;
    }
    Some(QueueSnapshot {
        version_name: CloudSonosTransport::queue_version_name(queue, session.queue.version),
        base_url: session.binding.base_url.clone(),
        secret: session.secret,
        tracks: session.queue.tracks.clone(),
        current_index: session.queue.current_index,
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Versions {
    context_version: &'static str,
    queue_version: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Context {
    #[serde(flatten)]
    versions: Versions,
    container: Container,
    reports: Reports,
    playback_policies: Policies,
}

#[derive(Serialize)]
struct Container {
    r#type: &'static str,
    name: &'static str,
    service: Named,
}

#[derive(Serialize)]
struct Named {
    name: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Reports {
    send_update_after_millis: i64,
    periodic_interval_millis: i64,
    send_playback_actions: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Policies {
    can_skip: bool,
    limited_skips: bool,
    can_skip_to_item: bool,
    can_skip_back: bool,
    can_seek: bool,
    can_repeat: bool,
    can_repeat_one: bool,
    can_crossfade: bool,
    can_shuffle: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ItemWindow {
    includes_beginning_of_queue: bool,
    includes_end_of_queue: bool,
    #[serde(flatten)]
    versions: Versions,
    items: Vec<WindowItem>,
}

#[derive(Serialize)]
struct WindowItem {
    id: String,
    deleted: bool,
    track: Track,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Track {
    r#type: &'static str,
    name: String,
    content_type: &'static str,
    media_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    image_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    artist: Option<Named>,
    #[serde(skip_serializing_if = "Option::is_none")]
    album: Option<Named>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_millis: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WindowQuery {
    item_id: Option<String>,
    previous_window_size: Option<usize>,
    upcoming_window_size: Option<usize>,
}

async fn context(
    State(service): State<SpeakerService>,
    Path(queue): Path<String>,
    RawQuery(raw_query): RawQuery,
    headers: HeaderMap,
) -> Response {
    answer(
        async {
            let _access = authorize_queue(&service, &queue, raw_query.as_deref(), &headers)
                .await
                .map_err(|response| *response)?;
            let queue_version = queue_version_snapshot(&service, &queue)
                .await
                .ok_or_else(empty_404)?;
            Ok(Json(Context {
                versions: Versions {
                    context_version: CONTEXT_VERSION,
                    queue_version,
                },
                container: Container {
                    r#type: "playlist",
                    name: SERVICE_NAME,
                    service: Named {
                        name: SERVICE_NAME.to_owned(),
                    },
                },
                reports: Reports {
                    send_update_after_millis: 0,
                    periodic_interval_millis: 10_000,
                    send_playback_actions: false,
                },
                playback_policies: Policies {
                    can_skip: true,
                    limited_skips: false,
                    can_skip_to_item: true,
                    can_skip_back: true,
                    can_seek: true,
                    can_repeat: false,
                    can_repeat_one: false,
                    can_crossfade: true,
                    can_shuffle: false,
                },
            })
            .into_response())
        }
        .await,
    )
}

async fn version(
    State(service): State<SpeakerService>,
    Path(queue): Path<String>,
    RawQuery(raw_query): RawQuery,
    headers: HeaderMap,
) -> Response {
    answer(
        async {
            let _access = authorize_queue(&service, &queue, raw_query.as_deref(), &headers)
                .await
                .map_err(|response| *response)?;
            let queue_version = queue_version_snapshot(&service, &queue)
                .await
                .ok_or_else(empty_404)?;
            Ok(Json(Versions {
                context_version: CONTEXT_VERSION,
                queue_version,
            })
            .into_response())
        }
        .await,
    )
}

async fn item_window(
    State(service): State<SpeakerService>,
    Path(queue): Path<String>,
    RawQuery(raw_query): RawQuery,
    ValidQuery(query): ValidQuery<WindowQuery>,
    headers: HeaderMap,
) -> Response {
    answer(
        async {
            let access = authorize_queue(&service, &queue, raw_query.as_deref(), &headers)
                .await
                .map_err(|response| *response)?;
            let snapshot = queue_snapshot(&service, &queue)
                .await
                .ok_or_else(empty_404)?;
            if snapshot.tracks.is_empty() {
                return Ok(Json(ItemWindow {
                    includes_beginning_of_queue: true,
                    includes_end_of_queue: true,
                    versions: Versions {
                        context_version: CONTEXT_VERSION,
                        queue_version: snapshot.version_name,
                    },
                    items: Vec::new(),
                })
                .into_response());
            }
            let anchor = query
                .item_id
                .as_deref()
                .and_then(|wanted| {
                    snapshot
                        .tracks
                        .iter()
                        .position(|track| track.item_id == wanted)
                })
                .unwrap_or(snapshot.current_index.min(snapshot.tracks.len() - 1));
            let previous = query
                .previous_window_size
                .unwrap_or(DEFAULT_WINDOW)
                .min(MAX_WINDOW);
            let upcoming = query
                .upcoming_window_size
                .unwrap_or(DEFAULT_WINDOW)
                .min(MAX_WINDOW);
            let start = anchor.saturating_sub(previous);
            let end =
                (anchor.saturating_add(upcoming).saturating_add(1)).min(snapshot.tracks.len());
            let slice = &snapshot.tracks[start..end];
            let allowed: Option<HashSet<String>> = if access.restricted {
                let ids: Vec<String> = slice.iter().map(|track| track.track_id.clone()).collect();
                match service
                    .library_files()
                    .may_play(&access.user_id, &ids)
                    .await
                {
                    Ok(allowed) => Some(allowed),
                    Err(_) => return Err(empty_503_retry_after(2)),
                }
            } else {
                None
            };
            let base = snapshot.base_url.trim_end_matches('/');
            let items: Vec<WindowItem> = slice
                .iter()
                .map(|track| {
                    let item_id = &track.item_id;
                    let media_token = sign_item_token(&snapshot.secret, &queue, item_id, "media");
                    let media_url = format!(
                        "{base}/sonos/q/{queue}/media/{item_id}.{}?t={media_token}",
                        track.delivery_extension()
                    );
                    let available = allowed
                        .as_ref()
                        .is_none_or(|set| set.contains(&track.track_id));
                    if !available {
                        return WindowItem {
                            id: item_id.clone(),
                            deleted: true,
                            track: Track {
                                r#type: "track",
                                content_type: "audio/flac",
                                media_url,
                                ..Track::default()
                            },
                        };
                    }
                    let cover_token = sign_item_token(&snapshot.secret, &queue, item_id, "cover");
                    let image_url = track
                        .cover_available
                        .then(|| format!("{base}/sonos/q/{queue}/cover/{item_id}?t={cover_token}"));
                    WindowItem {
                        id: item_id.clone(),
                        deleted: false,
                        track: Track {
                            r#type: "track",
                            name: track.title.clone(),
                            content_type: track.delivery_mime(),
                            media_url,
                            image_url,
                            artist: Some(Named {
                                name: track.artist_name.clone(),
                            }),
                            album: Some(Named {
                                name: track.album_title.clone(),
                            }),
                            duration_millis: (track.duration_ms > 0)
                                .then(|| i64::try_from(track.duration_ms).unwrap_or(i64::MAX)),
                        },
                    }
                })
                .collect();
            Ok(Json(ItemWindow {
                includes_beginning_of_queue: start == 0,
                includes_end_of_queue: end == snapshot.tracks.len(),
                versions: Versions {
                    context_version: CONTEXT_VERSION,
                    queue_version: snapshot.version_name,
                },
                items,
            })
            .into_response())
        }
        .await,
    )
}

#[derive(Deserialize)]
struct Played {
    #[serde(default)]
    items: Vec<PlayedItem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlayedItem {
    #[serde(rename = "reportId", default)]
    _report_id: String,
    #[serde(default)]
    id: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    position_millis: i64,
    #[serde(default)]
    duration_played_millis: i64,
    #[serde(default)]
    time_since_playback_millis: i64,
    #[serde(default)]
    error: Option<serde_json::Value>,
}

async fn time_played(
    State(service): State<SpeakerService>,
    Path(queue): Path<String>,
    RawQuery(raw_query): RawQuery,
    request: Request,
) -> Response {
    let headers = request.headers().clone();
    answer(
        async {
            let access = authorize_queue(&service, &queue, raw_query.as_deref(), &headers)
                .await
                .map_err(|response| *response)?;
            let body = match to_bytes(request.into_body(), MAX_BODY_BYTES).await {
                Ok(body) => body,
                Err(_) => return Err(empty_413()),
            };
            let played = match serde_json::from_slice::<Played>(&body) {
                Ok(played) => played,
                Err(_) => return Err(empty_400()),
            };
            process_reports(&service, &queue, &access, &played).await;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        .await,
    )
}

async fn process_reports(
    service: &SpeakerService,
    queue: &str,
    access: &QueueAccess,
    played: &Played,
) {
    let now = service.clock.now_ms();
    let candidates: Vec<String> = {
        let reg = service.sessions.read().await;
        let Some(session) = reg.by_id.get(queue) else {
            return;
        };
        if session.binding.transport != SpeakerTransportKind::SonosCloud
            || session.is_expired(now)
            || session.user.user_id != access.user_id
        {
            return;
        }
        let mut ids = Vec::new();
        for report in &played.items {
            if report.id.is_empty() {
                continue;
            }
            let Some(track) = session.queue.find_item(&report.id) else {
                continue;
            };
            if !ids.contains(&track.track_id) {
                ids.push(track.track_id.clone());
            }
        }
        ids
    };
    let allowed = if access.restricted {
        match service
            .library_files()
            .may_play(&access.user_id, &candidates)
            .await
        {
            Ok(allowed) => Some(allowed),
            Err(error) => {
                tracing::warn!(%error, "sonos timePlayed may_play check failed");
                return;
            }
        }
    } else {
        None
    };
    let mut changes: Vec<SonosChanged> = Vec::new();
    let mut plays: Vec<(String, String, Option<f64>)> = Vec::new();
    let mut progress: Vec<(String, String, i64, bool)> = Vec::new();
    {
        let now = service.clock.now_ms();
        let mut reg = service.sessions.write().await;
        let Some(session) = reg.by_id.get_mut(queue) else {
            return;
        };
        if session.binding.transport != SpeakerTransportKind::SonosCloud
            || session.is_expired(now)
            || session.user.user_id != access.user_id
        {
            return;
        }
        for report in &played.items {
            if report.id.is_empty() {
                continue;
            }
            let Some(index) = session
                .queue
                .tracks
                .iter()
                .position(|track| track.item_id == report.id)
            else {
                continue;
            };
            let track = session.queue.tracks[index].clone();
            if allowed
                .as_ref()
                .is_some_and(|allowed| !allowed.contains(&track.track_id))
            {
                continue;
            }
            if report.error.is_some() {
                tracing::warn!(item_id = %report.id, "a sonos speaker reported a track error");
            }
            let played_at = now.saturating_sub(report.time_since_playback_millis.max(0));
            let duration_ms = i64::try_from(track.duration_ms).unwrap_or(i64::MAX);
            if report.duration_played_millis > 0
                && meets_subsonic_threshold(report.duration_played_millis, duration_ms)
                && session.queue.mark_counted(&track.item_id)
            {
                plays.push((
                    track.track_id.clone(),
                    session.user.user_id.clone(),
                    Some(played_at as f64 / 1000.0),
                ));
            }
            if report.kind == "update" && !session.released && report.duration_played_millis > 0 {
                let prev_index = session.queue.current_index;
                let prev_position = session.position_ms;
                let prev_playing = session.playing;
                session.queue.current_index = index;
                session.position_ms = u64::try_from(report.position_millis.max(0)).unwrap_or(0);
                session.playing = true;
                session.last_activity_ms = now;
                if prev_index != session.queue.current_index
                    || prev_position != session.position_ms
                    || prev_playing != session.playing
                {
                    changes.push(session.changed_event());
                }
                progress.push((
                    track.track_id.clone(),
                    session.user.user_id.clone(),
                    i64::try_from(session.position_ms).unwrap_or(i64::MAX),
                    false,
                ));
            }
        }
    }
    for (track_id, user_id, played_at) in plays {
        service.playback.record_play(&track_id, &user_id, played_at);
    }
    for (track_id, user_id, position_ms, paused) in progress {
        service.playback.progress(
            Reporter::Jellyfin,
            &track_id,
            &user_id,
            Some("Sonos"),
            Some(position_ms),
            paused,
        );
    }
    for changed in changes {
        service
            .events()
            .notify(&access.user_id, UserNotice::SonosChanged(changed));
    }
}

async fn serve_media(
    State(service): State<SpeakerService>,
    Path((queue, raw_item)): Path<(String, String)>,
    RawQuery(raw_query): RawQuery,
    request: Request,
) -> Response {
    let head_only = request.method() == Method::HEAD;
    let headers = request.headers().clone();
    drop(request);
    let item_id = raw_item
        .rsplit_once('.')
        .map_or(raw_item.as_str(), |(stem, _)| stem);
    let access =
        match authorize_media(&service, &queue, item_id, "media", raw_query.as_deref()).await {
            Ok(access) => access,
            Err(response) => return no_store(*response),
        };
    stream_verified_track(&service, access, &headers, head_only, CLOUD_CONVERT_WAIT).await
}

async fn serve_cover(
    State(service): State<SpeakerService>,
    Path((queue, item_id)): Path<(String, String)>,
    RawQuery(raw_query): RawQuery,
    request: Request,
) -> Response {
    let head_only = request.method() == Method::HEAD;
    let access =
        match authorize_media(&service, &queue, &item_id, "cover", raw_query.as_deref()).await {
            Ok(access) => access,
            Err(response) => return no_store(*response),
        };
    serve_verified_cover(&service, access, head_only).await
}

// --- webhooks -----------------------------------------------------------------

struct EventEnvelope<'a> {
    seq: i64,
    kind: &'a str,
    target_kind: &'a str,
    target: &'a str,
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
}

fn verify_event_signature<'a>(
    headers: &'a HeaderMap,
    client_key: &str,
    client_secret: &str,
) -> Option<EventEnvelope<'a>> {
    if client_key.is_empty() || client_secret.is_empty() {
        return None;
    }
    let signature = header_str(headers, SIGNATURE_HEADER);
    if signature.is_empty() {
        return None;
    }
    let mut hash = Sha256::new();
    for name in SIGNED_HEADERS {
        hash.update(header_str(headers, name).as_bytes());
    }
    hash.update(client_key.as_bytes());
    hash.update(client_secret.as_bytes());
    let expected = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(hash.finalize());
    if expected.len() != signature.len()
        || !bool::from(expected.as_bytes().ct_eq(signature.as_bytes()))
    {
        return None;
    }
    let values: Vec<&str> = SIGNED_HEADERS
        .iter()
        .map(|name| header_str(headers, name))
        .collect();
    Some(EventEnvelope {
        seq: values[0].parse().unwrap_or(0),
        kind: values[2],
        target_kind: values[3],
        target: values[4],
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionError {
    #[serde(default)]
    error_code: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CoordinatorChanged {
    #[serde(default)]
    group_status: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlaybackFailed {
    #[serde(default)]
    error_code: String,
    #[serde(default)]
    reason: String,
}

async fn sonos_events(State(service): State<SpeakerService>, request: Request) -> Response {
    if !service.cloud_enabled() {
        return empty_404();
    }
    let cfg = service.sonos_settings();
    let (parts, body) = request.into_parts();
    let Some(envelope) =
        verify_event_signature(&parts.headers, &cfg.client_id, cfg.client_secret.expose())
    else {
        return empty_401();
    };
    let Ok(body) = to_bytes(body, MAX_BODY_BYTES).await else {
        return empty_413();
    };
    match envelope.kind {
        "playbackStatus" => {
            let Ok(status) = serde_json::from_slice::<PlaybackStatus>(&body) else {
                return empty_400();
            };
            apply_playback_status(&service, &envelope, &status).await;
        }
        "groupVolume" => {
            let Ok(volume) = serde_json::from_slice::<Volume>(&body) else {
                return empty_400();
            };
            apply_group_volume(&service, &envelope, volume).await;
        }
        "sessionError" => {
            let Ok(error) = serde_json::from_slice::<SessionError>(&body) else {
                return empty_400();
            };
            apply_session_error(&service, &envelope, &error).await;
        }
        "groupCoordinatorChanged" => {
            if let Ok(change) = serde_json::from_slice::<CoordinatorChanged>(&body) {
                tracing::debug!(status = %change.group_status, "sonos group coordinator changed");
            }
        }
        "playbackError" => {
            if let Ok(failed) = serde_json::from_slice::<PlaybackFailed>(&body) {
                tracing::warn!(
                    code = %failed.error_code,
                    reason = %failed.reason,
                    "a sonos room had trouble playing"
                );
            }
        }
        _ => {}
    }
    StatusCode::OK.into_response()
}

fn matches_target(session: &ActiveSession, envelope: &EventEnvelope<'_>) -> bool {
    if envelope
        .target_kind
        .to_ascii_lowercase()
        .contains("session")
    {
        session.binding.remote_session_id.as_deref() == Some(envelope.target)
    } else {
        session.binding.coordinator_id == envelope.target
    }
}

fn accept_seq(session: &mut ActiveSession, envelope: &EventEnvelope<'_>) -> bool {
    let key = format!("{}/{}", envelope.kind, envelope.target);
    if !session.event_seq.contains_key(&key) && session.event_seq.len() >= 16 {
        session.event_seq.clear();
    }
    let entry = session.event_seq.entry(key).or_insert(0);
    if envelope.seq > 0 && envelope.seq < *entry {
        return false;
    }
    *entry = (*entry).max(envelope.seq);
    true
}

fn is_our_version(session_id: &str, version: &str) -> bool {
    let prefix = session_id.get(..12).unwrap_or(session_id);
    version.starts_with(&format!("{prefix}-"))
}

async fn apply_playback_status(
    service: &SpeakerService,
    envelope: &EventEnvelope<'_>,
    status: &PlaybackStatus,
) {
    let mut changes: Vec<(String, SonosChanged)> = Vec::new();
    let mut ended: Vec<ActiveSession> = Vec::new();
    {
        let now = service.clock.now_ms();
        let mut reg = service.sessions.write().await;
        let ids: Vec<String> = reg
            .by_id
            .values()
            .filter(|session| {
                session.binding.transport == SpeakerTransportKind::SonosCloud
                    && session.ready
                    && matches_target(session, envelope)
            })
            .map(|session| session.session_id.clone())
            .collect();
        let mut drop_ids: Vec<String> = Vec::new();
        for id in ids {
            let Some(session) = reg.by_id.get_mut(&id) else {
                continue;
            };
            if !accept_seq(session, envelope) {
                continue;
            }
            let foreign = status
                .queue_version
                .as_deref()
                .is_some_and(|version| !version.is_empty() && !is_our_version(&id, version));
            if foreign && status.playback_state != PlaybackState::Idle {
                drop_ids.push(id);
                continue;
            }
            let prev = (
                session.playing,
                session.queue.current_index,
                session.position_ms,
            );
            session.playing = matches!(
                status.playback_state,
                PlaybackState::Playing | PlaybackState::Buffering
            );
            if let Some(item_id) = status.item_id.as_deref()
                && let Some(index) = session
                    .queue
                    .tracks
                    .iter()
                    .position(|track| track.item_id == item_id)
            {
                session.queue.current_index = index;
            }
            if status.position_millis >= 0 {
                session.position_ms = u64::try_from(status.position_millis).unwrap_or(u64::MAX);
            }
            if session.playing {
                session.last_activity_ms = now;
            }
            if (
                session.playing,
                session.queue.current_index,
                session.position_ms,
            ) != prev
                && !session.released
            {
                changes.push((session.user.user_id.clone(), session.changed_event()));
            }
        }
        for id in drop_ids {
            if let Some(removed) = reg.by_id.remove(&id) {
                ended.push(removed);
            }
        }
    }
    for (user_id, changed) in changes {
        service
            .events()
            .notify(&user_id, UserNotice::SonosChanged(changed));
    }
    if !ended.is_empty() {
        service
            .cleanup_ended_sessions(ended, false, "external")
            .await;
    }
}

async fn apply_group_volume(
    service: &SpeakerService,
    envelope: &EventEnvelope<'_>,
    volume: Volume,
) {
    if volume.fixed {
        return;
    }
    let mut changes: Vec<(String, SonosChanged)> = Vec::new();
    {
        let mut reg = service.sessions.write().await;
        let ids: Vec<String> = reg
            .by_id
            .values()
            .filter(|session| {
                session.binding.transport == SpeakerTransportKind::SonosCloud
                    && session.ready
                    && matches_target(session, envelope)
            })
            .map(|session| session.session_id.clone())
            .collect();
        for id in ids {
            let Some(session) = reg.by_id.get_mut(&id) else {
                continue;
            };
            if !accept_seq(session, envelope) {
                continue;
            }
            let next_volume = volume.volume.min(100);
            if session.volume != next_volume || session.muted != volume.muted {
                session.volume = next_volume;
                session.muted = volume.muted;
                if !session.released {
                    changes.push((session.user.user_id.clone(), session.changed_event()));
                }
            }
        }
    }
    for (user_id, changed) in changes {
        service
            .events()
            .notify(&user_id, UserNotice::SonosChanged(changed));
    }
}

async fn apply_session_error(
    service: &SpeakerService,
    envelope: &EventEnvelope<'_>,
    error: &SessionError,
) {
    if error.error_code != EVICTED {
        tracing::warn!(code = %error.error_code, "sonos playback session error");
        return;
    }
    let mut ended: Vec<ActiveSession> = Vec::new();
    {
        let mut reg = service.sessions.write().await;
        let ids: Vec<String> = reg
            .by_id
            .values()
            .filter(|session| {
                session.binding.transport == SpeakerTransportKind::SonosCloud
                    && session.ready
                    && matches_target(session, envelope)
            })
            .map(|session| session.session_id.clone())
            .collect();
        for id in ids {
            if let Some(removed) = reg.by_id.remove(&id) {
                ended.push(removed);
            }
        }
    }
    if !ended.is_empty() {
        service
            .cleanup_ended_sessions(ended, false, "taken_over")
            .await;
    }
}
