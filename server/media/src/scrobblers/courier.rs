//! Delivery of counted plays and Now Playing to admin-listed scrobble
//! servers: one durable `scrobble.server` job per link, its in-memory rests,
//! and the third Now Playing lane.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use serde::{Deserialize, Serialize};

use droppedneedle_auth::times::ms_to_secs;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::jobs::BoxFuture;
use droppedneedle_kernel::jobs::queue::{JobCtx, JobHandler, KindSpec, Outcome, PAYLOAD_INVALID};

use crate::playback::forwarding::{
    BACKOFF_CAP, CREDENTIAL_REFUSED, FORWARDING_OFF, NOT_LINKED, RATE_LIMITED, SERVICE_UNAVAILABLE,
    STORE_FAILED, WINDOW_SECS, metadata, step,
};
use crate::playback::ports::ReportTrack;
use crate::playback::scrobble_models::{Listen, SubmitListens};

use super::client::{ScrobblerClient, SubmitAnswer};
use super::models::ScrobblerProblem;
use super::store::{BATCH_LIMIT, JobSnapshot, ScrobblerStore};

/// The server row is gone.
pub const SERVER_GONE: &str = "SERVER_GONE";
/// The admin switched the server off.
pub const SERVER_OFF: &str = "SERVER_OFF";
/// One job claim's soft time budget.
const SOFT_BUDGET: Duration = Duration::from_secs(8);
/// How long a Now Playing fan-out may take.
const NOW_PLAYING_CAP: Duration = Duration::from_secs(5);

/// A scrobble job's payload: one link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerJobPayload {
    /// The admin-listed server.
    pub scrobbler_id: String,
    /// The person whose link it is.
    pub user_id: String,
}

/// In-memory rests per `(scrobbler id, base url)`: a failed server is not
/// dialled until its ladder wait passes, shared by jobs and Now Playing.
#[derive(Default)]
pub struct Rests {
    inner: Mutex<HashMap<(String, String), Rest>>,
}

#[derive(Debug, Clone, Copy)]
struct Rest {
    until_ms: i64,
    step: u32,
}

impl Rests {
    /// No server resting.
    pub fn new() -> Self {
        Self::default()
    }

    /// When `(scrobbler_id, base_url)` is next allowed to be dialled, if it
    /// is still resting.
    pub(super) fn until(&self, scrobbler_id: &str, base_url: &str, now_ms: i64) -> Option<i64> {
        let rests = self.inner.lock().ok()?;
        rests
            .get(&(scrobbler_id.to_owned(), base_url.to_owned()))
            .filter(|rest| rest.until_ms > now_ms)
            .map(|rest| rest.until_ms)
    }

    /// Record a wait-class failure and return the next allowed dial time:
    /// the ladder from 60 seconds doubling to an hour, or the server's
    /// `retry_after` when longer, capped at an hour.
    pub(super) fn wait(
        &self,
        scrobbler_id: &str,
        base_url: &str,
        now_ms: i64,
        retry_after: Option<u64>,
    ) -> i64 {
        let mut rests = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let rest = rests
            .entry((scrobbler_id.to_owned(), base_url.to_owned()))
            .or_insert(Rest {
                until_ms: 0,
                step: 0,
            });
        rest.step = rest.step.saturating_add(1);
        let ladder = step(rest.step);
        let asked = retry_after
            .map(|seconds| Duration::from_secs(seconds.min(3_600)))
            .unwrap_or(Duration::ZERO);
        let delay = ladder.max(asked).min(BACKOFF_CAP);
        let until = now_ms.saturating_add(i64::try_from(delay.as_millis()).unwrap_or(i64::MAX));
        rest.until_ms = until;
        until
    }

    /// Clear a server's rest after a delivered answer.
    pub(super) fn clear(&self, scrobbler_id: &str, base_url: &str) {
        if let Ok(mut rests) = self.inner.lock() {
            rests.remove(&(scrobbler_id.to_owned(), base_url.to_owned()));
        }
    }

    /// Forget every rest of a server, after an address change or delete.
    pub fn forget(&self, scrobbler_id: &str) {
        if let Ok(mut rests) = self.inner.lock() {
            rests.retain(|(id, _), _| id != scrobbler_id);
        }
    }
}

