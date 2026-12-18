//! A person's notice settings on their profile, and its test send.

use std::sync::Arc;

use axum::{Json, extract::State};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::Target;
use super::jobs::{Courier, Sent};
use super::store::{NotificationStore, SaveError, Targets};
use droppedneedle_auth::User;
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::error::{ApiError, Unavailable};
use droppedneedle_kernel::extract::ValidJson;
use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::mask::SECRET_MASK;
use droppedneedle_kernel::runtime_config::secret_sections::NotificationSettings;
use droppedneedle_providers::RequestPriority;
use droppedneedle_providers::discord::Webhook;
use droppedneedle_providers::ntfy::Topic;

/// What the notice routes read.
#[derive(Clone)]
pub struct NotificationRoutes {
    store: NotificationStore,
    courier: Arc<Courier>,
    settings: Live<NotificationSettings>,
}

impl NotificationRoutes {
    /// The routes over `store`, sending tests through `courier`, showing
    /// the admin's switch and server from `settings`.
    pub fn new(
        store: NotificationStore,
        courier: Arc<Courier>,
        settings: Live<NotificationSettings>,
    ) -> Self {
        Self {
            store,
            courier,
            settings,
        }
    }
}

/// The notice routes, all for the signed-in person's own settings.
pub fn routes() -> Routes<NotificationRoutes> {
    Routes::new()
        .user(routes!(get_my_notifications, put_my_notifications))
        .user(routes!(test_my_notifications))
}

/// A person's notice settings, as their profile shows them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NotificationTargetsView {
    /// Whether the admin switched notices on.
    pub available: bool,
    /// The ntfy server topics live on, to subscribe to in the ntfy app.
    pub ntfy_server: String,
    /// Their ntfy topic; empty when unset.
    pub ntfy_topic: String,
    /// Their Discord webhook: the mask when one is set, else empty.
    pub discord_webhook: String,
    /// Tell them when a request reaches the library.
    pub on_request_ready: bool,
    /// Tell them when a request fails.
    pub on_request_failed: bool,
}

/// A person's notice settings to save.
// No `Debug`: the webhook address carries its token.
#[derive(Clone, Deserialize, ToSchema)]
pub struct NotificationTargetsUpdate {
    /// Their ntfy topic: 1 to 64 letters, digits, `-` or `_`; empty
    /// removes it.
    pub ntfy_topic: String,
    /// Their Discord webhook address; the mask keeps the stored one, empty
    /// removes it.
    pub discord_webhook: String,
    /// Tell them when a request reaches the library.
    pub on_request_ready: bool,
    /// Tell them when a request fails.
    pub on_request_failed: bool,
}

/// What a test send did at one target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TestSendResult {
    /// The service took it.
    Sent,
    /// No such target is set.
    NotSet,
    /// The service refused the topic's token or the webhook.
    Refused,
    /// The service did not answer, failed, or asked to wait.
    Unavailable,
}

/// What a test send did at each target.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct TestSendResponse {
    /// At the ntfy topic.
    pub ntfy: TestSendResult,
    /// At the Discord webhook.
    pub discord: TestSendResult,
}

/// Read the caller's notice settings.
#[utoipa::path(
    get,
    tag = "notifications",
    path = "/api/v3/me/notifications",
    responses(
        (status = 200, description = "Notice settings", body = NotificationTargetsView),
        (status = 401, description = "Not authenticated"),
        (status = 503, description = "The server is busy; try again"),
    )
)]
pub async fn get_my_notifications(
    State(deps): State<NotificationRoutes>,
    User(user): User,
) -> Result<Json<NotificationTargetsView>, ApiError> {
    let targets = deps.store.get(user.user_id()).await.map_err(store_error)?;
    Ok(Json(view(&deps, &targets)))
}

