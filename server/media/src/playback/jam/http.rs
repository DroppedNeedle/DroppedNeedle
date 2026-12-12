//! The Jam routes, all for signed-in people; the service checks who may do
//! what in each Jam.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::service::{JamError, JamService};
use super::{JamApproval, JamView, MyJams};
use droppedneedle_auth::User;
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::error::{ApiError, Unavailable};
use droppedneedle_kernel::events::JamAction;
use droppedneedle_kernel::extract::ValidJson;
use droppedneedle_kernel::mount::{Routes, routes};

/// The Jam routes.
pub fn routes<S>() -> Routes<S>
where
    S: Clone + Send + Sync + 'static,
    JamService: axum::extract::FromRef<S>,
{
    Routes::new()
        .user(routes!(start_jam))
        .user(routes!(my_jams))
        .user(routes!(jam_clock))
        .user(routes!(get_jam))
        .user(routes!(invite_people))
        .user(routes!(join_jam))
        .user(routes!(leave_jam))
        .user(routes!(remove_member))
        .user(routes!(end_jam))
        .user(routes!(add_songs))
        .user(routes!(remove_song))
        .user(routes!(move_song))
        .user(routes!(approve_song))
        .user(routes!(set_playing))
        .user(routes!(jam_settings))
        .user(routes!(control_jam))
        .user(routes!(clear_jam))
}

/// A Jam to start from the caller's queue.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct StartJam {
    /// Its name; "<your name>'s Jam" when absent.
    pub name: Option<String>,
    /// The queue's library tracks, in order.
    pub track_ids: Vec<String>,
    /// Which of them plays now, by index.
    pub playing_index: Option<usize>,
}

/// People to invite.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct InvitePeople {
    /// Their accounts.
    pub user_ids: Vec<String>,
}

/// Songs to add.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct AddSongs {
    /// Library tracks, in order.
    pub track_ids: Vec<String>,
    /// Right after the song playing, rather than at the end.
    #[serde(default)]
    pub next: bool,
}

/// Where a song moves.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct MoveSong {
    /// The song it follows; the top of what is next when absent.
    pub after_item_id: Option<i64>,
}

/// The song playing now.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct SetPlaying {
    /// The song, or none.
    pub item_id: Option<i64>,
}

/// The host's settings.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct JamSettings {
    /// Its name, 1 to 80 characters.
    pub name: String,
    /// Whether members' songs wait for the host's OK.
    pub approval: JamApproval,
    /// Whether members may skip songs and move them, as the host does.
    pub members_control: bool,
}

/// What to ask the device playing a Jam.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ControlJam {
    /// Skip to the next or previous song, or seek.
    pub action: JamAction,
    /// Where to go, for a seek, in milliseconds.
    pub position_ms: Option<i64>,
}

/// Start a Jam from your queue.
#[utoipa::path(post, tag = "jams", path = "/api/v3/jams",
    request_body = StartJam,
    responses(
        (status = 201, description = "The new Jam", body = JamView),
        (status = 400, description = "Too many songs, a song not in the library, or a bad name"),
        (status = 401, description = "Not authenticated"),
        (status = 409, description = "You're already in a Jam"),
    ))]
pub async fn start_jam(
    State(jams): State<JamService>,
    User(user): User,
    ValidJson(body): ValidJson<StartJam>,
) -> Result<(StatusCode, Json<JamView>), ApiError> {
    let view = jams
        .start(
            user.user_id(),
            body.name,
            body.track_ids,
            body.playing_index,
        )
        .await
        .map_err(map)?;
    Ok((StatusCode::CREATED, Json(view)))
}

/// Your Jam and the Jams you're invited to.
#[utoipa::path(get, tag = "jams", path = "/api/v3/jams/mine",
    responses(
        (status = 200, description = "Your Jam and invites", body = MyJams),
        (status = 401, description = "Not authenticated"),
    ))]
