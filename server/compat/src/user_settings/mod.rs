//! One person's choices for their music apps (`/me/connect-apps`), kept in
//! `compat_user_settings` and read on each list.

pub mod sql;

use axum::{Json, extract::State};
use droppedneedle_auth::User;
use droppedneedle_kernel::db::{Db, DbError, Lane};
use droppedneedle_kernel::error::{ApiError, Unavailable};
use droppedneedle_kernel::extract::ValidJson;
use droppedneedle_kernel::mount::{Routes, routes};
use rusqlite::{OptionalExtension as _, params};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// The caller's choices for their music apps.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
pub struct MyConnectApps {
    /// Apps list other people's public playlists as well as the caller's.
    pub include_public_playlists: bool,
    /// Apps list your saved smart playlists, read-only.
    pub include_smart_playlists: bool,
}

impl Default for MyConnectApps {
    fn default() -> Self {
        Self {
            include_public_playlists: false,
            include_smart_playlists: true,
        }
    }
}

/// The store behind the switch.
#[derive(Debug, Clone)]
pub struct UserSettings {
    db: Db,
}

impl UserSettings {
    /// The store over one database.
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// The user's choices for their apps; a missing row means public off,
    /// smart on.
    pub async fn choices(&self, user_id: &str) -> Result<MyConnectApps, DbError> {
        let user_id = user_id.to_owned();
        self.db
            .read("compat.user_settings.read", move |conn| {
                let stored = conn
                    .query_row(sql::CHOICES.text(), [&user_id], sql::Choices::read)
                    .optional()?;
                Ok::<_, DbError>(
                    stored
                        .map(|row| MyConnectApps {
                            include_public_playlists: row.include_public_playlists,
                            include_smart_playlists: row.include_smart_playlists,
                        })
                        .unwrap_or_default(),
                )
            })
            .await
    }

    /// Save both choices.
    pub async fn set_choices(&self, user_id: &str, choices: MyConnectApps) -> Result<(), DbError> {
        let user_id = user_id.to_owned();
        self.db
            .write(Lane::Foreground, "compat.user_settings.write", move |tx| {
                tx.execute(
                    sql::SET_CHOICES.text(),
                    params![
                        user_id,
                        choices.include_public_playlists,
                        choices.include_smart_playlists
                    ],
                )?;
                Ok::<_, DbError>(())
            })
            .await
    }
}

fn api_error(error: DbError) -> ApiError {
    match error {
        DbError::Busy { .. } => ApiError::unavailable(
            Unavailable::ServerBusy,
            format!("database busy during connect apps choice: {error}"),
        ),
        other => ApiError::internal(format!("connect apps choice failed: {other}")),
    }
}

/// Read your own Connect Apps choices.
#[utoipa::path(
    get,
    tag = "users",
    path = "/api/v3/me/connect-apps",
    responses((status = 200, description = "Own Connect Apps choices", body = MyConnectApps))
)]
pub async fn get_my_connect_apps(
    State(store): State<UserSettings>,
    User(caller): User,
) -> Result<Json<MyConnectApps>, ApiError> {
    let choices = store.choices(caller.user_id()).await.map_err(api_error)?;
    Ok(Json(choices))
}

/// Save your own Connect Apps choices.
#[utoipa::path(
    put,
    tag = "users",
    path = "/api/v3/me/connect-apps",
    request_body = MyConnectApps,
    responses((status = 200, description = "Saved choices", body = MyConnectApps))
)]
pub async fn put_my_connect_apps(
    State(store): State<UserSettings>,
    User(caller): User,
    ValidJson(body): ValidJson<MyConnectApps>,
) -> Result<Json<MyConnectApps>, ApiError> {
    store
        .set_choices(caller.user_id(), body)
        .await
        .map_err(api_error)?;
    Ok(Json(body))
}

/// The caller's own Connect Apps choices, for any signed-in user.
pub fn routes() -> Routes<UserSettings> {
    Routes::new().user(routes!(get_my_connect_apps, put_my_connect_apps))
}
