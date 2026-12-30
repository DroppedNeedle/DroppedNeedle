//! Thin Axum handlers and route registration for `/api/v3/sound/*` and
//! `/api/v3/library/albums/{id}/similar-by-ear`.

use axum::{
    Json,
    extract::{Path, State},
};
use droppedneedle_auth::User;
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::{ValidJson, ValidQuery};
use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_library::sound::SoundViewScope;

use super::models::{
    AlchemyRequest, AlchemyResponse, ClockRightNowRequest, ClockRightNowResponse, DjPicksRequest,
    DjPicksResponse, JourneyRequest, JourneyResponse, RerollHopRequest, RerollHopResponse,
    SimilarAlbumsByEarQuery, SimilarAlbumsByEarResponse, SoundClockQuery, SoundClockResponse,
    SoundMapAlbumTracksResponse, SoundMapInspectRequest, SoundMapInspectResponse, SoundMapResponse,
    SoundMapTracksRequest, SoundMapTracksResponse, SoundStatusResponse, SoundTagTracksQuery,
    SoundTagTracksResponse, SoundTagsQuery, SoundTagsResponse, SoundViewQuery, TasteDriftResponse,
};
use super::{SoundDeps, alchemy, dj, journey, map, tags};

/// Mount all Sound Hub, Similar Albums by Ear, and Queue DJ routes (`User` posture).
pub fn routes() -> Routes<SoundDeps> {
    Routes::new()
        .user(routes!(get_sound_status))
        .user(routes!(get_sound_map))
        .user(routes!(get_sound_map_album_tracks))
        .user(routes!(inspect_sound_map))
        .user(routes!(sound_map_tracks))
        .user(routes!(create_sound_journey))
        .user(routes!(reroll_sound_journey_hop))
        .user(routes!(post_sound_alchemy))
        .user(routes!(get_sound_tags))
        .user(routes!(get_sound_tag_tracks))
        .user(routes!(get_similar_albums_by_ear))
        .user(routes!(get_sound_clock))
        .user(routes!(post_sound_clock_right_now))
        .user(routes!(get_sound_clock_drift))
        .user(routes!(post_sound_dj_picks))
}

/// Sound engine status for signed-in users (no admin paths, error traces, or private counts).
#[utoipa::path(
    get,
    tag = "sound",
    path = "/api/v3/sound/status",
    responses(
        (status = 200, description = "Sound analysis readiness and counts", body = SoundStatusResponse),
        (status = 401, description = "Not authenticated"),
        (status = 409, description = "SOUND_ANALYSIS_UNREADABLE: settings could not be read"),
    )
)]
pub async fn get_sound_status(
    State(deps): State<SoundDeps>,
    _caller: User,
) -> Result<Json<SoundStatusResponse>, ApiError> {
    map::status(&deps).await.map(Json).map_err(ApiError::from)
}

/// In-memory 2D Sound Map projection scoped to the caller's library or whole server.
#[utoipa::path(
    get,
    tag = "sound",
    path = "/api/v3/sound/map",
    params(SoundViewQuery),
    responses(
        (status = 200, description = "2D Sound Map projection", body = SoundMapResponse),
        (status = 400, description = "Bad query string"),
        (status = 401, description = "Not authenticated"),
        (status = 409, description = "SOUND_ANALYSIS_OFF or SOUND_ANALYSIS_UNREADABLE"),
    )
)]
pub async fn get_sound_map(
    State(deps): State<SoundDeps>,
    User(caller): User,
    ValidQuery(query): ValidQuery<SoundViewQuery>,
) -> Result<Json<SoundMapResponse>, ApiError> {
    map::sound_map(&deps, &caller, query.view.unwrap_or(SoundViewScope::Mine))
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Expand one album's tracks in local 2D acoustic space around its sleeve for Needle-Drop audition.
#[utoipa::path(
    get,
    tag = "sound",
    path = "/api/v3/sound/map/album/{id}/tracks",
    params(
        ("id" = String, Path, description = "Local album id or alias"),
        SoundViewQuery,
    ),
    responses(
        (status = 200, description = "Tracks expanded around an album centroid on the 2D Sound Map", body = SoundMapAlbumTracksResponse),
        (status = 400, description = "Bad query string"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown album or not visible in caller scope"),
        (status = 409, description = "SOUND_ANALYSIS_OFF or SOUND_ANALYSIS_UNREADABLE"),
    )
)]
pub async fn get_sound_map_album_tracks(
    State(deps): State<SoundDeps>,
    User(caller): User,
    Path(album_id): Path<String>,
    ValidQuery(query): ValidQuery<SoundViewQuery>,
) -> Result<Json<SoundMapAlbumTracksResponse>, ApiError> {
    map::map_album_tracks(
        &deps,
        &caller,
        &album_id,
        query.view.unwrap_or(SoundViewScope::Mine),
    )
    .await
    .map(Json)
    .map_err(ApiError::from)
}

