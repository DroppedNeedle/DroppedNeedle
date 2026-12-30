//! SQLite persistence for notification targets, serialized `AtomicU32`
//! active-events gate, and atomic mask-means-keep updates.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::time::Millis;
use droppedneedle_kernel::db::{Db, DbError, Lane};
use droppedneedle_kernel::ids::IdGenerator;
use droppedneedle_kernel::jobs::queue::{JobError, JobQueue};
use droppedneedle_kernel::runtime_config::secret_sections::NotificationSettings;
use droppedneedle_kernel::runtime_config::{
    Crypto, KeepMode, Live, ORIGIN_CHANGED_REASON, SECRET_MASK, TargetOrigin,
};
use rusqlite::{OptionalExtension, Transaction, params};

use super::format::{DiscordWebhook, validate_ntfy_topic, validate_webhook_url};
pub use super::outbox::{AppNotificationSink, NOTIFY_DELIVER_KIND, NotifyJobPayload};
use super::sql;
use super::{
    ADMIN_EVENTS_MASK, AdminEventsView, AdminTargetInput, AdminTargetView, DeliveryErrorCode,
    MAX_ADMIN_TARGETS, NotificationError, NotificationKind, NotificationScope,
    PutUserTargetRequest, USER_DEFAULT_EVENTS_MASK, USER_EVENTS_MASK, UserEventsView,
    UserNotificationsView, UserTargetKind, UserTargetView,
};

/// Persistent notification store shared by HTTP routes, the transactional
/// [`AppNotificationSink`], and the `notify.deliver` job runner.
#[derive(Clone)]
pub struct NotificationStore {
    pub(super) db: Db,
    pub(super) clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
    crypto: Arc<Crypto>,
    pub(super) jobs: JobQueue,
    settings: Live<NotificationSettings>,
    pub(super) active_mask: Arc<AtomicU32>,
    mask_lock: Arc<tokio::sync::Mutex<()>>,
}

