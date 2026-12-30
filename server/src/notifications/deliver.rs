//! Coalescing `notify.deliver` job runner, host/target `Rests`, SSRF peer
//! verification, circuit breaker, and live test sends.
//!
//! All outbound notification HTTP goes through the kernel factory's
//! `card_feed_public()` and `card_feed()` clients (no proxy, redirects off,
//! 5 s total / 3 s connect). Response bodies are never read.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::http_client::{
    check_web_url, header_safe_token, is_always_blocked_ip, is_card_feed_lookup_error,
    is_metabrainz_host, is_public_ip, is_public_lookup_error, transport_error,
    url_is_non_public_literal,
};
use droppedneedle_kernel::jobs::queue::{
    JobCtx, JobError, JobHandler, KindSpec, Outcome, PAYLOAD_INVALID,
};
use droppedneedle_kernel::runtime_config::mask::{SaveResolution, resolve_on_save};
use droppedneedle_kernel::runtime_config::secret_sections::{
    NotificationSettings, normalize_ntfy_server,
};
use droppedneedle_kernel::runtime_config::{Crypto, KeepMode, Live, TargetOrigin};
use futures_util::future::{BoxFuture, join_all};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue, RETRY_AFTER};
use reqwest::{Client, Url};
use serde_json::Value;

use super::format::{
    DISCORD_WEBHOOK_BASE, DecodedOutboxItem, DiscordWebhook, format_discord, format_ntfy,
    format_test_discord, format_test_ntfy, format_test_webhook, format_webhook, sign_webhook_body,
    validate_ntfy_topic, validate_webhook_url,
};
use super::sql;
use super::store::{NOTIFY_DELIVER_KIND, NotificationStore, NotifyJobPayload};
use super::{
    BURST_COOLDOWN_MS, CIRCUIT_BREAKER_LIMIT, DeliveryErrorCode, NotificationError,
    NotificationKind, NotificationPayload, NotificationTestOutcome, TestNtfyServerRequest,
    UserTestResponse,
};

/// Durable job specification for `notify.deliver` (`max_attempts = 10` aligned
/// with the 10-failure circuit breaker).
pub const SPEC: KindSpec = KindSpec::new(NOTIFY_DELIVER_KIND)
    .max_attempts(CIRCUIT_BREAKER_LIMIT)
    .lease(Duration::from_secs(30))
    .run_timeout(Duration::from_secs(30))
    .backoff(Duration::from_secs(30), Duration::from_secs(960));

const MIN_RETRY_AFTER_SECS: u64 = 5;
const MAX_RETRY_AFTER_SECS: u64 = 3_600;
const BASE_REST_SECS: u64 = 60;
const AUTH_PAUSE_STRIKES: u32 = 2;

/// Key for in-memory backoff rests: ALL ntfy targets share one bucket per
/// normalized `ntfy_server` URL so a dead custom/LAN server never head-of-line
/// stalls healthy Discord/webhook targets behind 20 sequential timeouts.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum RestKey {
    NtfyServer(String),
    Target(String),
}

#[derive(Debug, Clone, Copy)]
struct Rest {
    until_ms: i64,
    step: u32,
}

/// In-memory cooldown tracker shared across `notify.deliver` runs.
#[derive(Default)]
pub struct Rests {
    inner: Mutex<HashMap<RestKey, Rest>>,
}

impl Rests {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn until(&self, key: &RestKey, now_ms: i64) -> Option<i64> {
        let map = self.inner.lock().ok()?;
        map.get(key)
            .filter(|rest| rest.until_ms > now_ms)
            .map(|rest| rest.until_ms)
    }

    pub(crate) fn wait(&self, key: RestKey, now_ms: i64, retry_after_secs: Option<u64>) -> i64 {
        let mut map = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let rest = map.entry(key).or_insert(Rest {
            until_ms: 0,
            step: 0,
        });
        rest.step = rest.step.saturating_add(1);
        let delay_secs = match retry_after_secs {
            Some(secs) => secs.clamp(MIN_RETRY_AFTER_SECS, MAX_RETRY_AFTER_SECS),
            None => BASE_REST_SECS
                .saturating_mul(1_u64 << rest.step.saturating_sub(1).min(6))
                .min(MAX_RETRY_AFTER_SECS),
        };
        let until = now_ms
            .saturating_add(i64::try_from(delay_secs.saturating_mul(1_000)).unwrap_or(i64::MAX));
        rest.until_ms = until;
        until
    }