pub async fn my_jams(
    State(jams): State<JamService>,
    User(user): User,
) -> Result<Json<MyJams>, ApiError> {
    jams.mine(user.user_id()).await.map(Json).map_err(map)
}

/// The server's clock.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct JamClock {
    /// Milliseconds since the epoch, by the server's clock.
    pub now_ms: i64,
}

/// The server's clock, for a device lining up with a Jam's timeline.
#[utoipa::path(get, tag = "jams", path = "/api/v3/jams/clock",
    responses(
        (status = 200, description = "The server's clock", body = JamClock),
        (status = 401, description = "Not authenticated"),
    ))]
pub async fn jam_clock(State(jams): State<JamService>, User(_user): User) -> Json<JamClock> {
    Json(JamClock {
        now_ms: jams.now_ms(),
    })
}

/// A Jam you're in or invited to.
#[utoipa::path(get, tag = "jams", path = "/api/v3/jams/{jam_id}",
    params(("jam_id" = String, Path, description = "The Jam")),
    responses(
        (status = 200, description = "The Jam", body = JamView),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "No such Jam has you in it"),
    ))]
pub async fn get_jam(
    State(jams): State<JamService>,
    User(user): User,
    Path(jam_id): Path<String>,
) -> Result<Json<JamView>, ApiError> {
    jams.get(user.user_id(), &jam_id)
        .await
        .map(Json)
        .map_err(map)
}

/// Invite people to your Jam (host).
#[utoipa::path(post, tag = "jams", path = "/api/v3/jams/{jam_id}/invites",
    params(("jam_id" = String, Path, description = "The Jam")),
    request_body = InvitePeople,
    responses(
        (status = 200, description = "The Jam", body = JamView),
        (status = 400, description = "An unknown account, yourself, or too many people"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Only the host invites"),
        (status = 404, description = "No such Jam has you in it"),
    ))]
pub async fn invite_people(
    State(jams): State<JamService>,
    User(user): User,
    Path(jam_id): Path<String>,
    ValidJson(body): ValidJson<InvitePeople>,
) -> Result<Json<JamView>, ApiError> {
    jams.invite(user.user_id(), &jam_id, body.user_ids)
        .await
        .map(Json)
        .map_err(map)
}

/// Join a Jam you're invited to.
#[utoipa::path(post, tag = "jams", path = "/api/v3/jams/{jam_id}/join",
    params(("jam_id" = String, Path, description = "The Jam")),
    responses(
        (status = 200, description = "The Jam", body = JamView),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "No such Jam invites you"),
        (status = 409, description = "You're already in a Jam"),
    ))]
pub async fn join_jam(
    State(jams): State<JamService>,
    User(user): User,
    Path(jam_id): Path<String>,
) -> Result<Json<JamView>, ApiError> {
    jams.join(user.user_id(), &jam_id)
        .await
        .map(Json)
        .map_err(map)
}

/// Leave a Jam, or turn its invite down.
#[utoipa::path(post, tag = "jams", path = "/api/v3/jams/{jam_id}/leave",
    params(("jam_id" = String, Path, description = "The Jam")),
    responses(
        (status = 204, description = "Left"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "No such Jam has you in it"),
        (status = 409, description = "The host ends the Jam instead"),
    ))]
pub async fn leave_jam(
    State(jams): State<JamService>,
    User(user): User,
    Path(jam_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    jams.leave(user.user_id(), &jam_id)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(map)
}

/// Take someone out of your Jam, or withdraw their invite (host).
#[utoipa::path(delete, tag = "jams", path = "/api/v3/jams/{jam_id}/members/{user_id}",
    params(("jam_id" = String, Path, description = "The Jam"),
        ("user_id" = String, Path, description = "The person")),
    responses(
        (status = 200, description = "The Jam", body = JamView),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Only the host takes people out"),
        (status = 404, description = "No such Jam, or that person isn't in it"),
    ))]