/// Sends plays to admin-listed scrobble servers: the job handler and the
/// Now Playing lane share the client, store and rests.
pub struct ServerCourier {
    client: ScrobblerClient,
    store: Arc<ScrobblerStore>,
    rests: Rests,
    clock: Arc<dyn Clock>,
}

impl ServerCourier {
    /// Build the courier over `client`, `store` and `clock`.
    pub fn new(
        client: ScrobblerClient,
        store: Arc<ScrobblerStore>,
        clock: Arc<dyn Clock>,
    ) -> Arc<Self> {
        Arc::new(Self {
            client,
            store,
            rests: Rests::new(),
            clock,
        })
    }

    /// The scrobble job kind's specs and handler.
    pub fn handlers(courier: &Arc<Self>) -> Vec<(KindSpec, Arc<dyn JobHandler>)> {
        vec![(
            super::SPEC,
            Arc::new(ServerJobs {
                courier: courier.clone(),
            }),
        )]
    }

    /// Forget a server's rest after an admin edit or delete.
    pub fn forget_rests(&self, scrobbler_id: &str) {
        self.rests.forget(scrobbler_id);
    }

    async fn finish_continue(&self, job: JobCtx, payload: ServerJobPayload) -> Outcome {
        match self.store.continue_job(job, payload).await {
            Ok(()) => Outcome::Done,
            Err(error) if error.is_busy() => Outcome::Busy,
            Err(error) => {
                tracing::warn!(%error, "a scrobble server job could not queue its next batch");
                retry(STORE_FAILED, None)
            }
        }
    }

