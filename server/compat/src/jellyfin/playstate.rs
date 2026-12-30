//! Favorites, played marks and playback reporting.

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse as _, Response};
use droppedneedle_kernel::error::ApiError;

use super::builders::{self};
use super::models::{PlaybackProgressInfo, PlaybackStartInfo, PlaybackStopInfo, UserItemDataDto};
use super::router::*;
use super::views::{ItemView, ReadFailed, TICKS_PER_SECOND, WriteRefusal, should_scrobble};
use crate::playback::{AppStop, Reporter};
use droppedneedle_media::playback::events::PlayClient;

// ===== Favorites + played (both route forms, 200 UserItemDataDto) =====

/// The caller's state of one item as the item's own read gives it, `None`
/// when that read finds nothing (a missing track, say).
async fn item_state(
    state: &JellyfinState,
    user_id: &str,
    view: &droppedneedle_catalog::local::view::LibraryView,
    kind: &str,
    internal: &str,
) -> Result<Option<UserItemDataDto>, ReadFailed> {
    let mut b = builder(state);
    Ok(
        match state.library.item(user_id, view, kind, internal).await? {
            Some(ItemView::Track(track)) => b.audio(&track).user_data,
            Some(ItemView::Album(album)) => b.album(&album).user_data,
            Some(ItemView::Artist(artist)) => b.artist(&artist).user_data,
            None => None,
        },
    )
}

/// Change one item's state for the caller with `write`, then answer the
/// item's state as its own read gives it. An unknown id, or one whose read
/// finds nothing, is `missing` (Jellyfin's 404) and nothing is written; a
/// playlist, genre or library is 400, and a failed read before the write
/// 503 when busy or 500. The answer names the item's current id, also when
/// the app sent an old album or artist id.
async fn change_item<W>(
    state: &JellyfinState,
    user_id: &str,
    view: &droppedneedle_catalog::local::view::LibraryView,
    item_id: &str,
    missing: Response,
    write: impl FnOnce(String, String) -> W,
) -> Response
where
    W: Future<Output = Result<(), WriteRefusal>>,
{
    let (kind, internal) = match state.ids.from_jf(item_id).await {
        Ok(Some(found)) => found,
        Ok(None) => return missing,
        Err(failed) => return ApiError::from(failed).into_response(),
    };
    if kind != "artist" && kind != "album" && kind != "track" {
        return error(StatusCode::BAD_REQUEST);
    }
    match item_state(state, user_id, view, &kind, &internal).await {
        Ok(Some(_)) => {}
        Ok(None) => return missing,
        Err(failed) => return ApiError::from(failed).into_response(),
    }
    if let Err(refusal) = write(kind.clone(), internal.clone()).await {
        return refused(refusal);
    }
    // The write is done: a busy read now answers 500, since a busy answer
    // tells the app nothing was written.
    match item_state(state, user_id, view, &kind, &internal).await {
        Ok(Some(answer)) => json(StatusCode::OK, &answer),
        Ok(None) => missing,
        Err(ReadFailed::Busy(cause) | ReadFailed::Failed(cause)) => {
            ApiError::internal(format!("item read after the write failed: {cause}")).into_response()
        }
    }
}

pub(super) async fn set_favorite(
    state: &JellyfinState,
    user_id: &str,
    view: &droppedneedle_catalog::local::view::LibraryView,
    item_id: &str,
    add: bool,
    missing: Response,
) -> Response {
    change_item(
        state,
        user_id,
        view,
        item_id,
        missing,
        |kind, internal| async move {
            state
                .library
                .set_favorite(user_id, &kind, &internal, add)
                .await
        },
    )
    .await
}

/// Mark an item played or unplayed for the caller, never anyone else: the
/// user in the legacy path and a `userId` parameter are ignored. Nothing
/// is played, scrobbled or shown as playing.
pub(super) async fn set_played(
    state: &JellyfinState,
    user_id: &str,
    view: &droppedneedle_catalog::local::view::LibraryView,
    item_id: &str,
    played: bool,
    missing: Response,
) -> Response {
    change_item(
        state,
        user_id,
        view,
        item_id,
        missing,
        |kind, internal| async move {
            state
                .library
                .set_played(user_id, &kind, &internal, played)
                .await
        },
    )
    .await
}

pub(super) async fn favorite_add_legacy(
    State(state): State<JellyfinState>,
    Path((_user_id, item_id)): Path<(String, String)>,
    ctx: Authed,
    request: Request<Body>,
) -> Response {
    let missing = not_found_item(&request);
    set_favorite(
        &state,
        &ctx.principal.id,
        &ctx.principal.view(),
        &item_id,
        true,
        missing,
    )
    .await
}