    pub(crate) fn clear(&self, key: &RestKey) {
        if let Ok(mut map) = self.inner.lock() {
            map.remove(key);
        }
    }

    pub fn forget_all_ntfy(&self) {
        if let Ok(mut map) = self.inner.lock() {
            map.retain(|k, _| !matches!(k, RestKey::NtfyServer(_)));
        }
    }

    pub fn forget_target(&self, target_id: &str) {
        if let Ok(mut map) = self.inner.lock() {
            map.remove(&RestKey::Target(target_id.to_owned()));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SendOutcome {
    Delivered,
    RateLimited {
        retry_after_secs: Option<u64>,
    },
    PayloadRefused,
    AuthRefused,
    Permanent {
        code: DeliveryErrorCode,
        pause_immediately: bool,
    },
    Transient,
}

/// Outbound notification delivery engine backing both `notify.deliver` jobs
/// and live `Test` endpoints.
#[derive(Clone)]
pub struct NotificationDeliverer {
    card_feed_public: Client,
    card_feed: Client,
    store: Arc<NotificationStore>,
    settings: Live<NotificationSettings>,
    crypto: Arc<Crypto>,
    clock: Arc<dyn Clock>,
    rests: Arc<Rests>,
}

impl NotificationDeliverer {
    pub fn new(
        card_feed_public: Client,
        card_feed: Client,
        store: Arc<NotificationStore>,
        settings: Live<NotificationSettings>,
        crypto: Arc<Crypto>,
        clock: Arc<dyn Clock>,
    ) -> Arc<Self> {
        Arc::new(Self {
            card_feed_public,
            card_feed,
            store,
            settings,
            crypto,
            clock,
            rests: Arc::new(Rests::new()),
        })
    }

    pub fn forget_ntfy_rests(&self) {
        self.rests.forget_all_ntfy();
    }

    pub fn forget_target_rest(&self, target_id: &str) {
        self.rests.forget_target(target_id);
    }

    fn client_for(&self, allow_lan: bool) -> &Client {
        if allow_lan {
            &self.card_feed
        } else {
            &self.card_feed_public
        }
    }

    /// Execute one live test against a candidate or saved `ntfy_server` (works while globally off).
    pub async fn test_ntfy_server(
        &self,
        req: TestNtfyServerRequest,
    ) -> Result<NotificationTestOutcome, NotificationError> {
        let server =
            normalize_ntfy_server(&req.ntfy_server, req.ntfy_allow_lan).map_err(|reason| {
                NotificationError::InvalidField {
                    field: "ntfy_server",
                    reason: reason.to_owned(),
                }
            })?;
        if server.is_empty() {
            return Err(NotificationError::InvalidField {
                field: "ntfy_server",
                reason: "Enter an ntfy server URL first.".to_owned(),
            });
        }
        let topic = match req.topic.as_deref().map(str::trim) {
            Some(t) if !t.is_empty() => {
                validate_ntfy_topic(t).map_err(|reason| NotificationError::InvalidField {
                    field: "topic",
                    reason: reason.to_owned(),
                })?
            }
            _ => "droppedneedle-test".to_owned(),
        };
        let token = match resolve_on_save(&req.ntfy_token, true) {
            SaveResolution::KeepStored => {
                let stored = self
                    .settings
                    .get()
                    .map_err(|e| NotificationError::SettingsUnreadable(e.to_string()))?;
                let stored_token = stored.ntfy_token.expose();
                if !stored_token.is_empty() {
                    TargetOrigin::check_masked_keep(&stored.ntfy_server, &server, KeepMode::Probe)
                        .map_err(|reason| NotificationError::InvalidField {
                            field: "ntfy_token",
                            reason: reason.to_owned(),
                        })?;
                }
                stored_token.to_owned()
            }
            SaveResolution::StoreNew(value) => value,
        };
        if !token.is_empty() && !header_safe_token(&token) {
            return Err(NotificationError::InvalidField {
                field: "ntfy_token",
                reason: "The ntfy access token must contain only printable ASCII characters without spaces or line breaks.".to_owned(),
            });
        }
        let msg = format_test_ntfy();
        let outcome = self
            .send_ntfy(&server, req.ntfy_allow_lan, &token, &topic, &msg)
            .await;
        Ok(outcome_to_test_response(outcome))
    }

    /// Execute one live test against a saved admin target (works even while globally off).
    pub async fn test_admin_target(
        &self,
        target_id: &str,
    ) -> Result<NotificationTestOutcome, NotificationError> {
        let target = self.store.get_admin_target_row(target_id).await?;
        let settings = self
            .settings
            .get()
            .map_err(|e| NotificationError::SettingsUnreadable(e.to_string()))?;
        let outcome = self.send_test_for_target(&target, &settings).await;
        Ok(outcome_to_test_response(outcome))
    }

    /// Execute live test sends concurrently for all of a user's configured targets.
    /// Returns `409 NOTIFICATIONS_DISABLED` when notifications are globally off.
    pub async fn test_user_targets(
        &self,
        user_id: &str,
    ) -> Result<UserTestResponse, NotificationError> {
        let settings = self
            .settings
            .get()
            .map_err(|e| NotificationError::SettingsUnreadable(e.to_string()))?;
        if !settings.enabled {
            return Err(NotificationError::NotificationsDisabled);
        }
        let targets = self.store.load_user_targets(user_id).await?;
        if targets.is_empty() {
            return Err(NotificationError::NoTargetsConfigured);
        }
        let futs = targets.into_iter().map(|target| {
            let settings = settings.clone();
            async move {
                let kind = target.kind;
                if !target.enabled
                    && target.last_error_code == Some(DeliveryErrorCode::ServerChanged)
                {
                    return (
                        kind,
                        NotificationTestOutcome {
                            ok: false,
                            error_code: Some(DeliveryErrorCode::ServerChanged),
                            message: "The ntfy server changed. Re-enable ntfy before testing it."
                                .to_owned(),
                        },
                    );
                }
                let outcome = self.send_test_for_target(&target, &settings).await;
                (kind, outcome_to_test_response(outcome))
            }
        });
        let results = join_all(futs).await;
        let mut resp = UserTestResponse {
            ntfy: None,
            discord: None,
        };
        for (kind, outcome) in results {
            match kind {
                NotificationKind::Ntfy => resp.ntfy = Some(outcome),
                NotificationKind::Discord => resp.discord = Some(outcome),
                NotificationKind::Webhook => {}
            }
        }
        Ok(resp)
    }

    async fn send_test_for_target(
        &self,
        target: &sql::TargetRow,
        settings: &NotificationSettings,
    ) -> SendOutcome {
        match target.kind {
            NotificationKind::Ntfy => {
                if settings.ntfy_server.trim().is_empty() {
                    return SendOutcome::Permanent {
                        code: DeliveryErrorCode::AddressWrong,
                        pause_immediately: false,
                    };
                }
                let msg = format_test_ntfy();
                self.send_ntfy(
                    &settings.ntfy_server,
                    settings.ntfy_allow_lan,
                    settings.ntfy_token.expose(),
                    &target.ntfy_topic,
                    &msg,
                )
                .await
            }
            NotificationKind::Discord => {
                let Ok(stored) = self.crypto.decrypt(&target.url_sealed) else {
                    return SendOutcome::Permanent {
                        code: DeliveryErrorCode::SecretUnreadable,
                        pause_immediately: false,
                    };
                };
                let msg = format_test_discord();
                self.send_discord(&stored, &msg).await
            }
            NotificationKind::Webhook => {
                let Ok(url) = self.crypto.decrypt(&target.url_sealed) else {
                    return SendOutcome::Permanent {
                        code: DeliveryErrorCode::SecretUnreadable,
                        pause_immediately: false,
                    };
                };
                let secret = if target.secret_sealed.is_empty() {
                    None
                } else {
                    match self.crypto.decrypt(&target.secret_sealed) {
                        Ok(s) => Some(s),
                        Err(_) => {
                            return SendOutcome::Permanent {
                                code: DeliveryErrorCode::SecretUnreadable,
                                pause_immediately: false,
                            };
                        }
                    }
                };
                let body = format_test_webhook(self.clock.now_ms() / 1_000);
                self.send_webhook(&url, target.allow_lan, secret.as_deref(), &body)
                    .await
            }
        }
    }

    async fn deliver_batch(
        &self,
        target: &sql::TargetRow,
        settings: &NotificationSettings,
        items: &[DecodedOutboxItem],
    ) -> SendOutcome {
        match target.kind {
            NotificationKind::Ntfy => {
                if settings.ntfy_server.trim().is_empty() {
                    return SendOutcome::Permanent {
                        code: DeliveryErrorCode::AddressWrong,
                        pause_immediately: false,
                    };
                }
                let msg = format_ntfy(items);
                self.send_ntfy(
                    &settings.ntfy_server,
                    settings.ntfy_allow_lan,
                    settings.ntfy_token.expose(),
                    &target.ntfy_topic,
                    &msg,
                )
                .await
            }
            NotificationKind::Discord => {
                let Ok(stored) = self.crypto.decrypt(&target.url_sealed) else {
                    return SendOutcome::Permanent {
                        code: DeliveryErrorCode::SecretUnreadable,
                        pause_immediately: false,
                    };
                };
                let msg = format_discord(items);
                self.send_discord(&stored, &msg).await
            }
            NotificationKind::Webhook => {
                let Ok(url) = self.crypto.decrypt(&target.url_sealed) else {
                    return SendOutcome::Permanent {
                        code: DeliveryErrorCode::SecretUnreadable,
                        pause_immediately: false,
                    };
                };
                let secret = if target.secret_sealed.is_empty() {
                    None
                } else {
                    match self.crypto.decrypt(&target.secret_sealed) {
                        Ok(s) => Some(s),
                        Err(_) => {
                            return SendOutcome::Permanent {
                                code: DeliveryErrorCode::SecretUnreadable,
                                pause_immediately: false,
                            };
                        }
                    }
                };
                let body = format_webhook(items, self.clock.now_ms() / 1_000);
                self.send_webhook(&url, target.allow_lan, secret.as_deref(), &body)
                    .await
            }
        }
    }

    async fn send_ntfy(
        &self,
        server_raw: &str,
        allow_lan: bool,
        token: &str,
        topic: &str,
        msg: &super::format::NtfyMessage,
    ) -> SendOutcome {
        let Ok(normalized) = normalize_ntfy_server(server_raw, allow_lan) else {
            return SendOutcome::Permanent {
                code: DeliveryErrorCode::BlockedAddress,
                pause_immediately: false,
            };
        };
        let Ok(valid_topic) = validate_ntfy_topic(topic) else {
            return SendOutcome::Permanent {
                code: DeliveryErrorCode::AddressWrong,
                pause_immediately: false,
            };
        };
        let Ok(mut url) = Url::parse(&normalized) else {
            return SendOutcome::Permanent {
                code: DeliveryErrorCode::AddressWrong,
                pause_immediately: false,
            };
        };
        if let Ok(mut segments) = url.path_segments_mut() {
            segments.pop_if_empty();
            segments.push(&valid_topic);
        } else {
            return SendOutcome::Permanent {
                code: DeliveryErrorCode::AddressWrong,
                pause_immediately: false,
            };
        }
        let mut headers = HeaderMap::new();
        if let Ok(v) = HeaderValue::from_str(&msg.title) {
            headers.insert("Title", v);
        }
        headers.insert("Tags", HeaderValue::from_static(msg.tags));
        headers.insert("Priority", HeaderValue::from_static(msg.priority));
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        );
        if !token.is_empty() {
            if !header_safe_token(token) {
                return SendOutcome::Permanent {
                    code: DeliveryErrorCode::AuthRefused,
                    pause_immediately: false,
                };
            }
            if let Ok(v) = HeaderValue::from_str(&format!("Bearer {token}")) {
                headers.insert(AUTHORIZATION, v);
            }
        }
        self.post_bytes(url, allow_lan, headers, msg.body.as_bytes().to_vec())
            .await
    }

    async fn send_discord(&self, stored: &str, msg: &super::format::DiscordMessage) -> SendOutcome {
        let Ok(webhook) = DiscordWebhook::from_stored(stored) else {
            return SendOutcome::Permanent {
                code: DeliveryErrorCode::AddressWrong,
                pause_immediately: false,
            };
        };
        let Ok(url) = webhook.build_url(DISCORD_WEBHOOK_BASE) else {
            return SendOutcome::Permanent {
                code: DeliveryErrorCode::AddressWrong,
                pause_immediately: false,
            };
        };
        let Ok(body) = serde_json::to_vec(msg) else {
            return SendOutcome::PayloadRefused;
        };
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        self.post_bytes(url, false, headers, body).await
    }

    async fn send_webhook(
        &self,
        raw_url: &str,
        allow_lan: bool,
        secret: Option<&str>,
        payload: &Value,
    ) -> SendOutcome {
        let Ok((normalized, _)) = validate_webhook_url(raw_url, allow_lan) else {
            return SendOutcome::Permanent {
                code: DeliveryErrorCode::BlockedAddress,
                pause_immediately: false,
            };
        };
        let Ok(url) = Url::parse(&normalized) else {
            return SendOutcome::Permanent {
                code: DeliveryErrorCode::AddressWrong,
                pause_immediately: false,
            };
        };
        let Ok(body) = serde_json::to_vec(payload) else {
            return SendOutcome::PayloadRefused;
        };
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Some(sec) = secret.filter(|s| !s.is_empty()) {
            let Ok(sig) = sign_webhook_body(sec, &body) else {
                return SendOutcome::Permanent {
                    code: DeliveryErrorCode::SecretUnreadable,
                    pause_immediately: false,
                };
            };
            if let Ok(v) = HeaderValue::from_str(&sig) {
                headers.insert("X-DroppedNeedle-Signature", v);
            }
        }
        self.post_bytes(url, allow_lan, headers, body).await
    }

    async fn post_bytes(
        &self,
        url: Url,
        allow_lan: bool,
        headers: HeaderMap,
        body: Vec<u8>,
    ) -> SendOutcome {
        // Send-time URL & SSRF check (defense in depth beside save-time validation).
        let Some(checked) = check_web_url(&url) else {
            return SendOutcome::Permanent {
                code: DeliveryErrorCode::BlockedAddress,
                pause_immediately: false,
            };
        };
        if !allow_lan && (checked.scheme() != "https" || url_is_non_public_literal(&checked)) {
            return SendOutcome::Permanent {
                code: DeliveryErrorCode::BlockedAddress,
                pause_immediately: false,
            };
        }
        if checked.host_str().is_some_and(is_metabrainz_host) {
            return SendOutcome::Permanent {
                code: DeliveryErrorCode::BlockedAddress,
                pause_immediately: false,
            };
        }

        let client = self.client_for(allow_lan);
        let response = match client
            .post(checked)
            .headers(headers)
            .body(body)
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(err) => {
                if is_public_lookup_error(&err) || is_card_feed_lookup_error(&err) {
                    return SendOutcome::Permanent {
                        code: DeliveryErrorCode::BlockedAddress,
                        pause_immediately: false,
                    };
                }
                let safe_cause = transport_error(err);
                tracing::debug!(cause = %safe_cause, "notification delivery transport error");
                return SendOutcome::Transient;
            }
        };

        // Post-connect peer verification (blocks DNS rebinding & unexpected non-public peers).
        if let Some(peer) = response.remote_addr() {
            let ip = peer.ip();
            if is_always_blocked_ip(ip) || (!allow_lan && !is_public_ip(ip)) {
                return SendOutcome::Permanent {
                    code: DeliveryErrorCode::BlockedAddress,
                    pause_immediately: false,
                };
            }
        }

        classify_response(response.status().as_u16(), response.headers())
    }
}

/// Classify an outbound HTTP response strictly from status + `Content-Type` +
/// numeric `Retry-After` (never reads the response body).
pub(crate) fn classify_response(status: u16, headers: &HeaderMap) -> SendOutcome {
    let is_html = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.trim().to_ascii_lowercase().starts_with("text/html"));
    match status {
        200..=299 => {
            if is_html {
                SendOutcome::Permanent {
                    code: DeliveryErrorCode::PageAnswer,
                    pause_immediately: false,
                }
            } else {
                SendOutcome::Delivered
            }
        }
        300..=399 => SendOutcome::Permanent {
            code: DeliveryErrorCode::AddressWrong,
            pause_immediately: false,
        },
        404 | 410 => SendOutcome::Permanent {
            code: DeliveryErrorCode::EndpointGone,
            pause_immediately: true,
        },
        401 | 403 => {
            if is_html {
                SendOutcome::Permanent {
                    code: DeliveryErrorCode::PageAnswer,
                    pause_immediately: false,
                }
            } else {
                SendOutcome::AuthRefused
            }
        }
        400 | 413 | 422 => SendOutcome::PayloadRefused,
        429 => {
            let retry_after_secs = headers
                .get(RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok());
            SendOutcome::RateLimited { retry_after_secs }
        }
        _ => SendOutcome::Transient,
    }
}

