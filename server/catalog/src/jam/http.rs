//! The Jam routes, all for signed-in people. A person is in one Jam at
//! most, so only an invite names one. Who may do what is the service's.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use droppedneedle_auth::User;
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::error::{ApiError, Unavailable};
use droppedneedle_kernel::events::{JamChanged, JamSteerAction};
use droppedneedle_kernel::extract::ValidJson;
use droppedneedle_kernel::mount::{Routes, routes};
use serde::Deserialize;
use utoipa::ToSchema;

use super::service::{JamError, JamService, Who};
use super::{JamWord, MyJam};
use crate::local::stores::StoreError;

/// The host's word came from a page that is not the one that plays.
const JAM_PLAYS_ELSEWHERE: &str = "JAM_PLAYS_ELSEWHERE";

/// The Jam routes.
pub fn routes() -> Routes<JamService> {
    Routes::new()
        .user(routes!(my_jam, start_jam, change_jam_settings, leave_jam))
        .user(routes!(invite_to_jam))
        .user(routes!(join_jam, decline_jam))
        .user(routes!(let_in_jam_person, remove_jam_person))
        .user(routes!(add_jam_songs, remove_jam_songs))
        .user(routes!(place_jam_songs))
        .user(routes!(set_jam_playing))
        .user(routes!(ask_jam_playing))
}

/// A Jam to start from what the caller's page plays.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct JamStart {
    /// Library track ids, 1 to 500, the one playing first.
    pub track_ids: Vec<String>,
    /// What the caller's page says about that one.
    #[serde(flatten)]
    pub word: JamWord,
    /// Accounts to ask to it, 20 at most.
    #[serde(default)]
    pub user_ids: Vec<String>,
}

/// The host's settings. What is absent stays.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct JamSettings {
    /// Its name, 1 to 80 letters.
    pub name: Option<String>,
    /// Whether songs from anyone but the host wait for the host's OK.
    pub songs_wait: Option<bool>,
    /// Whether everyone with an account in the Jam may skip, seek and move
    /// songs. Guests never may.
    pub members_steer: Option<bool>,
}

/// Accounts to ask to a Jam.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct JamInvites {
    /// The accounts, 20 at most. Those in the Jam, or asked already, are
    /// passed over.
    pub user_ids: Vec<String>,
}

/// Songs to add to a Jam.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct JamSongsAdd {
    /// Library track ids, in order.
    pub track_ids: Vec<String>,
    /// Right after the song playing, which only the host may ask for.
    #[serde(default)]
    pub next: bool,
}

/// Songs to take out of a Jam.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct JamSongsRemove {
    /// The songs, by their numbers in the Jam.
    pub song_ids: Vec<i64>,
}

/// Where songs of a Jam go.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct JamSongsPlace {
    /// The songs, by their numbers in the Jam, in the order they go in.
    pub song_ids: Vec<i64>,
    /// The song they go after. Absent: after the requests still to come.
    pub after: Option<i64>,
}

/// What a page of the host's plays.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct JamPlays {
    /// Play the Jam here, when another page plays it.
    #[serde(default)]
    pub take: bool,
    /// The song, by its number in the Jam.
    pub song_id: i64,
    /// What the page says about it.
    #[serde(flatten)]
    pub word: JamWord,
}

/// What a person in the Jam asks the host's playing device to do.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct JamPlayingAsk {
    /// What to do: skip forward, skip back, or seek.
    pub does: JamSteerAction,
    /// The song on the line when the person pressed.
    pub song_id: i64,
    /// Where to seek, milliseconds; required for `seek`, absent otherwise.
    #[serde(default)]
    pub position_ms: Option<i64>,
}

/// The Jam you are in, whole, and the ones that invite you.
#[utoipa::path(get, tag = "jam", path = "/api/v3/jam",
    responses(
        (status = 200, description = "Your Jam, or null, and your invites", body = MyJam),
        (status = 401, description = "Not authenticated"),
    ))]
