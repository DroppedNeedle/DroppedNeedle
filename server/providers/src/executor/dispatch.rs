//! Provider request dispatch, retries, backoff, cooldowns, and health recording.

use std::{path::Path, sync::Arc, time::Duration};

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::http_client::{url_is_non_lan_literal, url_is_non_public_literal};
use tokio::time::Instant;

use crate::calls::CallOutcome;
use crate::degradation::{IntegrationStatus, record_current};
use crate::error::{PayloadKind, ProviderError, TransportKind};
use crate::health::{self, ServiceHealth};
use crate::limiter::{RateLimiter, Refused, RequestPriority};

use super::{
    Answer, Backoff, DownloadError, FAILURE_COOLDOWN, PeerPolicy, Prepared, Redirects, Reply,
    Request, Spec, USER_COOLDOWN_WAIT, Wire, WireError, standard_classify,
};

/// Failed calls in a row before the provider rests, unless its health
/// entry waits for more.
const FAILURE_RUN: usize = 5;

/// The headers an answer keeps; the rest are dropped at the wire.
const KEPT_HEADERS: [&str; 5] = [
    "content-type",
    "location",
    "retry-after",
    "ratelimit-reset",
    "rate-limit-reset",
];

/// How many tries a call gets and how long it may take, by priority.
struct Budget {
    attempts: u32,
    total: Duration,
}

impl Budget {
    fn for_priority(priority: RequestPriority) -> Self {
        if priority.is_user_facing() {
            Self {
                attempts: 2,
                total: USER_COOLDOWN_WAIT,
            }
        } else {
            Self {
                attempts: 3,
                total: Duration::from_secs(30),
            }
        }
    }
}

/// What one attempt saw besides its outcome, kept when it fails.
#[derive(Default)]
struct Seen {
    /// Body bytes read.
    body_bytes: u64,
    /// Whether the last hop went to a foreign target.
    foreign: bool,
    /// The last answer's status; zero when none came.
    status: u16,
}

impl Seen {
    /// Whether a wait belongs to this row alone: a foreign target's is not
    /// the provider's, and only a 429 or a 503 asks for one, so after any
    /// other answer the wait is our own pick.
    fn own_rest(&self) -> bool {
        self.foreign || !matches!(self.status, 429 | 503)
    }
}

/// Sends one rate row's requests. Built once inside the providers and
/// shared by every caller of that row.
#[derive(Clone)]
pub struct Executor {
    spec: &'static Spec,
    limiter: Arc<RateLimiter>,
    wire: Arc<dyn Wire>,
    health: Arc<ServiceHealth>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for Executor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Executor")
            .field("source", &self.spec.source)
            .finish_non_exhaustive()
    }
}