fn outcome_to_test_response(outcome: SendOutcome) -> NotificationTestOutcome {
    match outcome {
        SendOutcome::Delivered => NotificationTestOutcome {
            ok: true,
            error_code: None,
            message: "Test notification sent.".to_owned(),
        },
        SendOutcome::RateLimited { .. } => NotificationTestOutcome {
            ok: false,
            error_code: Some(DeliveryErrorCode::RateLimited),
            message: "The destination rate-limited the request. Try again later.".to_owned(),
        },
        SendOutcome::PayloadRefused => NotificationTestOutcome {
            ok: false,
            error_code: Some(DeliveryErrorCode::PayloadRefused),
            message: "The destination refused the test payload.".to_owned(),
        },
        SendOutcome::AuthRefused => NotificationTestOutcome {
            ok: false,
            error_code: Some(DeliveryErrorCode::AuthRefused),
            message: "The destination refused the credentials.".to_owned(),
        },
        SendOutcome::Permanent { code, .. } => NotificationTestOutcome {
            ok: false,
            error_code: Some(code),
            message: match code {
                DeliveryErrorCode::EndpointGone => "The destination was not found (404/410).",
                DeliveryErrorCode::AddressWrong => {
                    "The destination address or redirect was refused."
                }
                DeliveryErrorCode::BlockedAddress => {
                    "The destination address is blocked by network policy."
                }
                DeliveryErrorCode::PageAnswer => {
                    "The destination returned a web page instead of an API response."
                }
                DeliveryErrorCode::SecretUnreadable => {
                    "The saved destination secret could not be decrypted."
                }
                _ => "The destination refused the test notification.",
            }
            .to_owned(),
        },
        SendOutcome::Transient => NotificationTestOutcome {
            ok: false,
            error_code: Some(DeliveryErrorCode::Unreachable),
            message: "Could not reach the destination.".to_owned(),
        },
    }
}