    async fn run_job(&self, job: JobCtx) -> Outcome {
        let Ok(payload) = job.payload::<ServerJobPayload>() else {
            return fail(PAYLOAD_INVALID);
        };
        if payload.scrobbler_id.is_empty() || payload.user_id.is_empty() {
            return fail(PAYLOAD_INVALID);
        }
        let scrobbler_id = payload.scrobbler_id.clone();
        let user_id = payload.user_id.clone();
        let snapshot = match self.store.job_snapshot(&user_id, &scrobbler_id).await {
            Ok(snapshot) => snapshot,
            Err(error) => return store_failed(&error),
        };
        let (base_url, sealed_token, rows) = match snapshot {
            JobSnapshot::ServerGone => return fail(SERVER_GONE),
            JobSnapshot::ServerOff => return fail(SERVER_OFF),
            JobSnapshot::NotLinked => return fail(NOT_LINKED),
            JobSnapshot::ForwardingOff => return fail(FORWARDING_OFF),
            JobSnapshot::Ready {
                base_url,
                sealed_token,
                rows,
            } => (base_url, sealed_token, rows),
        };
        let Some(token) = self.store.open_token(&sealed_token) else {
            let now = self.clock.now_ms();
            if let Err(error) = self
                .store
                .drop_token(
                    &user_id,
                    &scrobbler_id,
                    &sealed_token,
                    ScrobblerProblem::TokenUnreadable,
                    now,
                )
                .await
            {
                return store_failed(&error);
            }
            return fail(CREDENTIAL_REFUSED);
        };
        let full = rows.len() == BATCH_LIMIT;
        let now_ms = self.clock.now_ms();
        let cutoff_ms = now_ms.saturating_sub(WINDOW_SECS.saturating_mul(1000));
        let mut prune = false;
        let mut gone = Vec::new();
        let mut valid = Vec::new();
        for row in rows {
            let expired = row.played_at.0 < cutoff_ms;
            let missing = row.play_exists.is_none();
            if expired || missing {
                prune = true;
            }
            if missing {
                gone.push((row.played_at.0, row.play_id.clone()));
            }
            if !expired && !missing {
                valid.push(row);
            }
        }
        if prune {
            if let Err(error) = self
                .store
                .prune_rows(&user_id, &scrobbler_id, cutoff_ms, &gone)
                .await
            {
                return store_failed(&error);
            }
        }
        if valid.is_empty() {
            if full {
                return self.finish_continue(job, payload).await;
            }
            return Outcome::Done;
        }
        let now_ms = self.clock.now_ms();
        if let Some(until) = self.rests.until(&scrobbler_id, &base_url, now_ms) {
            return retry(SERVICE_UNAVAILABLE, Some(until));
        }
        let total = valid.len();
        let mut processed = 0usize;
        let mut stopped = false;
        let started = Instant::now();
        for row in valid {
            if job.token().is_cancelled() {
                stopped = true;
                break;
            }
            if started.elapsed() >= SOFT_BUDGET {
                stopped = true;
                break;
            }
            let Some(track_name) = row.track_name.as_deref() else {
                continue;
            };
            let body = SubmitListens {
                listen_type: "single",
                payload: vec![Listen {
                    listened_at: Some(ms_to_secs(row.played_at.0)),
                    track_metadata: metadata(
                        row.artist_name.as_deref().unwrap_or_default(),
                        track_name,
                        row.album_name.as_deref(),
                        row.duration_ms.unwrap_or(0),
                        row.recording_mbid.as_deref(),
                    ),
                }],
            };
            let Ok(body) = serde_json::to_vec(&body) else {
                return fail(crate::playback::forwarding::LISTEN_REFUSED);
            };
            let answer = tokio::select! {
                _ = job.token().cancelled() => {
                    stopped = true;
                    break;
                }
                answer = self.client.submit(&base_url, &token, &body) => answer,
            };
            processed += 1;
            let now = self.clock.now_ms();
            match answer {
                SubmitAnswer::Delivered => {
                    if let Err(error) = self
                        .store
                        .record_delivered(
                            &user_id,
                            &scrobbler_id,
                            row.played_at.0,
                            &row.play_id,
                            &sealed_token,
                            now,
                        )
                        .await
                    {
                        return store_failed(&error);
                    }
                    self.rests.clear(&scrobbler_id, &base_url);
                }
                SubmitAnswer::PageAnswer => {
                    if let Err(error) = self
                        .store
                        .record_problem(
                            &user_id,
                            &scrobbler_id,
                            ScrobblerProblem::PageAnswer,
                            now,
                            &sealed_token,
                        )
                        .await
                    {
                        return store_failed(&error);
                    }
                    let until = self.rests.wait(&scrobbler_id, &base_url, now, None);
                    return retry(SERVICE_UNAVAILABLE, Some(until));
                }
                SubmitAnswer::AddressWrong => {
                    if let Err(error) = self
                        .store
                        .record_problem(
                            &user_id,
                            &scrobbler_id,
                            ScrobblerProblem::AddressWrong,
                            now,
                            &sealed_token,
                        )
                        .await
                    {
                        return store_failed(&error);
                    }
                    let until = self.rests.wait(&scrobbler_id, &base_url, now, None);
                    return retry(SERVICE_UNAVAILABLE, Some(until));
                }
                SubmitAnswer::Unreachable => {
                    if let Err(error) = self
                        .store
                        .record_problem(
                            &user_id,
                            &scrobbler_id,
                            ScrobblerProblem::Unreachable,
                            now,
                            &sealed_token,
                        )
                        .await
                    {
                        return store_failed(&error);
                    }
                    let until = self.rests.wait(&scrobbler_id, &base_url, now, None);
                    return retry(SERVICE_UNAVAILABLE, Some(until));
                }
                SubmitAnswer::RateLimited { retry_after } => {
                    if let Err(error) = self
                        .store
                        .record_problem(
                            &user_id,
                            &scrobbler_id,
                            ScrobblerProblem::RateLimited,
                            now,
                            &sealed_token,
                        )
                        .await
                    {
                        return store_failed(&error);
                    }
                    let until = self.rests.wait(&scrobbler_id, &base_url, now, retry_after);
                    return retry(RATE_LIMITED, Some(until));
                }
                SubmitAnswer::TokenRefused => {
                    if let Err(error) = self
                        .store
                        .drop_token(
                            &user_id,
                            &scrobbler_id,
                            &sealed_token,
                            ScrobblerProblem::TokenRefused,
                            now,
                        )
                        .await
                    {
                        return store_failed(&error);
                    }
                    return fail(CREDENTIAL_REFUSED);
                }
                SubmitAnswer::ListenRefused => {
                    if let Err(error) = self
                        .store
                        .record_listen_refused(
                            &user_id,
                            &scrobbler_id,
                            row.played_at.0,
                            &row.play_id,
                            &sealed_token,
                            now,
                        )
                        .await
                    {
                        return store_failed(&error);
                    }
                }
            }
        }
        let remaining = total.saturating_sub(processed);
        if full || stopped || remaining > 0 {
            self.finish_continue(
                job,
                ServerJobPayload {
                    scrobbler_id,
                    user_id,
                },
            )
            .await
        } else {
            Outcome::Done
        }
    }

