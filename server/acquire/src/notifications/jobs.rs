//! Sending a queued notice, and the profile's test send.

use std::sync::Arc;
use std::time::Duration;

use super::store::NotificationStore;
use super::{BACKOFF_CAP, BACKOFF_FIRST, Event, NoticePayload, Target};
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::jobs::BoxFuture;
use droppedneedle_kernel::jobs::queue::{JobCtx, JobHandler, KindSpec, Outcome, PAYLOAD_INVALID};
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::secret_sections::NotificationSettings;
use droppedneedle_providers::discord::{DiscordClient, escape_markdown};
use droppedneedle_providers::ntfy::NtfyClient;
use droppedneedle_providers::{ProviderError, RequestPriority};

/// The admin switched notices off.
pub const NOTICES_OFF: &str = "NOTICES_OFF";
/// The person removed this target or switched this notice off.
pub const NOT_WANTED: &str = "NOT_WANTED";
/// The service refused the token or the webhook.
pub const TARGET_REFUSED: &str = "TARGET_REFUSED";
/// The service refused the notice itself.
pub const NOTICE_REFUSED: &str = "NOTICE_REFUSED";
/// The ntfy server's address is not usable: waits for a fixed one.
pub const ADDRESS_UNUSABLE: &str = "ADDRESS_UNUSABLE";
/// No answer, or a server error.
pub const SERVICE_UNAVAILABLE: &str = "SERVICE_UNAVAILABLE";
/// The service asked us to slow down.
pub const RATE_LIMITED: &str = "RATE_LIMITED";
/// The database read failed.
pub const STORE_FAILED: &str = "STORE_FAILED";
/// The admin's settings cannot be read: waits until they can.
pub const SETTINGS_UNREADABLE: &str = "SETTINGS_UNREADABLE";