impl Executor {
    /// An executor for `spec`, pacing through `limiter`.
    #[must_use]
    pub fn new(
        spec: &'static Spec,
        limiter: Arc<RateLimiter>,
        wire: Arc<dyn Wire>,
        health: Arc<ServiceHealth>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            spec,
            limiter,
            wire,
            health,
            clock,
        }
    }

    /// The limiter this executor paces through.
    #[must_use]
    pub fn limiter(&self) -> &RateLimiter {
        &self.limiter
    }

    /// This executor's limiter, wire, health and clock under a different
    /// wire `spec` (for a probe that classifies statuses differently).
    #[must_use]
    pub(crate) fn with_spec(&self, spec: &'static Spec) -> Self {
        Self {
            spec,
            limiter: Arc::clone(&self.limiter),
            wire: Arc::clone(&self.wire),
            health: Arc::clone(&self.health),
            clock: Arc::clone(&self.clock),
        }
    }

    /// Now, in milliseconds, from the clock this executor reads.
    pub(crate) fn now_ms(&self) -> i64 {
        self.clock.now_ms()
    }

    /// Send `request` at `priority`.
    ///
    /// # Errors
    ///
    /// The typed failure of the last attempt, or
    /// [`ProviderError::RateLimited`] at once, with the wait, when a page's
    /// call would not get a request within [`USER_COOLDOWN_WAIT`], or an
    /// image fetch meets a longer cooldown.
    pub async fn send(
        &self,
        request: Request,
        priority: RequestPriority,
    ) -> Result<Reply, ProviderError> {
        // An image fetch is not bounded here: its callers bound the
        // person's wait themselves and keep fetching, so it is turned down
        // only during a long cooldown.
        let cooling = self.limiter.cooling_for();
        if priority == RequestPriority::ImageFetch && cooling > USER_COOLDOWN_WAIT {
            return Err(self.decline(cooling));
        }
        // If a caller drops `send` mid-retry (for instance under an outer
        // timeout) after an attempt already timed out or hit a breaker error,
        // still record that failure on ServiceHealth and the limiter.
        struct PendingFailure<'a> {
            executor: &'a Executor,
            record_on_drop: bool,
        }
        impl Drop for PendingFailure<'_> {
            fn drop(&mut self) {
                if self.record_on_drop {
                    self.executor
                        .health
                        .record_failure(self.executor.spec.health_key, std::time::Instant::now());
                    if self
                        .executor
                        .run_reached(self.executor.limiter.note_failure())
                    {
                        self.executor.limiter.cool_down(FAILURE_COOLDOWN);
                    }
                }
            }
        }
        let mut pending = PendingFailure {
            executor: self,
            record_on_drop: false,
        };
        let budget = Budget::for_priority(priority);
        let mut first_sent: Option<Instant> = None;
        let mut last_error: Option<ProviderError> = None;
        let mut off_host = false;
        let mut attempt = 1;
        loop {
            // A page's request never queues longer than this.
            let within = (priority == RequestPriority::UserInitiated).then_some(USER_COOLDOWN_WAIT);
            let slot = match within {
                Some(within) => self.limiter.acquire_slot_within(priority, within).await,
                None => self
                    .limiter
                    .acquire_slot(priority)
                    .await
                    .map_err(Refused::from),
            };
            let slot = match slot {
                Ok(slot) => slot,
                Err(Refused::TooLong { wait }) => {
                    pending.record_on_drop = false;
                    return Err(match last_error {
                        Some(error) if off_host => self.finish_off_host(error),
                        Some(error) => self.finish(error),
                        None => self.decline(wait),
                    });
                }
                Err(Refused::OverCapacity(_)) => {
                    pending.record_on_drop = false;
                    return Err(ProviderError::Invalid {
                        provider: self.spec.source,
                        reason: "the rate row grants no requests",
                    });
                }
            };
            let sent = *first_sent.get_or_insert_with(Instant::now);
            let (outcome, seen) = self.attempt(&request, priority).await;
            // The slot and the token are never held through a sleep.
            drop(slot);
            let error = match outcome {
                Ok(reply) => {
                    pending.record_on_drop = false;
                    self.limiter.clear_headerless_limits();
                    self.answered(None);
                    return Ok(reply);
                }
                Err(error) => {
                    off_host = seen.foreign;
                    let error = self.cap_wait(error);
                    self.rest_after(&error, seen.own_rest());
                    error
                }
            };
            let wait = if request.idempotent && error.is_retriable() && attempt < budget.attempts {
                let wait = error
                    .retry_after()
                    .unwrap_or_else(|| backoff(attempt))
                    .max(self.limiter.cooling_for());
                (sent.elapsed() + wait < budget.total).then_some(wait)
            } else {
                None
            };
            let Some(wait) = wait else {
                pending.record_on_drop = false;
                return Err(if off_host {
                    self.finish_off_host(error)
                } else {
                    self.finish(error)
                });
            };
            pending.record_on_drop = !off_host && error.trips_breaker();
            last_error = Some(error);
            tokio::time::sleep(wait).await;
            attempt += 1;
        }
    }

    /// Send `request` once at `priority` and write a success's body to `to`
    /// as it arrives, under `cap` bytes and within `deadline`: for a file
    /// too large to hold in memory. Paced, counted, classified and recorded
    /// for service health as [`Executor::send`] does; never retried here, and
    /// no redirect is followed. `cool_down` reads an answer, a refusal
    /// included, for a wait the provider asks for, which rests the row as
    /// its other calls do. Answers the bytes written; after a failure the
    /// caller removes what was written.
    ///
    /// # Errors
    ///
    /// [`DownloadError::Provider`] with the typed failure of the call, or
    /// [`DownloadError::Write`] when the file could not be written.
    pub async fn download(
        &self,
        request: Request,
        priority: RequestPriority,
        to: &Path,
        (cap, deadline): (u64, Duration),
        cool_down: fn(&Reply) -> Option<Duration>,
    ) -> Result<u64, DownloadError> {
        let provider = self.spec.source;
        let Ok(slot) = self.limiter.acquire_slot(priority).await else {
            return Err(DownloadError::Provider(ProviderError::Invalid {
                provider,
                reason: "the rate row grants no requests",
            }));
        };
        let fetched = tokio::time::timeout(
            deadline,
            self.wire.download(
                Prepared {
                    provider,
                    request: &request,
                    url: &request.url,
                    max_body: self.spec.max_body,
                    peer_policy: request.peer_policy,
                },
                to,
                (cap, deadline),
            ),
        )
        .await
        .unwrap_or(Err(WireError::Transport(TransportKind::Timeout)));
        drop(slot);
        let mut seen = Seen::default();
        let outcome = match fetched {
            Err(WireError::Write) => {
                self.limiter.record_call(priority, CallOutcome::Failed, 0);
                return Err(DownloadError::Write);
            }
            Err(error) => Err(wire_failure(provider, error, cap)),
            Ok(got) => {
                let reply = Reply {
                    provider,
                    status: got.status,
                    headers: got
                        .headers
                        .into_iter()
                        .filter(|(name, _)| kept(name))
                        .collect(),
                    body: got.body,
                    peer_public: None,
                };
                seen.body_bytes = got.written.saturating_add(reply.body.len() as u64);
                seen.status = reply.status;
                if let Some(wait) = cool_down(&reply) {
                    self.limiter.cool_down(wait.min(self.spec.retry_after_cap));
                }
                if (300..400).contains(&reply.status) {
                    Err(ProviderError::Redirect {
                        provider,
                        status: reply.status,
                    })
                } else {
                    (self.spec.classify)(&Answer {
                        reply: &reply,
                        now_unix: self.clock.now_unix(),
                    })
                    .and_then(|()| {
                        // A refusal the hook passed back for its headers.
                        if (200..300).contains(&reply.status) {
                            Ok(got.written)
                        } else {
                            standard_classify(&Answer {
                                reply: &reply,
                                now_unix: self.clock.now_unix(),
                            })
                            .map(|()| got.written)
                        }
                    })
                }
            }
        };
        self.limiter
            .record_call(priority, CallOutcome::of(&outcome), seen.body_bytes);
        match outcome {
            Ok(written) => {
                self.limiter.clear_headerless_limits();
                self.answered(None);
                Ok(written)
            }
            Err(error) => {
                let error = self.cap_wait(error);
                self.rest_after(&error, seen.own_rest());
                Err(DownloadError::Provider(self.finish(error)))
            }
        }
    }

    /// Turn down a person's call whose turn is `wait` away, without
    /// sending. A local decline is quiet: it is no failure of the provider.
    fn decline(&self, wait: Duration) -> ProviderError {
        let declined = ProviderError::RateLimited {
            provider: self.spec.source,
            retry_after: Some(wait),
        };
        tracing::debug!(provider = self.spec.source, error = %declined, "provider call declined");
        record_current(self.spec.source, IntegrationStatus::Error, false);
        declined
    }

    /// One attempt, redirects included, inside the spec's deadline, counted
    /// on the row with the body bytes it read.
    async fn attempt(
        &self,
        request: &Request,
        priority: RequestPriority,
    ) -> (Result<Reply, ProviderError>, Seen) {
        let mut seen = Seen::default();
        let deadline = request
            .large
            .map_or(self.spec.timeout, |(_, deadline)| deadline);
        let outcome = tokio::time::timeout(deadline, self.exchange(request, &mut seen))
            .await
            .unwrap_or(Err(ProviderError::Transport {
                provider: self.spec.source,
                kind: TransportKind::Timeout,
            }));
        self.limiter
            .record_call(priority, CallOutcome::of(&outcome), seen.body_bytes);
        (outcome, seen)
    }

    async fn exchange(&self, request: &Request, seen: &mut Seen) -> Result<Reply, ProviderError> {
        let provider = self.spec.source;
        let max_body = match (request.large, request.max_body) {
            (Some((cap, _)), _) => cap,
            (None, Some(cap)) => cap.min(self.spec.max_body),
            (None, None) => self.spec.max_body,
        };
        let mut url = request.url.clone();
        let mut hops = 0;
        let mut peer_policy = request.peer_policy;
        loop {
            if peer_policy == PeerPolicy::PublicOnly && url_is_non_public_literal(&url) {
                return Err(ProviderError::Invalid {
                    provider,
                    reason: "the address is not public",
                });
            }
            if peer_policy == PeerPolicy::LanOnly && url_is_non_lan_literal(&url) {
                return Err(ProviderError::Invalid {
                    provider,
                    reason: "plain http requires a local network address",
                });
            }
            let answer = self
                .wire
                .send(Prepared {
                    provider,
                    request,
                    url: &url,
                    max_body,
                    peer_policy,
                })
                .await;
            let raw = answer.map_err(|error| wire_failure(provider, error, max_body as u64))?;
            seen.body_bytes = seen.body_bytes.saturating_add(raw.body.len() as u64);
            if raw.peer_public == Some(true) {
                peer_policy = PeerPolicy::PublicOnly;
            }
            let reply = Reply {
                provider,
                status: raw.status,
                headers: raw
                    .headers
                    .into_iter()
                    .filter(|(name, _)| kept(name))
                    .collect(),
                body: raw.body,
                peer_public: raw.peer_public,
            };
            if (300..400).contains(&reply.status) {
                match request.redirects {
                    Redirects::Refuse => {
                        return Err(ProviderError::Redirect {
                            provider,
                            status: reply.status,
                        });
                    }
                    Redirects::Return => return Ok(reply),
                    Redirects::Follow(rule) => {
                        let Some(location) = reply
                            .header("location")
                            .and_then(|location| url.join(location).ok())
                        else {
                            return Err(contract(provider, "a redirect without a usable location"));
                        };
                        if hops >= rule.max_hops {
                            return Err(contract(provider, "too many redirects"));
                        }
                        let Some(next) = (rule.next)(&url, &location) else {
                            return Err(ProviderError::Redirect {
                                provider,
                                status: reply.status,
                            });
                        };
                        if (peer_policy == PeerPolicy::PublicOnly
                            && url_is_non_public_literal(&next))
                            || (peer_policy == PeerPolicy::LanOnly && url_is_non_lan_literal(&next))
                        {
                            return Err(ProviderError::Redirect {
                                provider,
                                status: reply.status,
                            });
                        }
                        hops += 1;
                        seen.foreign = (rule.foreign)(&request.url, &next);
                        url = next;
                        continue;
                    }
                }
            }
            let verdict = (self.spec.classify)(&Answer {
                reply: &reply,
                now_unix: self.clock.now_unix(),
            });
            seen.status = reply.status;
            return verdict.map(|()| reply);
        }
    }

    /// Hold every wait the provider asked for to the spec's cap.
    fn cap_wait(&self, error: ProviderError) -> ProviderError {
        let cap = |wait: Option<Duration>| wait.map(|wait| wait.min(self.spec.retry_after_cap));
        match error {
            ProviderError::RateLimited {
                provider,
                retry_after,
            } => ProviderError::RateLimited {
                provider,
                retry_after: cap(retry_after),
            },
            ProviderError::Unavailable {
                provider,
                retry_after,
            } => ProviderError::Unavailable {
                provider,
                retry_after: cap(retry_after),
            },
            other => other,
        }
    }

    /// Rest the row for the wait `error` carries, and the rows resting with
    /// it unless the wait is this row's `own`.
    fn rest_after(&self, error: &ProviderError, own: bool) {
        let Some(delay) = self.cooldown_after(error) else {
            return;
        };
        if own {
            self.limiter.cool_down(delay);
        } else {
            self.limiter.cool_down_shared(delay);
        }
    }

    /// The cooldown one failure sets on the limiter: the wait it names, or
    /// the spec's default for a rate limit that named none.
    fn cooldown_after(&self, error: &ProviderError) -> Option<Duration> {
        if let Some(wait) = error.retry_after() {
            return Some(wait);
        }
        if !matches!(error, ProviderError::RateLimited { .. }) {
            return None;
        }
        Some(match self.spec.retry_after_default {
            Backoff::Fixed(wait) => wait,
            Backoff::Exponential { base, max } => {
                let run = self.limiter.note_headerless_limit();
                let doubled = base.saturating_mul(1u32 << run.saturating_sub(1).min(10));
                doubled.min(max).mul_f64(0.5 + 0.5 * unit_random())
            }
            Backoff::ExponentialAtLeast { base, max } => {
                let run = self.limiter.note_headerless_limit();
                let doubled = base.saturating_mul(1u32 << run.saturating_sub(1).min(10));
                doubled.mul_f64(1.0 + unit_random()).min(max)
            }
        })
    }

    /// Whether a run of `run` failed calls rests the provider: five, or
    /// more where its health entry waits for more.
    fn run_reached(&self, run: u32) -> bool {
        let threshold = health::threshold(self.spec.health_key)
            .unwrap_or(FAILURE_RUN)
            .max(FAILURE_RUN);
        usize::try_from(run).unwrap_or(usize::MAX) >= threshold
    }

    /// Whether the provider is resting after a run of failed calls (an
    /// outage), rather than after a wait it asked for.
    #[must_use]
    pub fn resting_after_failures(&self) -> bool {
        !self.limiter.cooling_for().is_zero() && self.run_reached(self.limiter.failure_run())
    }

    /// Record a call the provider answered without a failure that counts
    /// against it.
    fn answered(&self, error: Option<&ProviderError>) {
        self.health.record_success(self.spec.health_key);
        self.limiter.note_answer();
        if let Some(error) = error {
            tracing::debug!(provider = self.spec.source, %error, "provider call refused");
        }
    }

    /// Hand back the last error of a call whose last hop went to a foreign
    /// target: a failure there is logged but recorded nothing against this
    /// provider; anything else is finished as usual.
    fn finish_off_host(&self, error: ProviderError) -> ProviderError {
        if !error.trips_breaker() {
            return self.finish(error);
        }
        tracing::warn!(provider = self.spec.source, %error, "provider redirect target failed");
        error
    }

    /// Record the final failure once, and hand it back.
    fn finish(&self, error: ProviderError) -> ProviderError {
        let provider = self.spec.source;
        if error.trips_breaker() {
            self.health
                .record_failure(self.spec.health_key, std::time::Instant::now());
            if self.run_reached(self.limiter.note_failure()) {
                self.limiter.cool_down(FAILURE_COOLDOWN);
            }
            tracing::warn!(provider, %error, "provider call failed");
        } else {
            self.answered(Some(&error));
        }
        if error.trips_breaker()
            || matches!(
                error,
                ProviderError::Payload { .. } | ProviderError::Disabled { .. }
            )
        {
            record_current(provider, IntegrationStatus::Error, error.is_deterministic());
        }
        error
    }
}