    /// Send one Now Playing report once to every active server link, in
    /// parallel, skipping resting servers and never retrying.
    pub(crate) async fn now_playing(&self, user_id: &str, track: &ReportTrack) {
        let links = match self.store.active_links(user_id).await {
            Ok(links) => links,
            Err(error) => {
                tracing::debug!(%error, "scrobble servers Now Playing read failed");
                return;
            }
        };
        let now_ms = self.clock.now_ms();
        let mut sends = Vec::new();
        for link in links {
            if self
                .rests
                .until(&link.scrobbler_id, &link.base_url, now_ms)
                .is_some()
            {
                continue;
            }
            let Some(token) = self.store.open_token(&link.token_sealed) else {
                continue;
            };
            let body = SubmitListens {
                listen_type: "playing_now",
                payload: vec![Listen {
                    listened_at: None,
                    track_metadata: metadata(
                        &track.artist_name,
                        &track.track_name,
                        track.album_name.as_deref(),
                        track.duration_ms,
                        track.mbid.as_deref(),
                    ),
                }],
            };
            let Ok(body) = serde_json::to_vec(&body) else {
                continue;
            };
            let client = self.client.clone();
            sends.push(async move {
                let answer = client.now_playing(&link.base_url, &token, &body).await;
                (link, answer)
            });
        }
        if sends.is_empty() {
            return;
        }
        let Ok(results) = tokio::time::timeout(NOW_PLAYING_CAP, join_all(sends)).await else {
            tracing::debug!("scrobble servers Now Playing timed out");
            return;
        };
        let now_ms = self.clock.now_ms();
        for (link, answer) in results {
            match answer {
                SubmitAnswer::Delivered => self.rests.clear(&link.scrobbler_id, &link.base_url),
                SubmitAnswer::PageAnswer
                | SubmitAnswer::AddressWrong
                | SubmitAnswer::Unreachable => {
                    self.rests
                        .wait(&link.scrobbler_id, &link.base_url, now_ms, None);
                }
                SubmitAnswer::RateLimited { retry_after } => {
                    self.rests
                        .wait(&link.scrobbler_id, &link.base_url, now_ms, retry_after);
                }
                SubmitAnswer::TokenRefused | SubmitAnswer::ListenRefused => {
                    tracing::debug!(
                        scrobbler_id = link.scrobbler_id,
                        "scrobble servers Now Playing was not taken"
                    );
                }
            }
        }
    }
}

/// The `scrobble.server` job handler.
pub struct ServerJobs {
    courier: Arc<ServerCourier>,
}

impl JobHandler for ServerJobs {
    fn run(&self, job: JobCtx) -> BoxFuture<'static, Outcome> {
        let courier = self.courier.clone();
        Box::pin(async move {
            let outcome = courier.run_job(job).await;
            if let Outcome::Fail { code } = outcome {
                tracing::info!(kind = "scrobble.server", code, "scrobble not sent");
            }
            outcome
        })
    }
}

fn fail(code: &'static str) -> Outcome {
    Outcome::Fail { code }
}

fn retry(code: &'static str, at: Option<i64>) -> Outcome {
    Outcome::Retry { code, at }
}

fn store_failed(error: &DbError) -> Outcome {
    if matches!(error, DbError::Busy { .. }) {
        return Outcome::Busy;
    }
    tracing::warn!(%error, "scrobble server job could not read or write its store");
    retry(STORE_FAILED, None)
}