pub async fn my_jam(
    State(jams): State<JamService>,
    User(caller): User,
) -> Result<Json<MyJam>, ApiError> {
    Ok(Json(jams.mine(caller.user_id()).await?))
}

/// Start a Jam from your queue and ask people to it. Songs that are not in
/// the library stay out.
#[utoipa::path(post, tag = "jam", path = "/api/v3/jam",
    request_body = JamStart,
    responses(
        (status = 201, description = "The whole Jam", body = JamChanged),
        (status = 400, description = "The first song is not in the library, a song the caller may not play, a person nobody can ask, or a bad player or spot (INVALID_INPUT)"),
        (status = 401, description = "Not authenticated"),
        (status = 409, description = "You are in a Jam, or it would hold too many songs or people (CONFLICT)"),
    ))]
pub async fn start_jam(
    State(jams): State<JamService>,
    User(caller): User,
    ValidJson(body): ValidJson<JamStart>,
) -> Result<(StatusCode, Json<JamChanged>), ApiError> {
    let jam = jams
        .start(caller.user_id(), &body.track_ids, body.word, body.user_ids)
        .await?;
    Ok((StatusCode::CREATED, Json(jam)))
}

/// Rename your Jam, or change whether songs wait or members can skip and move
/// songs. The host only.
#[utoipa::path(patch, tag = "jam", path = "/api/v3/jam",
    request_body = JamSettings,
    responses(
        (status = 200, description = "What changed", body = JamChanged),
        (status = 400, description = "A bad name (INVALID_INPUT)"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "You do not host it"),
        (status = 404, description = "You are in no Jam"),
    ))]
pub async fn change_jam_settings(
    State(jams): State<JamService>,
    User(caller): User,
    ValidJson(body): ValidJson<JamSettings>,
) -> Result<Json<JamChanged>, ApiError> {
    let jam = jams
        .settings(
            caller.user_id(),
            body.name.as_deref(),
            body.songs_wait,
            body.members_steer,
        )
        .await?;
    Ok(Json(jam))
}

/// Leave the Jam. The host ends it, for everyone.
#[utoipa::path(delete, tag = "jam", path = "/api/v3/jam",
    responses(
        (status = 204, description = "Left, or ended"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "You are in no Jam"),
    ))]
pub async fn leave_jam(
    State(jams): State<JamService>,
    User(caller): User,
) -> Result<StatusCode, ApiError> {
    jams.leave(caller.user_id()).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Ask people to your Jam. The host only.
#[utoipa::path(post, tag = "jam", path = "/api/v3/jam/invites",
    request_body = JamInvites,
    responses(
        (status = 200, description = "What changed", body = JamChanged),
        (status = 400, description = "Someone who chose no display name, or no such account (INVALID_INPUT)"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "You do not host it"),
        (status = 404, description = "You are in no Jam"),
        (status = 409, description = "More than 20 people (CONFLICT)"),
    ))]
pub async fn invite_to_jam(
    State(jams): State<JamService>,
    User(caller): User,
    ValidJson(body): ValidJson<JamInvites>,
) -> Result<Json<JamChanged>, ApiError> {
    Ok(Json(jams.invite(caller.user_id(), body.user_ids).await?))
}

/// Join a Jam that invites you.
#[utoipa::path(post, tag = "jam", path = "/api/v3/jam/invites/{jam_id}",
    params(("jam_id" = String, Path, description = "The Jam")),
    responses(
        (status = 200, description = "The whole Jam", body = JamChanged),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "No such Jam invites you"),
        (status = 409, description = "You are in a Jam (CONFLICT)"),
    ))]
pub async fn join_jam(
    State(jams): State<JamService>,
    User(caller): User,
    Path(jam_id): Path<String>,
) -> Result<Json<JamChanged>, ApiError> {
    Ok(Json(jams.join(caller.user_id(), &jam_id).await?))
}