/// What one send came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sent {
    /// The service took it.
    Sent,
    /// Nothing to send: the admin switched notices off, or the person has
    /// no such target or does not want this notice.
    Skipped(&'static str),
    /// Never sendable as it is.
    Refused(&'static str),
    /// Try again later, at the wait the service named when it named one.
    Later(&'static str, Option<Duration>),
    /// The database was busy.
    Busy,
}

/// Sends notices through the one ntfy client and the one Discord client,
/// reading each person's targets and the admin's settings per send.
pub struct Courier {
    store: NotificationStore,
    settings: Live<NotificationSettings>,
    ntfy: NtfyClient,
    discord: DiscordClient,
    clock: Arc<dyn Clock>,
}

impl Courier {
    /// Send through `ntfy` and `discord`, reading targets from `store` and
    /// the switch and server from `settings`. `clock` dates a wait a
    /// service names.
    pub fn new(
        store: NotificationStore,
        settings: Live<NotificationSettings>,
        ntfy: NtfyClient,
        discord: DiscordClient,
        clock: Arc<dyn Clock>,
    ) -> Arc<Self> {
        Arc::new(Self {
            store,
            settings,
            ntfy,
            discord,
            clock,
        })
    }

    /// Send `title` and `message` to `user_id`'s `target` now, unless the
    /// admin switched notices off, the person has no such target, or
    /// `event` is a notice they switched off.
    pub async fn send(
        &self,
        target: Target,
        user_id: &str,
        event: Option<Event>,
        title: &str,
        message: &str,
        priority: RequestPriority,
    ) -> Sent {
        let settings = match self.settings.read() {
            Some(settings) if settings.enabled => settings,
            Some(_) => return Sent::Skipped(NOTICES_OFF),
            None => return Sent::Later(SETTINGS_UNREADABLE, None),
        };
        let targets = match self.store.get(user_id).await {
            Ok(targets) => targets,
            Err(DbError::Busy { .. } | DbError::LaneClosed) => return Sent::Busy,
            Err(error) => {
                tracing::warn!(%error, "a notice could not read its targets");
                return Sent::Later(STORE_FAILED, None);
            }
        };
        let wanted = match event {
            Some(Event::Ready) => targets.on_request_ready,
            Some(Event::Failed) => targets.on_request_failed,
            None => true,
        };
        if !wanted {
            return Sent::Skipped(NOT_WANTED);
        }
        let sent = match target {
            Target::Ntfy => {
                let Some(topic) = targets.ntfy_topic else {
                    return Sent::Skipped(NOT_WANTED);
                };
                let server = &settings.ntfy_server;
                let token = settings.ntfy_token.expose();
                self.ntfy
                    .publish(server, token, &topic, title, message, priority)
                    .await
            }
            Target::Discord => {
                let Some(webhook) = targets.discord else {
                    return Sent::Skipped(NOT_WANTED);
                };
                let content = format!("**{title}**\n{}", escape_markdown(message));
                self.discord.execute(&webhook, &content, priority).await
            }
        };
        match sent {
            Ok(()) => Sent::Sent,
            Err(error) => answer(&error),
        }
    }
}

/// What a failed send means.
fn answer(error: &ProviderError) -> Sent {
    tracing::debug!(%error, "notice send failed");
    match error {
        ProviderError::RateLimited { .. } => Sent::Later(RATE_LIMITED, error.retry_after()),
        error if error.is_retriable() => Sent::Later(SERVICE_UNAVAILABLE, error.retry_after()),
        // Nothing was sent: the admin's ntfy address does not read.
        ProviderError::Invalid { .. } => Sent::Later(ADDRESS_UNUSABLE, None),
        ProviderError::Unauthorized { .. }
        | ProviderError::Forbidden { .. }
        | ProviderError::NotFound { .. } => Sent::Refused(TARGET_REFUSED),
        _ => Sent::Refused(NOTICE_REFUSED),
    }
}

/// The notice job handler of one target.
pub struct NoticeJobs {
    target: Target,
    courier: Arc<Courier>,
}

impl NoticeJobs {
    /// Both targets' kinds and handlers, for the builder to register.
    pub fn handlers(courier: &Arc<Courier>) -> Vec<(KindSpec, Arc<dyn JobHandler>)> {
        Target::ALL
            .into_iter()
            .map(|target| {
                let handler: Arc<dyn JobHandler> = Arc::new(Self {
                    target,
                    courier: courier.clone(),
                });
                (target.spec(), handler)
            })
            .collect()
    }
}

impl JobHandler for NoticeJobs {
    fn run(&self, job: JobCtx) -> BoxFuture<'static, Outcome> {
        let (target, courier) = (self.target, self.courier.clone());
        Box::pin(async move {
            let Ok(notice) = job.payload::<NoticePayload>() else {
                return Outcome::Fail {
                    code: PAYLOAD_INVALID,
                };
            };
            let sent = courier
                .send(
                    target,
                    &notice.user_id,
                    Some(notice.event),
                    &notice.title,
                    &notice.message,
                    RequestPriority::BackgroundSync,
                )
                .await;
            let outcome = match sent {
                Sent::Sent | Sent::Skipped(_) => Outcome::Done,
                Sent::Refused(code) => Outcome::Fail { code },
                Sent::Later(code, wait) => Outcome::Retry {
                    code,
                    at: courier.retry_at(wait, job.attempt()),
                },
                Sent::Busy => Outcome::Busy,
            };
            if let Outcome::Fail { code } = outcome {
                tracing::info!(target = target.as_str(), code, "notice not sent");
            }
            outcome
        })
    }
}

impl Courier {
    /// When to try again: the wait the service named, when it is longer
    /// than the ladder's own step; else the ladder.
    fn retry_at(&self, wait: Option<Duration>, attempt: u32) -> Option<i64> {
        let wait = wait?;
        (wait > step(attempt)).then(|| {
            self.clock
                .now_ms()
                .saturating_add(i64::try_from(wait.as_millis()).unwrap_or(i64::MAX))
        })
    }
}

/// The ladder's delay after the `attempt`th try, before jitter.
fn step(attempt: u32) -> Duration {
    BACKOFF_FIRST
        .saturating_mul(1_u32 << attempt.saturating_sub(1).min(30))
        .min(BACKOFF_CAP)
}