pub async fn remove_member(
    State(jams): State<JamService>,
    User(user): User,
    Path((jam_id, member)): Path<(String, String)>,
) -> Result<Json<JamView>, ApiError> {
    jams.remove_member(user.user_id(), &jam_id, &member)
        .await
        .map(Json)
        .map_err(map)
}

/// End your Jam (host).
#[utoipa::path(post, tag = "jams", path = "/api/v3/jams/{jam_id}/end",
    params(("jam_id" = String, Path, description = "The Jam")),
    responses(
        (status = 204, description = "Ended"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Only the host ends it"),
        (status = 404, description = "No such Jam has you in it"),
    ))]
pub async fn end_jam(
    State(jams): State<JamService>,
    User(user): User,
    Path(jam_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    jams.end(user.user_id(), &jam_id)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(map)
}

/// Add songs to a Jam you're in.
#[utoipa::path(post, tag = "jams", path = "/api/v3/jams/{jam_id}/songs",
    params(("jam_id" = String, Path, description = "The Jam")),
    request_body = AddSongs,
    responses(
        (status = 200, description = "The Jam", body = JamView),
        (status = 400, description = "No songs, a song not in the library, or too many"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "No such Jam has you in it"),
    ))]
pub async fn add_songs(
    State(jams): State<JamService>,
    User(user): User,
    Path(jam_id): Path<String>,
    ValidJson(body): ValidJson<AddSongs>,
) -> Result<Json<JamView>, ApiError> {
    jams.add(user.user_id(), &jam_id, body.track_ids, body.next)
        .await
        .map(Json)
        .map_err(map)
}

/// Take a song out: the host any, a member their own.
#[utoipa::path(delete, tag = "jams", path = "/api/v3/jams/{jam_id}/songs/{item_id}",
    params(("jam_id" = String, Path, description = "The Jam"),
        ("item_id" = i64, Path, description = "The song's place in the Jam")),
    responses(
        (status = 200, description = "The Jam", body = JamView),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Someone else's song"),
        (status = 404, description = "No such Jam has you in it, or no such song"),
    ))]
pub async fn remove_song(
    State(jams): State<JamService>,
    User(user): User,
    Path((jam_id, item_id)): Path<(String, i64)>,
) -> Result<Json<JamView>, ApiError> {
    jams.remove_song(user.user_id(), &jam_id, item_id)
        .await
        .map(Json)
        .map_err(map)
}

/// Move a song (the host, or members while they control the Jam).
#[utoipa::path(post, tag = "jams", path = "/api/v3/jams/{jam_id}/songs/{item_id}/move",
    params(("jam_id" = String, Path, description = "The Jam"),
        ("item_id" = i64, Path, description = "The song's place in the Jam")),
    request_body = MoveSong,
    responses(
        (status = 200, description = "The Jam", body = JamView),
        (status = 400, description = "A song can't follow itself"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Only the host moves songs while members don't control the Jam"),
        (status = 404, description = "No such Jam has you in it, or no such song"),
    ))]
pub async fn move_song(
    State(jams): State<JamService>,
    User(user): User,
    Path((jam_id, item_id)): Path<(String, i64)>,
    ValidJson(body): ValidJson<MoveSong>,
) -> Result<Json<JamView>, ApiError> {
    jams.move_song(user.user_id(), &jam_id, item_id, body.after_item_id)
        .await
        .map(Json)
        .map_err(map)
}

/// Let a suggested song into the queue (host).
#[utoipa::path(post, tag = "jams", path = "/api/v3/jams/{jam_id}/songs/{item_id}/approve",
    params(("jam_id" = String, Path, description = "The Jam"),
        ("item_id" = i64, Path, description = "The song's place in the Jam")),
    responses(
        (status = 200, description = "The Jam", body = JamView),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Only the host approves"),
        (status = 404, description = "No such Jam has you in it, or no song waits there"),
    ))]
pub async fn approve_song(
    State(jams): State<JamService>,
    User(user): User,
    Path((jam_id, item_id)): Path<(String, i64)>,
) -> Result<Json<JamView>, ApiError> {
    jams.approve(user.user_id(), &jam_id, item_id)
        .await
        .map(Json)
        .map_err(map)
}