const DELIVERY_COMMIT_RETRY_DELAYS: [Duration; 2] =
    [Duration::from_millis(100), Duration::from_millis(250)];

fn map_store_outcome(err: &JobError, ctx: &'static str, target_id: &str) -> Outcome {
    match err {
        JobError::LeaseLost => Outcome::Done,
        JobError::Db(DbError::Busy { .. } | DbError::LaneClosed) => {
            tracing::warn!(target_id, ctx, %err, "notification store busy; deferring");
            Outcome::Busy
        }
        other => {
            tracing::warn!(
                target_id,
                ctx,
                %other,
                "notification store error; retrying with bound"
            );
            Outcome::Retry {
                code: "STORE_ERROR",
                at: None,
            }
        }
    }
}

impl JobHandler for NotificationDeliverer {
    fn run(&self, job: JobCtx) -> BoxFuture<'static, Outcome> {
        let this = self.clone();
        Box::pin(async move {
            let payload: NotifyJobPayload = match job.payload() {
                Ok(p) => p,
                Err(_) => {
                    return Outcome::Fail {
                        code: PAYLOAD_INVALID,
                    };
                }
            };
            let target_id = payload.target_id;
            let now_ms = this.clock.now_ms();

            // Snapshot NotificationSettings once so URL and token are always consistent.
            let settings = match this.settings.get() {
                Ok(s) => s,
                Err(_) => {
                    return Outcome::Retry {
                        code: "SETTINGS_UNREADABLE",
                        at: Some(now_ms.saturating_add(60_000)),
                    };
                }
            };
            if !settings.enabled {
                return Outcome::Done;
            }

            let batch = match this.store.load_delivery_batch(&target_id, now_ms).await {
                Ok(Some(batch)) => batch,
                Ok(None) => return Outcome::Done,
                Err(err) => {
                    return map_store_outcome(
                        &JobError::Db(err),
                        "load_delivery_batch",
                        &target_id,
                    );
                }
            };
            if !batch.target.enabled || batch.rows.is_empty() {
                return Outcome::Done;
            }

            // Enforce 15s burst pacing even if an event arrived while a prior run was in flight.
            if let Some(last) = batch.target.last_sent_at {
                let earliest = last.0.saturating_add(BURST_COOLDOWN_MS);
                if now_ms < earliest {
                    return match this.store.continue_job_at(job, &target_id, earliest).await {
                        Ok(()) => Outcome::Done,
                        Err(err) => map_store_outcome(&err, "continue_job_at", &target_id),
                    };
                }
            }

            // Host-keyed Rests for ALL ntfy targets; per-target Rests for Discord/webhooks.
            let rest_key = match batch.target.kind {
                NotificationKind::Ntfy => {
                    RestKey::NtfyServer(settings.ntfy_server.trim().to_ascii_lowercase())
                }
                NotificationKind::Discord | NotificationKind::Webhook => {
                    RestKey::Target(target_id.clone())
                }
            };
            if let Some(until) = this.rests.until(&rest_key, now_ms) {
                return match this.store.continue_job_at(job, &target_id, until).await {
                    Ok(()) => Outcome::Done,
                    Err(err) => map_store_outcome(&err, "continue_job_at", &target_id),
                };
            }

            let row_ids: Vec<i64> = batch.rows.iter().map(|r| r.id).collect();
            let decoded: Vec<DecodedOutboxItem> = batch
                .rows
                .iter()
                .map(|r| DecodedOutboxItem {
                    kind: r.event_kind,
                    payload: serde_json::from_str::<NotificationPayload>(&r.payload_json)
                        .unwrap_or_default(),
                })
                .collect();

            match this.deliver_batch(&batch.target, &settings, &decoded).await {
                SendOutcome::Delivered => {
                    this.rests.clear(&rest_key);
                    let mut attempt = 0;
                    loop {
                        match this
                            .store
                            .commit_delivered(
                                job.clone(),
                                &target_id,
                                row_ids.clone(),
                                this.clock.now_ms(),
                            )
                            .await
                        {
                            Ok(()) | Err(JobError::LeaseLost) => return Outcome::Done,
                            Err(JobError::Db(DbError::Busy { .. }))
                                if attempt < DELIVERY_COMMIT_RETRY_DELAYS.len() =>
                            {
                                let delay = DELIVERY_COMMIT_RETRY_DELAYS[attempt];
                                attempt += 1;
                                tracing::warn!(
                                    target_id,
                                    attempt,
                                    "notification delivery commit busy; retrying in place"
                                );
                                tokio::select! {
                                    () = job.token().cancelled() => return Outcome::Busy,
                                    () = tokio::time::sleep(delay) => {}
                                }
                            }
                            Err(err @ JobError::Db(DbError::Busy { .. } | DbError::LaneClosed)) => {
                                return map_store_outcome(&err, "commit_delivered", &target_id);
                            }
                            Err(err) => {
                                tracing::error!(
                                    target_id,
                                    %err,
                                    "notification delivered remotely but commit failed; halting retries to prevent duplicate delivery"
                                );
                                return Outcome::Fail {
                                    code: "DELIVERY_COMMIT_FAILED",
                                };
                            }
                        }
                    }
                }
                SendOutcome::RateLimited { retry_after_secs } => {
                    let until = this
                        .rests
                        .wait(rest_key, this.clock.now_ms(), retry_after_secs);
                    let paused = match this
                        .store
                        .record_failure(
                            &target_id,
                            DeliveryErrorCode::RateLimited,
                            this.clock.now_ms(),
                            false,
                            false,
                        )
                        .await
                    {
                        Ok(paused) => paused,
                        Err(err) => {
                            return map_store_outcome(
                                &JobError::Db(err),
                                "record_failure",
                                &target_id,
                            );
                        }
                    };
                    if paused {
                        return Outcome::Fail {
                            code: "AUTO_DISABLED",
                        };
                    }
                    match this.store.continue_job_at(job, &target_id, until).await {
                        Ok(()) => Outcome::Done,
                        Err(err) => map_store_outcome(&err, "continue_job_at", &target_id),
                    }
                }
                SendOutcome::PayloadRefused => {
                    match this
                        .store
                        .drop_refused_batch(job, &target_id, row_ids, this.clock.now_ms())
                        .await
                    {
                        Ok(()) => Outcome::Done,
                        Err(err) => map_store_outcome(&err, "drop_refused_batch", &target_id),
                    }
                }
                SendOutcome::AuthRefused => {
                    let next_strikes = u32::try_from(batch.target.consecutive_failures)
                        .unwrap_or(u32::MAX)
                        .saturating_add(1);
                    let pause = next_strikes >= AUTH_PAUSE_STRIKES;
                    if let Err(err) = this
                        .store
                        .record_failure(
                            &target_id,
                            DeliveryErrorCode::AuthRefused,
                            this.clock.now_ms(),
                            true,
                            pause,
                        )
                        .await
                    {
                        return map_store_outcome(&JobError::Db(err), "record_failure", &target_id);
                    }
                    Outcome::Fail {
                        code: "AUTH_REFUSED",
                    }
                }
                SendOutcome::Permanent {
                    code,
                    pause_immediately,
                } => {
                    if let Err(err) = this
                        .store
                        .record_failure(
                            &target_id,
                            code,
                            this.clock.now_ms(),
                            true,
                            pause_immediately,
                        )
                        .await
                    {
                        return map_store_outcome(&JobError::Db(err), "record_failure", &target_id);
                    }
                    Outcome::Fail {
                        code: "TARGET_REFUSED",
                    }
                }
                SendOutcome::Transient => {
                    let paused = match this
                        .store
                        .record_failure(
                            &target_id,
                            DeliveryErrorCode::Unreachable,
                            this.clock.now_ms(),
                            false,
                            false,
                        )
                        .await
                    {
                        Ok(paused) => paused,
                        Err(err) => {
                            return map_store_outcome(
                                &JobError::Db(err),
                                "record_failure",
                                &target_id,
                            );
                        }
                    };
                    if paused {
                        return Outcome::Fail {
                            code: "AUTO_DISABLED",
                        };
                    }
                    // For ntfy servers, trip shared host rest so sibling targets defer in <1ms.
                    if matches!(rest_key, RestKey::NtfyServer(_)) {
                        this.rests.wait(rest_key, this.clock.now_ms(), Some(30));
                    }
                    Outcome::Retry {
                        code: "UNREACHABLE",
                        at: None,
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_response_handles_html_redirects_gone_auth_and_rate_limit() {
        let mut html = HeaderMap::new();
        html.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        assert_eq!(
            classify_response(200, &html),
            SendOutcome::Permanent {
                code: DeliveryErrorCode::PageAnswer,
                pause_immediately: false,
            }
        );
        assert_eq!(
            classify_response(401, &html),
            SendOutcome::Permanent {
                code: DeliveryErrorCode::PageAnswer,
                pause_immediately: false,
            }
        );

        let plain = HeaderMap::new();
        assert_eq!(classify_response(204, &plain), SendOutcome::Delivered);
        assert_eq!(
            classify_response(302, &plain),
            SendOutcome::Permanent {
                code: DeliveryErrorCode::AddressWrong,
                pause_immediately: false,
            }
        );
        assert_eq!(
            classify_response(404, &plain),
            SendOutcome::Permanent {
                code: DeliveryErrorCode::EndpointGone,
                pause_immediately: true,
            }
        );
        assert_eq!(
            classify_response(410, &plain),
            SendOutcome::Permanent {
                code: DeliveryErrorCode::EndpointGone,
                pause_immediately: true,
            }
        );
        assert_eq!(classify_response(401, &plain), SendOutcome::AuthRefused);
        assert_eq!(classify_response(400, &plain), SendOutcome::PayloadRefused);
        assert_eq!(classify_response(503, &plain), SendOutcome::Transient);

        let mut rl = HeaderMap::new();
        rl.insert(RETRY_AFTER, HeaderValue::from_static("45"));
        assert_eq!(
            classify_response(429, &rl),
            SendOutcome::RateLimited {
                retry_after_secs: Some(45)
            }
        );
    }

    #[test]
    fn rests_keyed_by_ntfy_server_and_clamps_retry_after() {
        let rests = Rests::new();
        let key = RestKey::NtfyServer("https://ntfy.home.lan".to_owned());
        assert_eq!(rests.until(&key, 1_000), None);
        // Clamp below 5s up to 5s.
        let until = rests.wait(key.clone(), 1_000, Some(1));
        assert_eq!(until, 6_000);
        assert_eq!(rests.until(&key, 5_000), Some(6_000));
        assert_eq!(rests.until(&key, 6_000), None);
        // Clamp above 3600s down to 3600s.
        let until2 = rests.wait(key.clone(), 10_000, Some(99_999));
        assert_eq!(until2, 10_000 + 3_600_000);
        rests.forget_all_ntfy();
        assert_eq!(rests.until(&key, 10_000), None);
    }

    #[test]
    fn map_store_outcome_distinguishes_lease_lost_busy_and_non_busy() {
        assert_eq!(
            map_store_outcome(&JobError::LeaseLost, "ctx", "t1"),
            Outcome::Done
        );
        assert_eq!(
            map_store_outcome(
                &JobError::Db(DbError::Busy {
                    operation: "op".to_owned()
                }),
                "ctx",
                "t1",
            ),
            Outcome::Busy
        );
        assert_eq!(
            map_store_outcome(&JobError::Db(DbError::LaneClosed), "ctx", "t1"),
            Outcome::Busy
        );
        assert_eq!(
            map_store_outcome(&JobError::Payload, "ctx", "t1"),
            Outcome::Retry {
                code: "STORE_ERROR",
                at: None,
            }
        );
        assert_eq!(
            map_store_outcome(
                &JobError::Db(DbError::WriteFailed {
                    operation: "op".to_owned(),
                    cause: "constraint".to_owned(),
                }),
                "ctx",
                "t1",
            ),
            Outcome::Retry {
                code: "STORE_ERROR",
                at: None,
            }
        );
    }
}