/// Turn down a Jam that invites you.
#[utoipa::path(delete, tag = "jam", path = "/api/v3/jam/invites/{jam_id}",
    params(("jam_id" = String, Path, description = "The Jam")),
    responses(
        (status = 204, description = "Turned down"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "No such Jam invites you"),
    ))]
pub async fn decline_jam(
    State(jams): State<JamService>,
    User(caller): User,
    Path(jam_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    jams.decline(caller.user_id(), &jam_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Let a guest waiting at the door into your Jam. The host only.
#[utoipa::path(post, tag = "jam", path = "/api/v3/jam/people/{person_id}",
    params(("person_id" = i64, Path, description = "The guest, by their number in the Jam")),
    responses(
        (status = 200, description = "What changed", body = JamChanged),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "You do not host it"),
        (status = 404, description = "You are in no Jam"),
        (status = 409, description = "They are not waiting at the door, or 50 guests are in (CONFLICT)"),
    ))]
pub async fn let_in_jam_person(
    State(jams): State<JamService>,
    User(caller): User,
    Path(person_id): Path<i64>,
) -> Result<Json<JamChanged>, ApiError> {
    Ok(Json(jams.let_in(caller.user_id(), person_id).await?))
}

/// Take a person out of your Jam, or take their invite back. The host only.
#[utoipa::path(delete, tag = "jam", path = "/api/v3/jam/people/{person_id}",
    params(("person_id" = i64, Path, description = "The person, by their number in the Jam")),
    responses(
        (status = 200, description = "What changed", body = JamChanged),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "You do not host it"),
        (status = 404, description = "You are in no Jam"),
        (status = 409, description = "They are not in it any more, or that is you (CONFLICT)"),
    ))]
pub async fn remove_jam_person(
    State(jams): State<JamService>,
    User(caller): User,
    Path(person_id): Path<i64>,
) -> Result<Json<JamChanged>, ApiError> {
    Ok(Json(jams.remove_person(caller.user_id(), person_id).await?))
}

/// Add songs to the Jam. The host's go last, or next; anyone else's take
/// their turn, or wait for the host's OK. Songs that are not in the library
/// stay out, and someone whose library is restricted adds only songs they
/// may play.
#[utoipa::path(post, tag = "jam", path = "/api/v3/jam/songs",
    request_body = JamSongsAdd,
    responses(
        (status = 200, description = "What changed", body = JamChanged),
        (status = 400, description = "None of them is in the library, or one the caller may not play (INVALID_INPUT)"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Only the host plays a song next"),
        (status = 404, description = "You are in no Jam"),
        (status = 409, description = "More than 500 songs to play or waiting (CONFLICT)"),
    ))]
pub async fn add_jam_songs(
    State(jams): State<JamService>,
    User(caller): User,
    ValidJson(body): ValidJson<JamSongsAdd>,
) -> Result<Json<JamChanged>, ApiError> {
    let jam = jams
        .add(
            Who::Account(caller.user_id().to_owned()),
            &body.track_ids,
            body.next,
        )
        .await?;
    Ok(Json(jam))
}

/// Take songs out of the Jam: the host any, anyone else their own. The song
/// playing stays in.
#[utoipa::path(delete, tag = "jam", path = "/api/v3/jam/songs",
    request_body = JamSongsRemove,
    responses(
        (status = 200, description = "What changed", body = JamChanged),
        (status = 400, description = "More songs than a Jam holds (INVALID_INPUT)"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "One of them is someone else's, and none goes"),
        (status = 404, description = "You are in no Jam"),
        (status = 409, description = "None of them is there, or only the one playing (CONFLICT)"),
    ))]
pub async fn remove_jam_songs(
    State(jams): State<JamService>,
    User(caller): User,
    ValidJson(body): ValidJson<JamSongsRemove>,
) -> Result<Json<JamChanged>, ApiError> {
    Ok(Json(
        jams.remove(Who::Account(caller.user_id().to_owned()), body.song_ids)
            .await?,
    ))
}

