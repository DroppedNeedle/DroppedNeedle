//! Aggregate play counts for administrators. No listening rows leave the store.

use std::collections::HashMap;

use axum::{Json, extract::State};
use droppedneedle_auth::Admin;
use droppedneedle_kernel::{error::ApiError, extract::ValidJson};
use rusqlite::types::Value;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{LibraryDeps, services::LibraryFailure, sql, store};

const MAX_ITEMS: usize = 250;

#[derive(Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct PlayTotalsRequest {
    /// Local artist IDs.
    #[serde(default)]
    artists: Vec<String>,
    /// Local album IDs.
    #[serde(default)]
    albums: Vec<String>,
    /// Local track IDs.
    #[serde(default)]
    tracks: Vec<String>,
}

#[derive(Default, Serialize, ToSchema)]
pub(super) struct PlayTotals {
    artists: HashMap<String, u64>,
    albums: HashMap<String, u64>,
    tracks: HashMap<String, u64>,
}

/// Read the server's aggregate play counts for at most 250 local items.
#[utoipa::path(
    post,
    tag = "library",
    path = "/api/v3/library/play-totals",
    request_body = PlayTotalsRequest,
    responses(
        (status = 200, description = "Server play counts keyed by local item ID; zero counts are omitted", body = PlayTotals),
        (status = 400, description = "Too many item IDs or invalid body"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Not an administrator"),
    )
)]
pub(super) async fn lookup_play_totals(
    State(deps): State<LibraryDeps>,
    _caller: Admin,
    ValidJson(body): ValidJson<PlayTotalsRequest>,
) -> Result<Json<PlayTotals>, ApiError> {
    if body.artists.len() + body.albums.len() + body.tracks.len() > MAX_ITEMS {
        return Err(
            LibraryFailure::InvalidInput("At most 250 item IDs per request.".to_owned()).into(),
        );
    }
    Ok(Json(totals(&deps, body).await?))
}

pub(super) async fn artist_totals(
    deps: &LibraryDeps,
    artists: Vec<String>,
) -> Result<HashMap<String, u64>, LibraryFailure> {
    Ok(totals(
        deps,
        PlayTotalsRequest {
            artists,
            ..Default::default()
        },
    )
    .await?
    .artists)
}

pub(super) async fn album_totals(
    deps: &LibraryDeps,
    albums: Vec<String>,
) -> Result<HashMap<String, u64>, LibraryFailure> {
    Ok(totals(
        deps,
        PlayTotalsRequest {
            albums,
            ..Default::default()
        },
    )
    .await?
    .albums)
}

pub(super) async fn track_totals(
    deps: &LibraryDeps,
    tracks: Vec<String>,
) -> Result<HashMap<String, u64>, LibraryFailure> {
    Ok(totals(
        deps,
        PlayTotalsRequest {
            tracks,
            ..Default::default()
        },
    )
    .await?
    .tracks)
}

async fn totals(deps: &LibraryDeps, body: PlayTotalsRequest) -> Result<PlayTotals, LibraryFailure> {
    let input = serde_json::json!({
        "artists": body.artists,
        "albums": body.albums,
        "tracks": body.tracks,
    })
    .to_string();
    let totals = deps
        .catalog
        .read("library.play_totals", move |conn| {
            let mut totals = PlayTotals::default();
            for (kind, id, count) in store::rows(
                conn,
                sql::SERVER_PLAY_TOTALS.text(),
                &[Value::Text(input)],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )? {
                let group = match kind.as_str() {
                    "artists" => &mut totals.artists,
                    "albums" => &mut totals.albums,
                    "tracks" => &mut totals.tracks,
                    _ => continue,
                };
                group.insert(id, store::unsigned(count));
            }
            Ok(totals)
        })
        .await?;
    Ok(totals)
}