/// Say which song plays now (the host's device).
#[utoipa::path(put, tag = "jams", path = "/api/v3/jams/{jam_id}/playing",
    params(("jam_id" = String, Path, description = "The Jam")),
    request_body = SetPlaying,
    responses(
        (status = 200, description = "The Jam", body = JamView),
        (status = 400, description = "That song is not queued in this Jam"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Only the host's device says what plays"),
        (status = 404, description = "No such Jam has you in it"),
    ))]
pub async fn set_playing(
    State(jams): State<JamService>,
    User(user): User,
    Path(jam_id): Path<String>,
    ValidJson(body): ValidJson<SetPlaying>,
) -> Result<Json<JamView>, ApiError> {
    jams.set_playing(user.user_id(), &jam_id, body.item_id)
        .await
        .map(Json)
        .map_err(map)
}

/// Ask the device playing the Jam to skip or seek (the host, or members
/// while they control the Jam). The host's devices hear `jam_control`.
#[utoipa::path(post, tag = "jams", path = "/api/v3/jams/{jam_id}/control",
    params(("jam_id" = String, Path, description = "The Jam")),
    request_body = ControlJam,
    responses(
        (status = 204, description = "Asked"),
        (status = 400, description = "A seek with no place"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Members don't control this Jam"),
        (status = 404, description = "No such Jam has you in it"),
    ))]
pub async fn control_jam(
    State(jams): State<JamService>,
    User(user): User,
    Path(jam_id): Path<String>,
    ValidJson(body): ValidJson<ControlJam>,
) -> Result<StatusCode, ApiError> {
    jams.control(user.user_id(), &jam_id, body.action, body.position_ms)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(map)
}

/// Rename the Jam, set whether songs wait for your OK and whether members
/// skip and move songs (host).
#[utoipa::path(put, tag = "jams", path = "/api/v3/jams/{jam_id}/settings",
    params(("jam_id" = String, Path, description = "The Jam")),
    request_body = JamSettings,
    responses(
        (status = 200, description = "The Jam", body = JamView),
        (status = 400, description = "A bad name"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Only the host changes settings"),
        (status = 404, description = "No such Jam has you in it"),
    ))]
pub async fn jam_settings(
    State(jams): State<JamService>,
    User(user): User,
    Path(jam_id): Path<String>,
    ValidJson(body): ValidJson<JamSettings>,
) -> Result<Json<JamView>, ApiError> {
    jams.settings(
        user.user_id(),
        &jam_id,
        &body.name,
        body.approval,
        body.members_control,
    )
    .await
    .map(Json)
    .map_err(map)
}

/// Empty what is next: every song after the one playing (host).
#[utoipa::path(post, tag = "jams", path = "/api/v3/jams/{jam_id}/clear",
    params(("jam_id" = String, Path, description = "The Jam")),
    responses(
        (status = 200, description = "The Jam", body = JamView),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Only the host clears it"),
        (status = 404, description = "No such Jam has you in it"),
    ))]
pub async fn clear_jam(
    State(jams): State<JamService>,
    User(user): User,
    Path(jam_id): Path<String>,
) -> Result<Json<JamView>, ApiError> {
    jams.clear(user.user_id(), &jam_id)
        .await
        .map(Json)
        .map_err(map)
}

/// A Jam failure as an answer.
fn map(error: JamError) -> ApiError {
    match error {
        JamError::NotFound => ApiError::not_found(),
        JamError::NotAllowed(message) => ApiError::forbidden(message),
        JamError::Conflict(message) => ApiError::conflict(message),
        JamError::Invalid(message) => ApiError::invalid_input(message),
        JamError::Db(error @ (DbError::Busy { .. } | DbError::LaneClosed)) => {
            ApiError::unavailable(Unavailable::ServerBusy, error)
        }
        JamError::Db(error) => ApiError::internal(error),
    }
}