/// Move songs of a Jam, or (host only) let in those that wait. Nothing goes
/// before the song playing. Members may move upcoming songs once the host
/// turns it on.
#[utoipa::path(post, tag = "jam", path = "/api/v3/jam/songs/place",
    request_body = JamSongsPlace,
    responses(
        (status = 200, description = "What changed", body = JamChanged),
        (status = 400, description = "No song, one after itself, or more than a Jam holds (INVALID_INPUT)"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Only the host can do that"),
        (status = 404, description = "You are in no Jam"),
        (status = 409, description = "One of them is gone or playing, and none moves (CONFLICT)"),
    ))]
pub async fn place_jam_songs(
    State(jams): State<JamService>,
    User(caller): User,
    ValidJson(body): ValidJson<JamSongsPlace>,
) -> Result<Json<JamChanged>, ApiError> {
    let jam = jams
        .place(
            Who::Account(caller.user_id().to_owned()),
            body.song_ids,
            body.after,
        )
        .await?;
    Ok(Json(jam))
}

/// Say what your page plays. The host only, from the page that plays the
/// Jam or takes it over.
#[utoipa::path(put, tag = "jam", path = "/api/v3/jam/playing",
    request_body = JamPlays,
    responses(
        (status = 200, description = "What changed", body = JamChanged),
        (status = 400, description = "A bad player or spot (INVALID_INPUT)"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "You do not host it"),
        (status = 404, description = "You are in no Jam"),
        (status = 409, description = "Another page plays the Jam (JAM_PLAYS_ELSEWHERE), or the song is not in its queue (CONFLICT)"),
    ))]
pub async fn set_jam_playing(
    State(jams): State<JamService>,
    User(caller): User,
    ValidJson(body): ValidJson<JamPlays>,
) -> Result<Json<JamChanged>, ApiError> {
    let jam = jams
        .playing(caller.user_id(), body.song_id, body.word, body.take)
        .await?;
    Ok(Json(jam))
}

/// Ask the host's playing device to skip or seek. The host on any page, and
/// accounts in the Jam once the host turns it on.
#[utoipa::path(post, tag = "jam", path = "/api/v3/jam/playing/ask",
    request_body = JamPlayingAsk,
    responses(
        (status = 200, description = "What changed, or the Jam as it is when another song plays or a wish is still waiting", body = JamChanged),
        (status = 400, description = "A bad or unexpected position (INVALID_INPUT)"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Only the host can do that"),
        (status = 404, description = "You are in no Jam"),
        (status = 409, description = "The Jam is paused or playing from an app (CONFLICT)"),
    ))]
pub async fn ask_jam_playing(
    State(jams): State<JamService>,
    User(caller): User,
    ValidJson(body): ValidJson<JamPlayingAsk>,
) -> Result<Json<JamChanged>, ApiError> {
    let jam = jams
        .ask(
            Who::Account(caller.user_id().to_owned()),
            body.does,
            body.song_id,
            body.position_ms,
        )
        .await?;
    Ok(Json(jam))
}

impl From<JamError> for ApiError {
    fn from(error: JamError) -> Self {
        match error {
            JamError::NotFound => Self::not_found(),
            JamError::NotAllowed(message) => Self::forbidden(message),
            JamError::PlaysElsewhere => Self::new(
                StatusCode::CONFLICT,
                JAM_PLAYS_ELSEWHERE,
                "Playing on another device or tab now",
            ),
            JamError::Conflict(message) => Self::conflict(message),
            JamError::Invalid(message) => Self::invalid_input(message),
            JamError::Db(error @ DbError::Busy { .. }) => {
                Self::unavailable(Unavailable::ServerBusy, error)
            }
            JamError::Library(error @ StoreError::Busy(_)) => {
                Self::unavailable(Unavailable::ServerBusy, error)
            }
            JamError::Db(error) => Self::internal(error),
            JamError::Library(error) => Self::internal(error),
        }
    }
}