/// Save the caller's notice settings. A masked webhook keeps the stored
/// one.
#[utoipa::path(
    put,
    tag = "notifications",
    path = "/api/v3/me/notifications",
    request_body = NotificationTargetsUpdate,
    responses(
        (status = 200, description = "Saved notice settings", body = NotificationTargetsView),
        (status = 400, description = "The topic or the webhook address does not read"),
        (status = 401, description = "Not authenticated"),
        (status = 503, description = "The server is busy; try again"),
    )
)]
pub async fn put_my_notifications(
    State(deps): State<NotificationRoutes>,
    User(user): User,
    ValidJson(body): ValidJson<NotificationTargetsUpdate>,
) -> Result<Json<NotificationTargetsView>, ApiError> {
    let topic = body.ntfy_topic.trim();
    let ntfy_topic = if topic.is_empty() {
        None
    } else {
        Some(Topic::parse(topic).ok_or_else(|| {
            ApiError::invalid_input("A topic is 1 to 64 letters, digits, dashes or underscores.")
        })?)
    };
    let address = body.discord_webhook.trim();
    let discord = match address {
        "" => None,
        SECRET_MASK => {
            let stored = deps.store.get(user.user_id()).await;
            stored.map_err(store_error)?.discord
        }
        address => Some(Webhook::parse(address).ok_or_else(|| {
            ApiError::invalid_input(
                "That is not a Discord webhook address: copy it from the channel's \
                 Integrations, Webhooks.",
            )
        })?),
    };
    let targets = Targets {
        ntfy_topic,
        discord,
        on_request_ready: body.on_request_ready,
        on_request_failed: body.on_request_failed,
    };
    deps.store
        .save(user.user_id(), &targets)
        .await
        .map_err(|error| match error {
            SaveError::Db(error) => store_error(error),
            SaveError::Seal(error) => ApiError::internal(error),
        })?;
    Ok(Json(view(&deps, &targets)))
}

/// Send a test notice to each of the caller's targets now, even with the
/// notices themselves switched off.
#[utoipa::path(
    post,
    tag = "notifications",
    path = "/api/v3/me/notifications/test",
    responses(
        (status = 200, description = "What each target did", body = TestSendResponse),
        (status = 401, description = "Not authenticated"),
        (status = 409, description = "The admin has notices switched off"),
        (status = 503, description = "The server is busy; try again"),
    )
)]
pub async fn test_my_notifications(
    State(deps): State<NotificationRoutes>,
    User(user): User,
) -> Result<Json<TestSendResponse>, ApiError> {
    Ok(Json(TestSendResponse {
        ntfy: test_send(&deps, user.user_id(), Target::Ntfy).await?,
        discord: test_send(&deps, user.user_id(), Target::Discord).await?,
    }))
}

/// Send the test notice to one of `user_id`'s targets.
async fn test_send(
    deps: &NotificationRoutes,
    user_id: &str,
    target: Target,
) -> Result<TestSendResult, ApiError> {
    let sent = deps
        .courier
        .send(
            target,
            user_id,
            None,
            "Test notice",
            "Notices from DroppedNeedle will arrive here.",
            RequestPriority::UserInitiated,
        )
        .await;
    Ok(match sent {
        Sent::Sent => TestSendResult::Sent,
        Sent::Skipped(super::jobs::NOTICES_OFF) => {
            return Err(ApiError::conflict("Notices are switched off in Settings."));
        }
        Sent::Skipped(_) => TestSendResult::NotSet,
        Sent::Refused(_) => TestSendResult::Refused,
        Sent::Later(..) => TestSendResult::Unavailable,
        Sent::Busy => {
            return Err(ApiError::unavailable(
                Unavailable::ServerBusy,
                "notice targets read was busy",
            ));
        }
    })
}

/// `targets` as the profile shows them, beside the admin's switch and
/// server. A section that cannot be read shows notices as off.
fn view(deps: &NotificationRoutes, targets: &Targets) -> NotificationTargetsView {
    let settings = deps.settings.get().ok();
    NotificationTargetsView {
        available: settings.as_ref().is_some_and(|settings| settings.enabled),
        ntfy_server: settings
            .map(|settings| settings.ntfy_server.clone())
            .unwrap_or_default(),
        ntfy_topic: targets
            .ntfy_topic
            .as_ref()
            .map(|topic| topic.as_str().to_owned())
            .unwrap_or_default(),
        discord_webhook: if targets.discord.is_some() {
            SECRET_MASK.to_owned()
        } else {
            String::new()
        },
        on_request_ready: targets.on_request_ready,
        on_request_failed: targets.on_request_failed,
    }
}

/// A database failure as an answer: busy asks the caller to try again,
/// anything else is the fixed internal error.
fn store_error(error: DbError) -> ApiError {
    match error {
        DbError::Busy { .. } | DbError::LaneClosed => {
            ApiError::unavailable(Unavailable::ServerBusy, error)
        }
        other => ApiError::internal(other),
    }
}