impl NotificationStore {
    pub fn new(
        db: Db,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGenerator>,
        crypto: Arc<Crypto>,
        jobs: JobQueue,
        settings: Live<NotificationSettings>,
    ) -> Self {
        Self {
            db,
            clock,
            ids,
            crypto,
            jobs,
            settings,
            active_mask: Arc::new(AtomicU32::new(u32::MAX)),
            mask_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    /// Currently active `ntfy_server` and whether a non-empty `ntfy_token` is
    /// stored, from the live settings snapshot, or `None` when unreadable (fail closed).
    pub fn current_ntfy_origin_state(&self) -> Option<(String, bool)> {
        self.settings
            .read()
            .map(|s| (s.ntfy_server.clone(), !s.ntfy_token.expose().is_empty()))
    }

    /// Build the transactional [`NotificationSink`] handle sharing this store's
    /// `AtomicU32` active-events mask and `JobQueue`.
    pub fn sink(&self) -> Arc<AppNotificationSink> {
        Arc::new(AppNotificationSink {
            clock: self.clock.clone(),
            jobs: self.jobs.clone(),
            active_mask: self.active_mask.clone(),
        })
    }

    /// Recompute the in-memory `AtomicU32` bitmask of active subscribed events
    /// under an async lock so concurrent settings and target saves never lose
    /// updates. Stores `u32::MAX` (fail-open for the optimization gate) if the
    /// DB is busy.
    pub async fn refresh_mask(&self) {
        let _guard = self.mask_lock.lock().await;
        let enabled = match self.settings.read() {
            Some(s) => s.enabled,
            None => {
                self.active_mask.store(u32::MAX, Ordering::Release);
                return;
            }
        };
        if !enabled {
            self.active_mask.store(0, Ordering::Release);
            return;
        }
        let computed: Result<u32, DbError> = self
            .db
            .read("notifications.refresh_mask", |conn| {
                let mut stmt = conn.prepare_cached(sql::ENABLED_MASKS.text())?;
                let rows = stmt.query_map([], |row| row.get::<_, i64>(0))?;
                let mut mask = 0_u32;
                for row in rows {
                    mask |= u32::try_from(row?).unwrap_or(0);
                }
                Ok(mask)
            })
            .await;
        match computed {
            Ok(mask) => self.active_mask.store(mask, Ordering::Release),
            Err(_) => self.active_mask.store(u32::MAX, Ordering::Release),
        }
    }

    /// Read the user's notification view for `GET /api/v3/me/notifications`.
    pub async fn get_user_view(
        &self,
        user_id: &str,
    ) -> Result<UserNotificationsView, NotificationError> {
        let settings = self
            .settings
            .get()
            .map_err(|e| NotificationError::SettingsUnreadable(e.to_string()))?;
        let uid = user_id.to_owned();
        let rows = self
            .db
            .read("notifications.user.list", move |conn| {
                let mut stmt = conn.prepare_cached(sql::LIST_USER_TARGETS.text())?;
                let found = stmt
                    .query_map([&uid], sql::TargetRow::read)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(found)
            })
            .await
            .map_err(map_db_err)?;

        let ntfy_row = rows.iter().find(|r| r.kind == NotificationKind::Ntfy);
        let discord_row = rows.iter().find(|r| r.kind == NotificationKind::Discord);
        let events_mask = ntfy_row
            .or(discord_row)
            .map(|r| u32::try_from(r.events_mask).unwrap_or(USER_DEFAULT_EVENTS_MASK))
            .unwrap_or(USER_DEFAULT_EVENTS_MASK);

        let ntfy = build_user_target_view(UserTargetKind::Ntfy, ntfy_row, &self.crypto);
        let discord = build_user_target_view(UserTargetKind::Discord, discord_row, &self.crypto);
        let has_targets = ntfy.configured || discord.configured;
        let ntfy_host = ntfy_display_host(&settings.ntfy_server);

        Ok(UserNotificationsView {
            available: settings.enabled,
            ntfy_server_configured: !settings.ntfy_server.trim().is_empty(),
            ntfy_server_host: ntfy_host,
            ntfy,
            discord,
            events: UserEventsView::from_mask(events_mask),
            has_targets,
        })
    }

    /// Save or clear a user's `ntfy` or `discord` destination (atomic mask-means-keep).
    pub async fn put_user_target(
        &self,
        user_id: &str,
        kind: UserTargetKind,
        body: PutUserTargetRequest,
    ) -> Result<(UserNotificationsView, Option<String>), NotificationError> {
        let now_ms = self.clock.now_ms();
        let uid = user_id.to_owned();
        let db_kind: NotificationKind = kind.into();

        // Parse & validate outside the writer lane before opening SQLite tx.
        enum TargetChange {
            Clear,
            KeepSecret,
            SetNtfy { topic: String },
            SetDiscord { sealed: String, display: String },
        }

        let change = match kind {
            UserTargetKind::Ntfy => {
                let raw = body.ntfy_topic.unwrap_or_default();
                if raw.trim().is_empty() {
                    TargetChange::Clear
                } else {
                    let settings = self
                        .settings
                        .get()
                        .map_err(|e| NotificationError::SettingsUnreadable(e.to_string()))?;
                    if settings.ntfy_server.trim().is_empty() {
                        return Err(NotificationError::InvalidField {
                            field: "ntfy_topic",
                            reason: "An admin must configure an ntfy server in Settings first."
                                .to_owned(),
                        });
                    }
                    let topic = validate_ntfy_topic(&raw).map_err(|reason| {
                        NotificationError::InvalidField {
                            field: "ntfy_topic",
                            reason: reason.to_owned(),
                        }
                    })?;
                    TargetChange::SetNtfy { topic }
                }
            }
            UserTargetKind::Discord => {
                let raw = body.discord_webhook.unwrap_or_default();
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    TargetChange::Clear
                } else if trimmed == SECRET_MASK {
                    TargetChange::KeepSecret
                } else {
                    let parsed = DiscordWebhook::parse(trimmed).map_err(|reason| {
                        NotificationError::InvalidField {
                            field: "discord_webhook",
                            reason: reason.to_owned(),
                        }
                    })?;
                    let sealed = self
                        .crypto
                        .encrypt(&parsed.to_stored())
                        .map_err(|e| NotificationError::Internal(e.to_string()))?;
                    TargetChange::SetDiscord {
                        sealed,
                        display: parsed.display_hint(),
                    }
                }
            }
        };

        let new_id = self.ids.new_id();
        let jobs = self.jobs.clone();
        let affected_id = self
            .db
            .write(
                Lane::Foreground,
                "notifications.user.put_target",
                move |tx| {
                    let existing = tx
                        .prepare_cached(sql::GET_USER_TARGET_KIND.text())?
                        .query_row(params![&uid, db_kind], sql::TargetRow::read)
                        .optional()?;
                    let affected_id = match change {
                        TargetChange::Clear => {
                            if let Some(row) = existing {
                                jobs.cancel(tx, NOTIFY_DELIVER_KIND, &row.id)?;
                                tx.prepare_cached(sql::DELETE_TARGET.text())?
                                    .execute([&row.id])?;
                                Some(row.id)
                            } else {
                                None
                            }
                        }
                        TargetChange::KeepSecret => {
                            let Some(row) = existing else {
                                return Err(NotificationError::InvalidField {
                                    field: "discord_webhook",
                                    reason: "Enter a Discord webhook URL.".to_owned(),
                                });
                            };
                            // Stored ciphertext is preserved untouched inside this transaction.
                            Some(row.id)
                        }
                        TargetChange::SetNtfy { topic } => {
                            if let Some(row) = existing {
                                tx.prepare_cached(sql::UPDATE_USER_TARGET.text())?
                                    .execute(params![&row.id, &topic, "", "", now_ms])?;
                                Some(row.id)
                            } else {
                                let mask = sibling_user_events_mask(tx, &uid)?;
                                tx.prepare_cached(sql::INSERT_TARGET.text())?
                                    .execute(params![
                                        &new_id,
                                        NotificationScope::User,
                                        &uid,
                                        "",
                                        NotificationKind::Ntfy,
                                        &topic,
                                        "",
                                        "",
                                        "",
                                        false,
                                        i64::from(mask),
                                        true,
                                        now_ms,
                                        now_ms
                                    ])?;
                                Some(new_id)
                            }
                        }
                        TargetChange::SetDiscord { sealed, display } => {
                            if let Some(row) = existing {
                                tx.prepare_cached(sql::UPDATE_USER_TARGET.text())?
                                    .execute(params![&row.id, "", &sealed, &display, now_ms])?;
                                Some(row.id)
                            } else {
                                let mask = sibling_user_events_mask(tx, &uid)?;
                                tx.prepare_cached(sql::INSERT_TARGET.text())?
                                    .execute(params![
                                        &new_id,
                                        NotificationScope::User,
                                        &uid,
                                        "",
                                        NotificationKind::Discord,
                                        "",
                                        &sealed,
                                        &display,
                                        "",
                                        false,
                                        i64::from(mask),
                                        true,
                                        now_ms,
                                        now_ms
                                    ])?;
                                Some(new_id)
                            }
                        }
                    };
                    Ok::<_, NotificationError>(affected_id)
                },
            )
            .await
            .map_err(|e| match e {
                NotificationError::InvalidField { field, reason } => {
                    NotificationError::InvalidField { field, reason }
                }
                other => other,
            })?;

        self.refresh_mask().await;
        let view = self.get_user_view(user_id).await?;
        Ok((view, affected_id))
    }

    /// Update all of a user's targets to share one 5-bit event mask.
    pub async fn patch_user_events(
        &self,
        user_id: &str,
        events: UserEventsView,
    ) -> Result<UserNotificationsView, NotificationError> {
        let mask = events.to_mask() & USER_EVENTS_MASK;
        let now_ms = self.clock.now_ms();
        let uid = user_id.to_owned();
        let updated = self
            .db
            .write(
                Lane::Foreground,
                "notifications.user.patch_events",
                move |tx| {
                    let changed = tx
                        .prepare_cached(sql::UPDATE_USER_EVENTS.text())?
                        .execute(params![&uid, i64::from(mask), now_ms])?;
                    Ok::<_, DbError>(changed)
                },
            )
            .await
            .map_err(map_db_err)?;
        if updated == 0 {
            return Err(NotificationError::NoTargetsConfigured);
        }
        self.refresh_mask().await;
        self.get_user_view(user_id).await
    }

    /// Re-enable a paused user target (e.g., after `server_changed` or `auto_disabled`).
    pub async fn re_enable_user_target(
        &self,
        user_id: &str,
        kind: UserTargetKind,
    ) -> Result<(UserNotificationsView, String), NotificationError> {
        if kind == UserTargetKind::Ntfy {
            let settings = self
                .settings
                .get()
                .map_err(|e| NotificationError::SettingsUnreadable(e.to_string()))?;
            if settings.ntfy_server.trim().is_empty() {
                return Err(NotificationError::Conflict(
                    "An admin must configure an ntfy server in Settings first.".to_owned(),
                ));
            }
        }
        let now_ms = self.clock.now_ms();
        let uid = user_id.to_owned();
        let db_kind: NotificationKind = kind.into();
        let target_id = self
            .db
            .write(Lane::Foreground, "notifications.user.reenable", move |tx| {
                let Some(row) = tx
                    .prepare_cached(sql::GET_USER_TARGET_KIND.text())?
                    .query_row(params![&uid, db_kind], sql::TargetRow::read)
                    .optional()?
                else {
                    return Ok::<_, DbError>(None);
                };
                tx.prepare_cached(sql::REENABLE_USER_TARGET.text())?
                    .execute(params![&uid, db_kind, now_ms])?;
                Ok::<_, DbError>(Some(row.id))
            })
            .await
            .map_err(map_db_err)?;
        let Some(target_id) = target_id else {
            return Err(NotificationError::NotFound);
        };
        self.refresh_mask().await;
        let view = self.get_user_view(user_id).await?;
        Ok((view, target_id))
    }

    /// Load a user's stored target rows (for concurrent live test sends).
    pub(crate) async fn load_user_targets(
        &self,
        user_id: &str,
    ) -> Result<Vec<sql::TargetRow>, NotificationError> {
        let uid = user_id.to_owned();
        self.db
            .read("notifications.user.load_targets", move |conn| {
                let mut stmt = conn.prepare_cached(sql::LIST_USER_TARGETS.text())?;
                let rows = stmt
                    .query_map([&uid], sql::TargetRow::read)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
            .map_err(map_db_err)
    }

    /// List all admin targets (`GET /api/v3/admin/notifications`).
    pub async fn list_admin_targets(&self) -> Result<Vec<AdminTargetView>, NotificationError> {
        let rows = self
            .db
            .read("notifications.admin.list", |conn| {
                let mut stmt = conn.prepare_cached(sql::LIST_ADMIN_TARGETS.text())?;
                let found = stmt
                    .query_map([], sql::TargetRow::read)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(found)
            })
            .await
            .map_err(map_db_err)?;
        Ok(rows
            .iter()
            .map(|row| build_admin_target_view(row, &self.crypto))
            .collect())
    }

    /// Create one named admin target (up to [`MAX_ADMIN_TARGETS`]).
    pub async fn create_admin_target(
        &self,
        input: AdminTargetInput,
    ) -> Result<AdminTargetView, NotificationError> {
        let prepared = self.prepare_admin_input(&input, false)?;
        let id = self.ids.new_id();
        let now_ms = self.clock.now_ms();
        let row = self
            .db
            .write(Lane::Foreground, "notifications.admin.create", move |tx| {
                let count: i64 = tx
                    .prepare_cached(sql::COUNT_ADMIN_TARGETS.text())?
                    .query_row([], |r| r.get(0))?;
                if count >= i64::from(MAX_ADMIN_TARGETS) {
                    return Err(NotificationError::LimitReached {
                        max: MAX_ADMIN_TARGETS,
                    });
                }
                let url_sealed = prepared.url_sealed.unwrap_or_default();
                let url_display = prepared.url_display.unwrap_or_default();
                let secret_sealed = prepared.secret_sealed.unwrap_or_default();
                tx.prepare_cached(sql::INSERT_TARGET.text())?
                    .execute(params![
                        &id,
                        NotificationScope::Admin,
                        Option::<String>::None,
                        &prepared.name,
                        prepared.kind,
                        &prepared.ntfy_topic,
                        &url_sealed,
                        &url_display,
                        &secret_sealed,
                        prepared.allow_lan,
                        i64::from(prepared.events_mask),
                        prepared.enabled,
                        now_ms,
                        now_ms
                    ])?;
                let inserted = tx
                    .prepare_cached(sql::GET_TARGET.text())?
                    .query_row([&id], sql::TargetRow::read)?;
                Ok::<_, NotificationError>(inserted)
            })
            .await?;
        self.refresh_mask().await;
        Ok(build_admin_target_view(&row, &self.crypto))
    }

    /// Update one named admin target with atomic mask-means-keep for `url` and `secret`.
    pub async fn update_admin_target(
        &self,
        id: &str,
        input: AdminTargetInput,
    ) -> Result<AdminTargetView, NotificationError> {
        let prepared = self.prepare_admin_input(&input, true)?;
        let target_id = id.to_owned();
        let now_ms = self.clock.now_ms();
        let crypto = self.crypto.clone();
        let row = self
            .db
            .write(Lane::Foreground, "notifications.admin.update", move |tx| {
                let existing = tx
                    .prepare_cached(sql::GET_TARGET.text())?
                    .query_row([&target_id], sql::TargetRow::read)
                    .optional()?
                    .filter(|r| r.scope == NotificationScope::Admin)
                    .ok_or(NotificationError::NotFound)?;

                let secret_sealed = match prepared.secret_sealed {
                    Some(sealed) => sealed,
                    None => {
                        if prepared.kind == NotificationKind::Webhook
                            && existing.kind == NotificationKind::Webhook
                        {
                            if !existing.secret_sealed.is_empty()
                                && let Some(new_url) = prepared.url_plain.as_deref()
                            {
                                let old_url =
                                    crypto.decrypt(&existing.url_sealed).map_err(|_| {
                                        NotificationError::InvalidField {
                                            field: "secret",
                                            reason: ORIGIN_CHANGED_REASON.to_owned(),
                                        }
                                    })?;
                                TargetOrigin::check_masked_keep(&old_url, new_url, KeepMode::Save)
                                    .map_err(|reason| NotificationError::InvalidField {
                                        field: "secret",
                                        reason: reason.to_owned(),
                                    })?;
                            }
                            existing.secret_sealed
                        } else {
                            String::new()
                        }
                    }
                };
                let (url_sealed, url_display) = match (prepared.url_sealed, prepared.url_display) {
                    (Some(sealed), Some(display)) => (sealed, display),
                    _ => {
                        if existing.kind != prepared.kind || existing.url_sealed.is_empty() {
                            return Err(NotificationError::InvalidField {
                                field: "url",
                                reason: "Enter a destination URL.".to_owned(),
                            });
                        }
                        if prepared.kind == NotificationKind::Webhook
                            && !prepared.allow_lan
                            && let Ok(raw) = crypto.decrypt(&existing.url_sealed)
                            && let Err(reason) = validate_webhook_url(&raw, false)
                        {
                            return Err(NotificationError::InvalidField {
                                field: "url",
                                reason: reason.to_owned(),
                            });
                        }
                        (existing.url_sealed, existing.url_display)
                    }
                };
                tx.prepare_cached(sql::UPDATE_ADMIN_TARGET.text())?
                    .execute(params![
                        &target_id,
                        &prepared.name,
                        prepared.kind,
                        &prepared.ntfy_topic,
                        &url_sealed,
                        &url_display,
                        &secret_sealed,
                        prepared.allow_lan,
                        i64::from(prepared.events_mask),
                        prepared.enabled,
                        now_ms
                    ])?;
                let updated = tx
                    .prepare_cached(sql::GET_TARGET.text())?
                    .query_row([&target_id], sql::TargetRow::read)?;
                Ok::<_, NotificationError>(updated)
            })
            .await?;
        self.refresh_mask().await;
        Ok(build_admin_target_view(&row, &self.crypto))
    }

    /// Delete one admin target and cancel any queued delivery job.
    pub async fn delete_admin_target(&self, id: &str) -> Result<(), NotificationError> {
        let target_id = id.to_owned();
        let jobs = self.jobs.clone();
        let deleted = self
            .db
            .write(Lane::Foreground, "notifications.admin.delete", move |tx| {
                jobs.cancel(tx, NOTIFY_DELIVER_KIND, &target_id)?;
                let changed = tx
                    .prepare_cached(sql::DELETE_ADMIN_TARGET.text())?
                    .execute([&target_id])?;
                Ok::<_, NotificationError>(changed)
            })
            .await?;
        if deleted == 0 {
            return Err(NotificationError::NotFound);
        }
        self.refresh_mask().await;
        Ok(())
    }

    /// Load one admin target row by id (for live test send).
    pub(crate) async fn get_admin_target_row(
        &self,
        id: &str,
    ) -> Result<sql::TargetRow, NotificationError> {
        let target_id = id.to_owned();
        let found = self
            .db
            .read("notifications.admin.get", move |conn| {
                Ok::<_, DbError>(
                    conn.prepare_cached(sql::GET_TARGET.text())?
                        .query_row([&target_id], sql::TargetRow::read)
                        .optional()?,
                )
            })
            .await
            .map_err(map_db_err)?;
        found
            .filter(|r| r.scope == NotificationScope::Admin)
            .ok_or(NotificationError::NotFound)
    }

    /// Pre-save fail-closed action when `ntfy_server` changes hosts:
    /// pause enabled user ntfy targets, delete all ntfy outbox rows, and cancel queued ntfy jobs.
    pub async fn pause_and_sweep_ntfy_on_host_change(&self) -> Result<u32, NotificationError> {
        let now_ms = self.clock.now_ms();
        let jobs = self.jobs.clone();
        let paused = self
            .db
            .write(
                Lane::Foreground,
                "notifications.ntfy_host_change",
                move |tx| {
                    let ntfy_ids: Vec<String> = tx
                        .prepare_cached(sql::NTFY_TARGET_IDS.text())?
                        .query_map([], |r| r.get(0))?
                        .collect::<rusqlite::Result<_>>()?;
                    for id in &ntfy_ids {
                        jobs.cancel(tx, NOTIFY_DELIVER_KIND, id)?;
                    }
                    tx.prepare_cached(sql::DELETE_NTFY_OUTBOX.text())?
                        .execute([])?;
                    let paused = tx
                        .prepare_cached(sql::PAUSE_USER_NTFY_TARGETS.text())?
                        .execute([now_ms])?;
                    Ok::<_, NotificationError>(u32::try_from(paused).unwrap_or(u32::MAX))
                },
            )
            .await?;
        Ok(paused)
    }

    /// Post-save sweep: remove any ntfy outbox rows created at or before `saved_at_ms`
    /// and cancel queued ntfy jobs whose outbox is now empty (leaving any post-save
    /// admin ntfy events intact).
    pub async fn post_save_ntfy_cleanup(&self, saved_at_ms: i64) -> Result<(), NotificationError> {
        let jobs = self.jobs.clone();
        self.db
            .write(
                Lane::Foreground,
                "notifications.ntfy_post_save_sweep",
                move |tx| {
                    tx.prepare_cached(sql::DELETE_NTFY_OUTBOX_AT_OR_BEFORE.text())?
                        .execute([saved_at_ms])?;
                    let ntfy_ids: Vec<String> = tx
                        .prepare_cached(sql::NTFY_TARGET_IDS.text())?
                        .query_map([], |r| r.get(0))?
                        .collect::<rusqlite::Result<_>>()?;
                    let mut count_stmt = tx.prepare_cached(sql::COUNT_OUTBOX.text())?;
                    for id in &ntfy_ids {
                        let remaining: i64 = count_stmt.query_row([id], |r| r.get(0))?;
                        if remaining == 0 {
                            jobs.cancel(tx, NOTIFY_DELIVER_KIND, id)?;
                        }
                    }
                    Ok::<_, NotificationError>(())
                },
            )
            .await
    }

    fn prepare_admin_input(
        &self,
        input: &AdminTargetInput,
        is_update: bool,
    ) -> Result<PreparedAdminInput, NotificationError> {
        let name = input.name.trim();
        if name.is_empty() || name.len() > 48 {
            return Err(NotificationError::InvalidField {
                field: "name",
                reason: "Name must be between 1 and 48 characters.".to_owned(),
            });
        }
        let events_mask = input.events.to_mask() & ADMIN_EVENTS_MASK;
        match input.kind {
            NotificationKind::Ntfy => {
                let topic = validate_ntfy_topic(input.ntfy_topic.as_deref().unwrap_or(""))
                    .map_err(|reason| NotificationError::InvalidField {
                        field: "ntfy_topic",
                        reason: reason.to_owned(),
                    })?;
                Ok(PreparedAdminInput {
                    name: name.to_owned(),
                    kind: NotificationKind::Ntfy,
                    ntfy_topic: topic,
                    url_plain: None,
                    url_sealed: Some(String::new()),
                    url_display: Some(String::new()),
                    secret_sealed: Some(String::new()),
                    allow_lan: false,
                    events_mask,
                    enabled: input.enabled,
                })
            }
            NotificationKind::Discord => {
                let raw_url = input.url.as_deref().unwrap_or("").trim();
                let (url_sealed, url_display) = if is_update && raw_url == SECRET_MASK {
                    (None, None)
                } else {
                    let parsed = DiscordWebhook::parse(raw_url).map_err(|reason| {
                        NotificationError::InvalidField {
                            field: "url",
                            reason: reason.to_owned(),
                        }
                    })?;
                    let sealed = self
                        .crypto
                        .encrypt(&parsed.to_stored())
                        .map_err(|e| NotificationError::Internal(e.to_string()))?;
                    (Some(sealed), Some(parsed.display_hint()))
                };
                Ok(PreparedAdminInput {
                    name: name.to_owned(),
                    kind: NotificationKind::Discord,
                    ntfy_topic: String::new(),
                    url_plain: None,
                    url_sealed,
                    url_display,
                    secret_sealed: Some(String::new()),
                    allow_lan: false,
                    events_mask,
                    enabled: input.enabled,
                })
            }
            NotificationKind::Webhook => {
                let raw_url = input.url.as_deref().unwrap_or("").trim();
                let (url_plain, url_sealed, url_display) = if is_update && raw_url == SECRET_MASK {
                    (None, None, None)
                } else {
                    let (normalized, display) = validate_webhook_url(raw_url, input.allow_lan)
                        .map_err(|reason| NotificationError::InvalidField {
                            field: "url",
                            reason: reason.to_owned(),
                        })?;
                    let sealed = self
                        .crypto
                        .encrypt(&normalized)
                        .map_err(|e| NotificationError::Internal(e.to_string()))?;
                    (Some(normalized), Some(sealed), Some(display))
                };
                let secret_sealed = match input.secret.as_deref().map(str::trim) {
                    None | Some("") => Some(String::new()),
                    Some(s) if is_update && s == SECRET_MASK => None,
                    Some(s) => {
                        if s.len() > 256 || s.chars().any(char::is_control) {
                            return Err(NotificationError::InvalidField {
                                field: "secret",
                                reason: "Signing secret must be 1 to 256 printable characters."
                                    .to_owned(),
                            });
                        }
                        let sealed = self
                            .crypto
                            .encrypt(s)
                            .map_err(|e| NotificationError::Internal(e.to_string()))?;
                        Some(sealed)
                    }
                };
                Ok(PreparedAdminInput {
                    name: name.to_owned(),
                    kind: NotificationKind::Webhook,
                    ntfy_topic: String::new(),
                    url_plain,
                    url_sealed,
                    url_display,
                    secret_sealed,
                    allow_lan: input.allow_lan,
                    events_mask,
                    enabled: input.enabled,
                })
            }
        }
    }
}

struct PreparedAdminInput {
    name: String,
    kind: NotificationKind,
    ntfy_topic: String,
    url_plain: Option<String>,
    url_sealed: Option<String>,
    url_display: Option<String>,
    secret_sealed: Option<String>,
    allow_lan: bool,
    events_mask: u32,
    enabled: bool,
}

fn sibling_user_events_mask(tx: &Transaction<'_>, user_id: &str) -> Result<u32, DbError> {
    let existing: Option<i64> = tx
        .prepare_cached(sql::LIST_USER_TARGETS.text())?
        .query_map([user_id], sql::TargetRow::read)?
        .next()
        .transpose()?
        .map(|row| row.events_mask);
    Ok(existing
        .and_then(|m| u32::try_from(m).ok())
        .map(|m| m & USER_EVENTS_MASK)
        .unwrap_or(USER_DEFAULT_EVENTS_MASK))
}

fn millis_to_secs(ms: Option<Millis>) -> Option<i64> {
    ms.map(|v| v.0.div_euclid(1_000))
}

fn build_user_target_view(
    kind: UserTargetKind,
    row: Option<&sql::TargetRow>,
    crypto: &Crypto,
) -> UserTargetView {
    let Some(row) = row else {
        return UserTargetView {
            kind,
            configured: false,
            enabled: false,
            ntfy_topic: None,
            url_display: None,
            last_sent_at: None,
            last_error_code: None,
            last_error_at: None,
            consecutive_failures: 0,
        };
    };
    let secret_unreadable = !row.url_sealed.is_empty() && crypto.decrypt(&row.url_sealed).is_err();
    let last_error_code = if secret_unreadable {
        Some(DeliveryErrorCode::SecretUnreadable)
    } else {
        row.last_error_code
    };
    UserTargetView {
        kind,
        configured: true,
        enabled: row.enabled,
        ntfy_topic: (kind == UserTargetKind::Ntfy).then(|| row.ntfy_topic.clone()),
        url_display: (kind == UserTargetKind::Discord).then(|| row.url_display.clone()),
        last_sent_at: millis_to_secs(row.last_sent_at),
        last_error_code,
        last_error_at: millis_to_secs(row.last_error_at),
        consecutive_failures: u32::try_from(row.consecutive_failures).unwrap_or(u32::MAX),
    }
}

fn build_admin_target_view(row: &sql::TargetRow, crypto: &Crypto) -> AdminTargetView {
    let url_unreadable = !row.url_sealed.is_empty() && crypto.decrypt(&row.url_sealed).is_err();
    let secret_unreadable =
        !row.secret_sealed.is_empty() && crypto.decrypt(&row.secret_sealed).is_err();
    let last_error_code = if url_unreadable || secret_unreadable {
        Some(DeliveryErrorCode::SecretUnreadable)
    } else {
        row.last_error_code
    };
    AdminTargetView {
        id: row.id.clone(),
        name: row.name.clone(),
        kind: row.kind,
        ntfy_topic: (row.kind == NotificationKind::Ntfy).then(|| row.ntfy_topic.clone()),
        url_display: row.url_display.clone(),
        has_secret: !row.secret_sealed.is_empty(),
        allow_lan: row.allow_lan,
        enabled: row.enabled,
        events: AdminEventsView::from_mask(u32::try_from(row.events_mask).unwrap_or(0)),
        last_sent_at: millis_to_secs(row.last_sent_at),
        last_error_code,
        last_error_at: millis_to_secs(row.last_error_at),
        consecutive_failures: u32::try_from(row.consecutive_failures).unwrap_or(u32::MAX),
    }
}

fn ntfy_display_host(raw: &str) -> Option<String> {
    let url = reqwest::Url::parse(raw.trim()).ok()?;
    let host = url.host_str()?;
    match url.port() {
        Some(port) => Some(format!("{host}:{port}")),
        None => Some(host.to_owned()),
    }
}

/// True when the `ntfy_server` origin changed (including `"" -> non-empty`,
/// `non-empty -> ""`, unparseable addresses, or an unreadable stored section).
/// Only `"" -> ""` and equal [`TargetOrigin`]s return `false`.
#[must_use]
pub fn ntfy_host_changed(old_server: Option<&str>, new_server: &str) -> bool {
    let Some(old) = old_server else {
        // Unreadable stored section: fail closed as host-changed.
        return true;
    };
    TargetOrigin::check_masked_keep(old, new_server, KeepMode::Save).is_err()
}

impl From<DbError> for NotificationError {
    fn from(error: DbError) -> Self {
        map_db_err(error)
    }
}

impl From<JobError> for NotificationError {
    fn from(error: JobError) -> Self {
        match error {
            JobError::Db(db) => map_db_err(db),
            other => NotificationError::Internal(other.to_string()),
        }
    }
}

impl From<rusqlite::Error> for NotificationError {
    fn from(error: rusqlite::Error) -> Self {
        map_db_err(DbError::from(error))
    }
}

fn map_db_err(error: DbError) -> NotificationError {
    match error {
        DbError::Busy { .. } | DbError::LaneClosed => NotificationError::Busy(error.to_string()),
        other => NotificationError::Internal(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ntfy_host_changed_fails_closed_and_compares_origins() {
        assert!(ntfy_host_changed(None, "https://ntfy.sh"));
        assert!(!ntfy_host_changed(Some(""), ""));
        assert!(ntfy_host_changed(Some(""), "https://ntfy.sh"));
        assert!(ntfy_host_changed(Some("https://ntfy.sh"), ""));
        assert!(!ntfy_host_changed(
            Some("https://ntfy.sh"),
            "https://NTFY.SH:443/"
        ));
        assert!(ntfy_host_changed(
            Some("https://ntfy.sh"),
            "https://ntfy.sh."
        ));
        assert!(ntfy_host_changed(
            Some("https://ntfy.sh"),
            "https://ntfy.example.com"
        ));
        assert!(ntfy_host_changed(
            Some("https://ntfy.example.com"),
            "http://ntfy.example.com"
        ));
        assert!(ntfy_host_changed(
            Some("http://127.0.0.1:8080"),
            "http://127.0.0.1:8081"
        ));
    }
}