pub(super) async fn favorite_add_modern(
    State(state): State<JellyfinState>,
    Path(item_id): Path<String>,
    ctx: Authed,
    request: Request<Body>,
) -> Response {
    let missing = not_found_item(&request);
    set_favorite(
        &state,
        &ctx.principal.id,
        &ctx.principal.view(),
        &item_id,
        true,
        missing,
    )
    .await
}

pub(super) async fn favorite_remove_legacy(
    State(state): State<JellyfinState>,
    Path((_user_id, item_id)): Path<(String, String)>,
    ctx: Authed,
    request: Request<Body>,
) -> Response {
    let missing = not_found_item(&request);
    set_favorite(
        &state,
        &ctx.principal.id,
        &ctx.principal.view(),
        &item_id,
        false,
        missing,
    )
    .await
}

pub(super) async fn favorite_remove_modern(
    State(state): State<JellyfinState>,
    Path(item_id): Path<String>,
    ctx: Authed,
    request: Request<Body>,
) -> Response {
    let missing = not_found_item(&request);
    set_favorite(
        &state,
        &ctx.principal.id,
        &ctx.principal.view(),
        &item_id,
        false,
        missing,
    )
    .await
}

pub(super) async fn played_add_legacy(
    State(state): State<JellyfinState>,
    Path((_user_id, item_id)): Path<(String, String)>,
    ctx: Authed,
    request: Request<Body>,
) -> Response {
    let missing = not_found_item(&request);
    set_played(
        &state,
        &ctx.principal.id,
        &ctx.principal.view(),
        &item_id,
        true,
        missing,
    )
    .await
}

pub(super) async fn played_add_modern(
    State(state): State<JellyfinState>,
    Path(item_id): Path<String>,
    ctx: Authed,
    request: Request<Body>,
) -> Response {
    let missing = not_found_item(&request);
    set_played(
        &state,
        &ctx.principal.id,
        &ctx.principal.view(),
        &item_id,
        true,
        missing,
    )
    .await
}

pub(super) async fn played_remove_legacy(
    State(state): State<JellyfinState>,
    Path((_user_id, item_id)): Path<(String, String)>,
    ctx: Authed,
    request: Request<Body>,
) -> Response {
    let missing = not_found_item(&request);
    set_played(
        &state,
        &ctx.principal.id,
        &ctx.principal.view(),
        &item_id,
        false,
        missing,
    )
    .await
}

pub(super) async fn played_remove_modern(
    State(state): State<JellyfinState>,
    Path(item_id): Path<String>,
    ctx: Authed,
    request: Request<Body>,
) -> Response {
    let missing = not_found_item(&request);
    set_played(
        &state,
        &ctx.principal.id,
        &ctx.principal.view(),
        &item_id,
        false,
        missing,
    )
    .await
}

// ===== Playback reporting / scrobbling (all 204, lenient bodies) =====

/// Item id → file id for session reports (`Ok(None)` for unknown or non-track items).
pub(super) async fn report_file_id(
    state: &JellyfinState,
    item_id: &str,
) -> Result<Option<String>, ReadFailed> {
    Ok(match state.ids.from_jf(item_id).await? {
        Some((kind, internal)) if kind == "track" => Some(internal),
        _ => None,
    })
}

pub(super) async fn read_body_lenient<T: serde::de::DeserializeOwned>(
    request: Request<Body>,
) -> (Option<String>, Option<T>) {
    let (parts, body) = request.into_parts();
    let query = parts.uri.query().map(str::to_owned);
    let parsed = axum::body::to_bytes(body, 64 * 1024)
        .await
        .ok()
        .filter(|bytes| !bytes.is_empty())
        .and_then(|bytes| serde_json::from_slice::<T>(&bytes).ok());
    (query, parsed)
}

/// Start → presence + now-playing.
pub(super) async fn playing(
    State(state): State<JellyfinState>,
    authed: Authed,
    request: Request<Body>,
) -> Result<Response, ApiError> {
    let (_, body) = read_body_lenient::<PlaybackStartInfo>(request).await;
    let Some(body) = body else {
        return Ok(no_content());
    };
    let Some(item_id) = body.item_id.as_deref() else {
        return Ok(no_content());
    };
    let key = body.play_session_id.as_deref().or(Some(item_id));
    if let Some(key) = key {
        state.sessions.mark_started(&authed.principal.id, key);
    }
    if let Some(file_id) = report_file_id(&state, item_id).await? {
        state.sessions.now_playing(
            Reporter::Jellyfin,
            &file_id,
            &authed.principal.id,
            authed.client.as_deref(),
            None,
            false,
        );
    }
    Ok(no_content())
}