/// A wire failure as the provider failure it reads as: a body over
/// `max_body`, or no usable answer.
fn wire_failure(provider: &'static str, error: WireError, max_body: u64) -> ProviderError {
    match error {
        WireError::Transport(kind) => ProviderError::Transport { provider, kind },
        WireError::TooLarge => ProviderError::Payload {
            provider,
            kind: PayloadKind::TooLarge,
            message: format!("larger than {max_body} bytes"),
        },
        WireError::Refused(reason) => ProviderError::Invalid { provider, reason },
        // Only a download writes a file, and it reads this variant itself.
        WireError::Write => ProviderError::Transport {
            provider,
            kind: TransportKind::Other,
        },
    }
}

fn contract(provider: &'static str, message: &str) -> ProviderError {
    ProviderError::Payload {
        provider,
        kind: PayloadKind::Contract,
        message: message.to_owned(),
    }
}

fn kept(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    KEPT_HEADERS.contains(&name.as_str()) || name.starts_with("x-ratelimit-")
}

/// Wait before attempt `attempt + 1`: half a second doubling, at most five
/// seconds, with jitter between half and one and a half times.
fn backoff(attempt: u32) -> Duration {
    let base = Duration::from_millis(500).saturating_mul(1u32 << attempt.saturating_sub(1).min(4));
    base.min(Duration::from_secs(5))
        .mul_f64(0.5 + unit_random())
}

/// A random number in `[0, 1)`; one half when the system has none to give.
fn unit_random() -> f64 {
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_err() {
        return 0.5;
    }
    (u64::from_le_bytes(bytes) >> 11) as f64 / (1u64 << 53) as f64
}