/// Inspect metadata for 1 to 20 albums on the 2D Sound Map.
#[utoipa::path(
    post,
    tag = "sound",
    path = "/api/v3/sound/map/inspect",
    request_body = SoundMapInspectRequest,
    responses(
        (status = 200, description = "Album details for hovered or selected map points", body = SoundMapInspectResponse),
        (status = 400, description = "album_ids must contain between 1 and 20 ids"),
        (status = 401, description = "Not authenticated"),
        (status = 409, description = "SOUND_ANALYSIS_OFF or SOUND_ANALYSIS_UNREADABLE"),
    )
)]
pub async fn inspect_sound_map(
    State(deps): State<SoundDeps>,
    User(caller): User,
    ValidJson(body): ValidJson<SoundMapInspectRequest>,
) -> Result<Json<SoundMapInspectResponse>, ApiError> {
    map::map_inspect(&deps, &caller, &body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Gather playable, skip-filtered tracks spread across 1 to 500 selected map albums.
#[utoipa::path(
    post,
    tag = "sound",
    path = "/api/v3/sound/map/tracks",
    request_body = SoundMapTracksRequest,
    responses(
        (status = 200, description = "Playable tracks from selected map albums", body = SoundMapTracksResponse),
        (status = 400, description = "Invalid album_ids or limit"),
        (status = 401, description = "Not authenticated"),
        (status = 409, description = "SOUND_ANALYSIS_OFF or SOUND_ANALYSIS_UNREADABLE"),
    )
)]
pub async fn sound_map_tracks(
    State(deps): State<SoundDeps>,
    User(caller): User,
    ValidJson(body): ValidJson<SoundMapTracksRequest>,
) -> Result<Json<SoundMapTracksResponse>, ApiError> {
    map::map_tracks(&deps, &caller, &body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Build an A-to-B sonic journey between two analysed tracks.
#[utoipa::path(
    post,
    tag = "sound",
    path = "/api/v3/sound/journey",
    request_body = JourneyRequest,
    responses(
        (status = 200, description = "Ordered sonic journey with hop smoothness", body = JourneyResponse),
        (status = 400, description = "Invalid track ids or step count"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Start or destination track not found or not analysed"),
        (status = 409, description = "SOUND_ANALYSIS_OFF or SOUND_ANALYSIS_UNREADABLE"),
    )
)]
pub async fn create_sound_journey(
    State(deps): State<SoundDeps>,
    User(caller): User,
    ValidJson(body): ValidJson<JourneyRequest>,
) -> Result<Json<JourneyResponse>, ApiError> {
    journey::journey(&deps, &caller, &body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Instant single-hop reroll finding the best alternative bridge between two neighbouring steps.
#[utoipa::path(
    post,
    tag = "sound",
    path = "/api/v3/sound/journey/reroll-hop",
    request_body = RerollHopRequest,
    responses(
        (status = 200, description = "Alternative bridge track between prev and next steps", body = RerollHopResponse),
        (status = 400, description = "Invalid track ids or banned list"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Neighbour track not found or not analysed"),
        (status = 409, description = "SOUND_ANALYSIS_OFF or SOUND_ANALYSIS_UNREADABLE"),
    )
)]
pub async fn reroll_sound_journey_hop(
    State(deps): State<SoundDeps>,
    User(caller): User,
    ValidJson(body): ValidJson<RerollHopRequest>,
) -> Result<Json<RerollHopResponse>, ApiError> {
    journey::reroll_hop(&deps, &caller, &body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// 3-slot Sound Alchemy vector mixer (`A + w_b*B - w_c*C`) with novelty steering.
#[utoipa::path(
    post,
    tag = "sound",
    path = "/api/v3/sound/alchemy",
    request_body = AlchemyRequest,
    responses(
        (status = 200, description = "Ranked tracks matching the blended Sound Alchemy vector", body = AlchemyResponse),
        (status = 400, description = "Invalid seed ids, weights, or limit"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Seed track not found or not analysed"),
        (status = 409, description = "SOUND_ANALYSIS_OFF or SOUND_ANALYSIS_UNREADABLE"),
    )
)]
pub async fn post_sound_alchemy(
    State(deps): State<SoundDeps>,
    User(caller): User,
    ValidJson(body): ValidJson<AlchemyRequest>,
) -> Result<Json<AlchemyResponse>, ApiError> {
    alchemy::alchemy(&deps, &caller, &body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Live co-occurrence counts across the 14 curated sound tags.
#[utoipa::path(
    get,
    tag = "sound",
    path = "/api/v3/sound/tags",
    params(SoundTagsQuery),
    responses(
        (status = 200, description = "Curated sound tag co-occurrence counts", body = SoundTagsResponse),
        (status = 400, description = "Invalid or duplicate curated tag selection"),
        (status = 401, description = "Not authenticated"),
        (status = 409, description = "SOUND_ANALYSIS_OFF or SOUND_ANALYSIS_UNREADABLE"),
    )
)]
pub async fn get_sound_tags(
    State(deps): State<SoundDeps>,
    User(caller): User,
    ValidQuery(query): ValidQuery<SoundTagsQuery>,
) -> Result<Json<SoundTagsResponse>, ApiError> {
    tags::tags_summary(&deps, &caller, &query)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Playable tracks matching 1 to 3 curated sound tags, ranked by calibrated lift.
#[utoipa::path(
    get,
    tag = "sound",
    path = "/api/v3/sound/tags/tracks",
    params(SoundTagTracksQuery),
    responses(
        (status = 200, description = "Tracks matching the selected curated sound tags", body = SoundTagTracksResponse),
        (status = 400, description = "Invalid tags or limit"),
        (status = 401, description = "Not authenticated"),
        (status = 409, description = "SOUND_ANALYSIS_OFF or SOUND_ANALYSIS_UNREADABLE"),
    )
)]
pub async fn get_sound_tag_tracks(
    State(deps): State<SoundDeps>,
    User(caller): User,
    ValidQuery(query): ValidQuery<SoundTagTracksQuery>,
) -> Result<Json<SoundTagTracksResponse>, ApiError> {
    tags::tags_tracks(&deps, &caller, &query)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Acoustically similar albums by ear (works for matched and unmatched local albums).
#[utoipa::path(
    get,
    tag = "library",
    path = "/api/v3/library/albums/{id}/similar-by-ear",
    params(
        ("id" = String, Path, description = "Local album id or alias"),
        SimilarAlbumsByEarQuery,
    ),
    responses(
        (status = 200, description = "Albums sounding close to this album", body = SimilarAlbumsByEarResponse),
        (status = 400, description = "Invalid query parameter"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown album"),
        (status = 409, description = "SOUND_ANALYSIS_OFF or SOUND_ANALYSIS_UNREADABLE"),
    )
)]
pub async fn get_similar_albums_by_ear(
    State(deps): State<SoundDeps>,
    User(caller): User,
    Path(album_id): Path<String>,
    ValidQuery(query): ValidQuery<SimilarAlbumsByEarQuery>,
) -> Result<Json<SimilarAlbumsByEarResponse>, ApiError> {
    map::similar_albums_by_ear(&deps, &caller, &album_id, &query)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Caller's strictly private Listening Clock and Time-of-Day mixes (read-only).
#[utoipa::path(
    get,
    tag = "sound",
    path = "/api/v3/sound/clock",
    params(SoundClockQuery),
    responses(
        (status = 200, description = "Private 24h listening clock and time-of-day mixes", body = SoundClockResponse),
        (status = 400, description = "Invalid IANA timezone"),
        (status = 401, description = "Not authenticated"),
        (status = 409, description = "SOUND_ANALYSIS_UNREADABLE: settings could not be read"),
    )
)]
pub async fn get_sound_clock(
    State(deps): State<SoundDeps>,
    User(caller): User,
    ValidQuery(query): ValidQuery<SoundClockQuery>,
) -> Result<Json<SoundClockResponse>, ApiError> {
    super::clock(&deps, &caller, &query)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Continuous "Play for Right Now" circadian radio centered on the caller's exact current local hour.
#[utoipa::path(
    post,
    tag = "sound",
    path = "/api/v3/sound/clock/right-now",
    request_body = ClockRightNowRequest,
    responses(
        (status = 200, description = "Private current-hour circadian radio mix", body = ClockRightNowResponse),
        (status = 400, description = "Invalid timezone or limit"),
        (status = 401, description = "Not authenticated"),
        (status = 409, description = "SOUND_ANALYSIS_OFF or SOUND_ANALYSIS_UNREADABLE"),
    )
)]
pub async fn post_sound_clock_right_now(
    State(deps): State<SoundDeps>,
    User(caller): User,
    ValidJson(body): ValidJson<ClockRightNowRequest>,
) -> Result<Json<ClockRightNowResponse>, ApiError> {
    super::clock_right_now(&deps, &caller, &body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Strictly private quarterly taste-drift eras projected onto the caller's 2D Sound Map.
#[utoipa::path(
    get,
    tag = "sound",
    path = "/api/v3/sound/clock/drift",
    params(SoundClockQuery),
    responses(
        (status = 200, description = "Private quarterly taste-drift eras on the 2D Sound Map", body = TasteDriftResponse),
        (status = 400, description = "Invalid IANA timezone"),
        (status = 401, description = "Not authenticated"),
        (status = 409, description = "SOUND_ANALYSIS_OFF or SOUND_ANALYSIS_UNREADABLE"),
    )
)]
pub async fn get_sound_clock_drift(
    State(deps): State<SoundDeps>,
    User(caller): User,
    ValidQuery(query): ValidQuery<SoundClockQuery>,
) -> Result<Json<TasteDriftResponse>, ApiError> {
    super::clock_drift(&deps, &caller, &query)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Stateless Queue DJ picks for bridge, freeze, deep_cut, lineage, or scout (zero outbound HTTP).
#[utoipa::path(
    post,
    tag = "sound",
    path = "/api/v3/sound/dj/picks",
    request_body = DjPicksRequest,
    responses(
        (status = 200, description = "Evidence-backed Queue DJ picks", body = DjPicksResponse),
        (status = 400, description = "Invalid mode arguments, exclude list, min_rating, or limit"),
        (status = 401, description = "Not authenticated"),
        (status = 409, description = "SOUND_ANALYSIS_OFF or SOUND_ANALYSIS_UNREADABLE"),
    )
)]
pub async fn post_sound_dj_picks(
    State(deps): State<SoundDeps>,
    User(caller): User,
    ValidJson(body): ValidJson<DjPicksRequest>,
) -> Result<Json<DjPicksResponse>, ApiError> {
    dj::dj_picks(&deps, &caller, &body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}