/// Progress → live scrubber + heartbeat under the reporting app, never a
/// scrobble or a scrobble service's now-playing.
pub(super) async fn playing_progress(
    State(state): State<JellyfinState>,
    authed: Authed,
    request: Request<Body>,
) -> Result<Response, ApiError> {
    let (_, body) = read_body_lenient::<PlaybackProgressInfo>(request).await;
    let Some(body) = body else {
        return Ok(no_content());
    };
    let Some(item_id) = body.item_id.as_deref() else {
        return Ok(no_content());
    };
    if let Some(file_id) = report_file_id(&state, item_id).await? {
        let position_ms = body
            .position_ticks
            .map(|t| (t / (TICKS_PER_SECOND / 1000)).max(0));
        // Presence only: the start told the scrobble services, and the stop
        // report alone checks the play threshold.
        state.sessions.progress(
            Reporter::Jellyfin,
            &file_id,
            &authed.principal.id,
            authed.client.as_deref(),
            position_ms,
            body.is_paused,
        );
    }
    Ok(no_content())
}

/// Stop → always drop presence, then scrobble only if past the threshold,
/// then record how the playback ended. `Failed` stops skip the scrobble.
pub(super) async fn playing_stopped(
    State(state): State<JellyfinState>,
    authed: Authed,
    request: Request<Body>,
) -> Result<Response, ApiError> {
    let (_, body) = read_body_lenient::<PlaybackStopInfo>(request).await;
    // Drop presence even when the play never reaches the threshold below,
    // or it lingers until TTL.
    state.sessions.clear_presence(&authed.principal.id);
    let Some(body) = body else {
        return Ok(no_content());
    };
    let started_at = body
        .play_session_id
        .as_deref()
        .and_then(|key| state.sessions.pop_started(&authed.principal.id, key))
        .or_else(|| {
            body.item_id
                .as_deref()
                .and_then(|key| state.sessions.pop_started(&authed.principal.id, key))
        });
    let position_ms = body
        .position_ticks
        .map(|ticks| (ticks / (TICKS_PER_SECOND / 1000)).max(0));
    let stop = |reached_end, counted| AppStop {
        client: PlayClient::Jellyfin,
        position_ms,
        failed: body.failed,
        reached_end: Some(reached_end),
        counted,
    };
    if body.failed {
        // A failed stop counts nothing, so its track is looked up for the
        // playback event alone: a lookup that fails changes no answer.
        if let Some(item_id) = body.item_id.as_deref() {
            match report_file_id(&state, item_id).await {
                Ok(Some(file_id)) => {
                    state.sessions.playback_ended(
                        &file_id,
                        &authed.principal.id,
                        stop(false, false),
                    );
                }
                Ok(None) => {}
                Err(failed) => {
                    tracing::warn!(?failed, "a failed stop's track could not be looked up");
                }
            }
        }
        return Ok(no_content());
    }
    let Some(item_id) = body.item_id.as_deref() else {
        return Ok(no_content());
    };
    let Some(file_id) = report_file_id(&state, item_id).await? else {
        return Ok(no_content());
    };
    let runtime = match body.run_time_ticks {
        Some(ticks) => Some(ticks),
        None => state
            .library
            .track(&authed.principal.id, &file_id)
            .await?
            .and_then(|t| builders::ticks(t.duration_seconds)),
    };
    let reached_end = should_scrobble(body.position_ticks, runtime);
    let mut counted = false;
    if reached_end {
        let played = state.sessions.record_play(
            &file_id,
            &authed.principal.id,
            started_at.map(|ts| ts as f64),
        );
        if !played.taken {
            tracing::warn!("jellyfin scrobble was refused");
        }
        counted = played.saved;
    }
    state
        .sessions
        .playback_ended(&file_id, &authed.principal.id, stop(reached_end, counted));
    Ok(no_content())
}

pub(super) async fn sessions_ping(_caller: Authed) -> Response {
    no_content()
}

/// No session registry stores reported capabilities; accept and 204 to
/// avoid a 404.
pub(super) async fn sessions_capabilities(_caller: Authed) -> Response {
    no_content()
}
