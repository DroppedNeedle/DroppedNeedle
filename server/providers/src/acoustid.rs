//! AcoustID fingerprint-lookup client. Library identification posts
//! compressed Chromaprint fingerprints to the AcoustID web service (see
//! <https://acoustid.org/webservice>) through
//! [`AcoustIdClient::lookup_batch`], up to twenty per request.
//!
//! Every request goes through the one AcoustID [`Executor`], at the
//! `acoustid` row of the rate table (3 a second): identification, imports
//! and Library Management share it. The API key is passed to every call
//! and never stored on the client, mirroring v2's per-call key provider:
//! a settings change applies without a restart.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::RequestPriority;
use crate::degradation::{IntegrationStatus, record_current};
use crate::error::{MAX_RETRY_AFTER, ProviderError};
use crate::executor::{Answer, Backoff, Executor, Request, Spec, Url, standard_classify};

mod models;

use models::Envelope;
pub use models::{
    BatchAnswer, BatchArtist, BatchEntry, BatchIndex, BatchRecording, BatchRelease, BatchResult,
};

/// Default AcoustID host. Tests point the client at a scripted fake instead.
pub const DEFAULT_BASE_URL: &str = "https://api.acoustid.org";
/// The provider name errors carry, and the AcoustID rate row.
pub const SOURCE: &str = "acoustid";
/// Largest AcoustID answer read. A batch of [`MAX_BATCH`] fingerprints
/// lists every release of every match, which can pass 4 MiB.
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// AcoustID on the wire. A 4xx whose body names error code 4 (bad
/// application key), code 6 (bad user key) or code 21 (missing user key)
/// is [`ProviderError::Unauthorized`], and the only ways to get one. Code 14,
/// too many requests, is a 429 and rests the client the same way. Any
/// other 4xx that names an AcoustID error code passes through, so the
/// batch request can read the code; one that names none is
/// [`ProviderError::BadRequest`], a bare 401 included. A 200 whose
/// `status` is not `ok` is [`ProviderError::Unavailable`]. A 429 that
/// names no wait rests a minute ("the historical 60s window"). The error
/// body was seen on 2026-10-15 per `server/tests/fixtures/acoustid/README.md`.
pub static SPEC: Spec = Spec {
    source: SOURCE,
    health_key: SOURCE,
    timeout: Duration::from_secs(15),
    max_body: MAX_BODY_BYTES,
    retry_after_default: Backoff::Fixed(Duration::from_secs(60)),
    retry_after_cap: MAX_RETRY_AFTER,
    classify,
};

/// AcoustID's error code for a client over its request rate.
const TOO_MANY_REQUESTS: i64 = 14;
/// AcoustID's error code for an invalid user key
/// (`ERROR_INVALID_USER_APIKEY = 6` in AcoustID's webservice error table,
/// verified against AcoustID's documented error codes and live wire
/// response `"invalid user API key"` on 2026-11-25). Final, like a refused
/// application key.
const INVALID_USER_KEY: i64 = 6;
/// AcoustID's error code for a lookup without the user's own key, which
/// it refuses from 2027-01-01 (AcoustID's announcement of 2026-11-19, as
/// its maintainer described it in DroppedNeedle#857; not yet seen on the
/// wire). Final, like a refused key.
const USER_KEY_NEEDED: i64 = 21;
/// AcoustID's error code for a print it cannot read. Probed on 2026-11-01
/// against api.acoustid.org: a batch whose only print is garbage answers 400
/// with this code; with a readable print beside it, the garbage one is left
/// out of a 200 and the other keeps its own index.
const INVALID_FINGERPRINT: i64 = 3;

/// The AcoustID hook over the standard rules.
pub fn classify(answer: &Answer<'_>) -> Result<(), ProviderError> {
    let status = answer.reply.status();
    let decoded = || answer.reply.json::<Envelope>().ok();
    if (400..500).contains(&status) && status != 429 {
        return match decoded().and_then(|envelope| envelope.error?.code) {
            Some(4 | INVALID_USER_KEY | USER_KEY_NEEDED) => {
                Err(ProviderError::Unauthorized { provider: SOURCE })
            }
            Some(TOO_MANY_REQUESTS) => Err(ProviderError::RateLimited {
                provider: SOURCE,
                retry_after: answer.retry_after(),
            }),
            Some(_) => Ok(()),
            None => Err(ProviderError::BadRequest {
                provider: SOURCE,
                status,
            }),
        };
    }
    if status == 200
        && let Some(said) = decoded().and_then(|envelope| envelope.status)
        && said != "ok"
    {
        return Err(ProviderError::Unavailable {
            provider: SOURCE,
            retry_after: None,
        });
    }
    standard_classify(answer)
}

/// AcoustID lookup client over the AcoustID executor. Built once with the
/// providers; cheap to clone.
#[derive(Debug, Clone)]
pub struct AcoustIdClient {
    executor: Executor,
    base: Option<Url>,
}

impl AcoustIdClient {
    /// The client sending through `executor` to the API root at `base_url`.
    #[must_use]
    pub fn new(executor: Executor, base_url: &str) -> Self {
        let base = Url::parse(base_url.trim())
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https") && !url.cannot_be_a_base());
        if base.is_none() {
            tracing::error!("the AcoustID address is not an http or https URL");
        }
        Self { executor, base }
    }

    /// Look many fingerprints up, up to [`MAX_BATCH`] per request
    /// (`batch=1`, AcoustID's limit). Every recording above
    /// [`BATCH_MIN_SCORE`] is kept, with the releases AcoustID lists for
    /// it, keyed by the query's index. One fingerprint often maps to
    /// several duplicate MusicBrainz recordings (single and album
    /// versions), so keeping only the best would read as "unsupported"
    /// for the others (Lidarr keeps them all the same way).
    ///
    /// All or nothing: a request that went unanswered fails the lookup, so
    /// nothing is worked out from part of the files. A print AcoustID cannot
    /// read is steady, not an outage: it is absent, like a file that could
    /// not be printed. An empty or refused key answers nothing heard, and an
    /// empty key never touches the wire.
    ///
    /// # Errors
    ///
    /// Why a request went unanswered.
    pub async fn lookup_batch(
        &self,
        api_key: &str,
        user_key: &str,
        queries: &[BatchQuery<'_>],
        priority: RequestPriority,
    ) -> Result<BatchLookupOutcome, Unanswered> {
        if api_key.is_empty() {
            return Ok(BatchLookupOutcome::NoKey);
        }
        let mut found = std::collections::HashMap::new();
        for (chunk_index, chunk) in queries.chunks(MAX_BATCH).enumerate() {
            let offset = chunk_index * MAX_BATCH;
            let entries = match self
                .lookup_batch_request(api_key, user_key, chunk, priority)
                .await
            {
                BatchOutcome::Answered(entries) => entries,
                BatchOutcome::NoKey => return Ok(BatchLookupOutcome::NoKey),
                BatchOutcome::KeyRefused => return Ok(BatchLookupOutcome::KeyRefused),
                BatchOutcome::Unavailable(Unanswered::Code(INVALID_FINGERPRINT)) => continue,
                BatchOutcome::Unavailable(why) => return Err(why),
            };
            for (index, results) in entries {
                if index < chunk.len() {
                    found.insert(offset + index, fold_batch(&results));
                }
            }
        }
        Ok(BatchLookupOutcome::Answered(found))
    }

    /// Whether AcoustID is resting after a run of failed calls: a lookup
    /// now would not be sent.
    #[must_use]
    pub fn resting_after_failures(&self) -> bool {
        self.executor.resting_after_failures()
    }

    /// One batch request of at most [`MAX_BATCH`] prints (any past that
    /// are left out). An empty key never touches the wire. `user_key`, the
    /// person's own AcoustID key, goes beside the application key as
    /// `user` when set: AcoustID needs it for lookups from 2027-01-01.
    pub async fn lookup_batch_request(
        &self,
        api_key: &str,
        user_key: &str,
        queries: &[BatchQuery<'_>],
        priority: RequestPriority,
    ) -> BatchOutcome {
        if api_key.is_empty() {
            return BatchOutcome::NoKey;
        }
        let queries = &queries[..queries.len().min(MAX_BATCH)];
        let mut form: Vec<(String, String)> = vec![
            ("client".to_owned(), api_key.to_owned()),
            ("batch".to_owned(), "1".to_owned()),
            ("meta".to_owned(), BATCH_META.to_owned()),
        ];
        if !user_key.is_empty() {
            form.push(("user".to_owned(), user_key.to_owned()));
        }
        for (index, query) in queries.iter().enumerate() {
            form.push((format!("duration.{index}"), query.duration_secs.to_string()));
            form.push((format!("fingerprint.{index}"), query.fingerprint.to_owned()));
        }
        let reply = match self.lookup_request(form) {
            Ok(request) => self.executor.send(request, priority).await,
            Err(error) => Err(error),
        };
        let reply = match reply {
            Ok(reply) => reply,
            Err(error) => return BatchOutcome::from_error(&error),
        };
        // A 4xx naming an AcoustID error code other than a refused key:
        // the request was not served, and asking later may be.
        if !(200..300).contains(&reply.status()) {
            let code = reply
                .json::<Envelope>()
                .ok()
                .and_then(|envelope| envelope.error?.code);
            tracing::info!(
                provider = SOURCE,
                status = reply.status(),
                code,
                "AcoustID did not serve the lookup"
            );
            return BatchOutcome::Unavailable(code.map_or(Unanswered::Failed, Unanswered::Code));
        }
        match reply.json::<BatchAnswer>().inspect_err(|_| note_shape()) {
            Ok(answer) => BatchOutcome::Answered(
                answer
                    .fingerprints
                    .into_iter()
                    .filter_map(|entry| {
                        Some((entry.index.value()?, entry.results.unwrap_or_default()))
                    })
                    .collect(),
            ),
            Err(error) => BatchOutcome::from_error(&error),
        }
    }

    /// A lookup POST. It only reads, so sending it twice is safe.
    fn lookup_request(&self, form: Vec<(String, String)>) -> Result<Request, ProviderError> {
        let unusable = || ProviderError::Invalid {
            provider: SOURCE,
            reason: "the AcoustID address is not usable",
        };
        let base = self.base.as_ref().ok_or_else(unusable)?;
        Ok(Request::post_form(base, &["v2", "lookup"], form)
            .map_err(|_| unusable())?
            .idempotent(true))
    }
}

/// An answer without the expected shape: the service answered, so it is
/// noted for the request but never counted as an outage. The decoder's
/// account is not logged: it can quote the body.
fn note_shape() {
    tracing::debug!(provider = SOURCE, "AcoustID answer had no usable shape");
    record_current(SOURCE, IntegrationStatus::Error, true);
}

/// Fingerprints per batch request: the AcoustID server's limit.
pub const MAX_BATCH: usize = 20;
/// Batch results keep every recording scoring above this (Lidarr).
pub const BATCH_MIN_SCORE: f64 = 0.5;
/// Batch lookups ask for recordings (id, title, artists) and release ids:
/// compact answers carrying both candidate ids and heard-track triage evidence.
pub const BATCH_META: &str = "recordings releaseids";

/// Best AcoustID match summary carried for human triage on fingerprint holds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AcoustIdEvidence {
    pub recording_id: String,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub score: f64,
}

/// One MusicBrainz recording heard by AcoustID, paired with the highest
/// parent result score it appeared under and any metadata AcoustID returned.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchMatchedRecording {
    /// Recording MBID, lowercase.
    pub id: String,
    /// Highest AcoustID match score among results carrying this recording.
    pub score: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artists: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    /// Release MBIDs AcoustID listed for this recording, lowercase, deduplicated.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub release_ids: Vec<String>,
}

/// One fingerprint to look up.
#[derive(Debug, Clone, Copy)]
pub struct BatchQuery<'a> {
    pub fingerprint: &'a str,
    pub duration_secs: u64,
}

/// What AcoustID heard in one fingerprint.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BatchMatch {
    /// Recording MBIDs, lowercase, deduplicated, best result first.
    pub recording_ids: Vec<String>,
    /// Release MBIDs those recordings appear on, lowercase, deduplicated.
    pub release_ids: Vec<String>,
    /// Highest-scoring match summary above [`BATCH_MIN_SCORE`], for held-file triage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_evidence: Option<AcoustIdEvidence>,
    /// Per-recording details with scores, sorted highest score first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recordings: Vec<BatchMatchedRecording>,
}

/// Outcome of [`AcoustIdClient::lookup_batch`]: keeps a real AcoustID answer
/// distinct from a missing or refused API key so callers never cache-poison.
#[derive(Debug, Clone, PartialEq)]
pub enum BatchLookupOutcome {
    /// AcoustID answered the lookup; keys are query indices that AcoustID
    /// explicitly included in its response.
    Answered(std::collections::HashMap<usize, BatchMatch>),
    /// No application API key was given, so nothing was sent.
    NoKey,
    /// AcoustID refused the application or user key.
    KeyRefused,
}

impl BatchLookupOutcome {
    /// The answered matches, or an empty map when no key was set or it was
    /// refused.
    #[must_use]
    pub fn into_matches(self) -> std::collections::HashMap<usize, BatchMatch> {
        match self {
            Self::Answered(found) => found,
            Self::NoKey | Self::KeyRefused => std::collections::HashMap::new(),
        }
    }
}

/// One batch request's outcome.
#[derive(Debug, Clone, PartialEq)]
pub enum BatchOutcome {
    /// AcoustID answered: each query index of the request with its
    /// results, in AcoustID's order. An index it left out is not a "no
    /// match".
    Answered(Vec<(usize, Vec<BatchResult>)>),
    /// No key was given, so nothing was sent.
    NoKey,
    /// AcoustID refused the application key (error code 4), refused the
    /// user key (code 6), or requires a user key (code 21).
    KeyRefused,
    /// No usable answer now; asking later may get one.
    Unavailable(Unanswered),
}

/// Why a batch request got no usable answer. The executor already rests
/// AcoustID for any wait it asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unanswered {
    /// A 429, or the rate limiter held the request back.
    Paused,
    /// AcoustID named an error code other than a refused key.
    Code(i64),
    /// Anything else: no answer, a redirect, a 4xx without a code, a 5xx,
    /// or an answer that did not decode.
    Failed,
}

impl BatchOutcome {
    /// What a failed request means: only a refused key is final; anything
    /// else waits. Logged by HTTP status alone, never the error's text.
    fn from_error(error: &ProviderError) -> Self {
        let status = match error {
            ProviderError::Forbidden { .. } => Some(403),
            ProviderError::NotFound { .. } => Some(404),
            ProviderError::RateLimited { .. } => Some(429),
            ProviderError::BadRequest { status, .. }
            | ProviderError::Redirect { status, .. }
            | ProviderError::Server { status, .. } => Some(*status),
            _ => None,
        };
        let outcome = match error {
            ProviderError::Unauthorized { .. } => return Self::KeyRefused,
            ProviderError::RateLimited { .. } => Self::Unavailable(Unanswered::Paused),
            _ => Self::Unavailable(Unanswered::Failed),
        };
        tracing::info!(provider = SOURCE, status, "AcoustID lookup not answered");
        outcome
    }
}

/// Every recording and release of the results above [`BATCH_MIN_SCORE`].
fn fold_batch(results: &[BatchResult]) -> BatchMatch {
    let mut matched = BatchMatch::default();
    let mut best_score: Option<f64> = None;
    let clean = |value: &str| {
        let trimmed = value.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    };
    let mut scored: Vec<&BatchResult> = results
        .iter()
        .filter(|result| result.score() > BATCH_MIN_SCORE)
        .collect();
    scored.sort_by(|left, right| right.score().total_cmp(&left.score()));
    for result in scored {
        let score = result.score();
        for recording in result.recordings() {
            let rec_id = recording.id.trim().to_ascii_lowercase();
            if rec_id.is_empty() {
                continue;
            }
            push_id(&mut matched.recording_ids, &rec_id);
            let mut rec_releases = Vec::new();
            for release in recording.releases.as_deref().unwrap_or_default() {
                push_id(&mut matched.release_ids, &release.id);
                push_id(&mut rec_releases, &release.id);
            }
            let title = recording.title.as_deref().and_then(clean);
            let artists: Vec<String> = recording
                .artists
                .as_deref()
                .unwrap_or_default()
                .iter()
                .filter_map(|artist| clean(&artist.name))
                .collect();
            let duration = recording
                .duration
                .filter(|secs| secs.is_finite() && *secs > 0.0);
            if let Some(existing) = matched.recordings.iter_mut().find(|item| item.id == rec_id) {
                if score > existing.score {
                    existing.score = score;
                }
                if existing.title.is_none() {
                    existing.title = title;
                }
                if existing.artists.is_empty() {
                    existing.artists = artists;
                }
                if existing.duration.is_none() {
                    existing.duration = duration;
                }
                for rel_id in rec_releases {
                    push_id(&mut existing.release_ids, &rel_id);
                }
            } else {
                matched.recordings.push(BatchMatchedRecording {
                    id: rec_id,
                    score,
                    title,
                    artists,
                    duration,
                    release_ids: rec_releases,
                });
            }
        }
        if best_score.is_none_or(|best| score > best)
            && let Some(evidence) = pick_evidence(result.recordings(), score)
        {
            best_score = Some(score);
            matched.top_evidence = Some(evidence);
        }
    }
    matched
        .recordings
        .sort_by(|left, right| right.score.total_cmp(&left.score));
    matched
}

fn pick_evidence(recordings: &[BatchRecording], score: f64) -> Option<AcoustIdEvidence> {
    let clean = |value: &str| {
        let trimmed = value.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    };
    let chosen = recordings
        .iter()
        .find(|recording| {
            !recording.id.trim().is_empty() && recording.title.as_deref().and_then(clean).is_some()
        })
        .or_else(|| {
            recordings
                .iter()
                .find(|recording| !recording.id.trim().is_empty())
        })?;
    let recording_id = chosen.id.trim().to_ascii_lowercase();
    let title = chosen.title.as_deref().and_then(clean);
    let artist = chosen.artists.as_deref().and_then(|artists| {
        let names: Vec<String> = artists
            .iter()
            .filter_map(|artist| clean(&artist.name))
            .collect();
        (!names.is_empty()).then(|| names.join(", "))
    });
    Some(AcoustIdEvidence {
        recording_id,
        title,
        artist,
        score,
    })
}

fn push_id(ids: &mut Vec<String>, id: &str) {
    let id = id.trim().to_ascii_lowercase();
    if !id.is_empty() && !ids.contains(&id) {
        ids.push(id);
    }
}

/// What `fpcalc` produced for one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FpCalcOutput {
    /// Compressed (base64) Chromaprint fingerprint, ready for `/v2/lookup`.
    pub fingerprint: String,
    /// Audio duration in whole seconds.
    pub duration_secs: i64,
    /// True when fpcalc exited non-zero yet still emitted a fingerprint.
    /// v2 carries this flag so confident matches from a partial
    /// decode can be corroborated downstream.
    pub partial_decode: bool,
    /// fpcalc's stderr, preserved so a changed or unexpected error stays
    /// visible (v2 logs it alongside the tolerated exit).
    pub stderr: String,
}

/// Why `fpcalc` output was unusable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FpCalcError {
    /// No `FINGERPRINT=` line was emitted.
    MissingFingerprint(String),
    /// No usable positive `DURATION=` line was emitted. A zero duration
    /// would make AcoustID return an empty result set, which is
    /// indistinguishable from a genuine no-match, so v2 surfaces it as an
    /// error instead of a silent skip.
    BadDuration(String),
}

/// Parse `fpcalc` output. `exit_success` is fpcalc's exit status and
/// `stderr` its error text.
///
/// Two quirks matter here. First, fpcalc exits non-zero ("Error decoding
/// audio frame (End of file)") on tracks shorter than its 120s window, but
/// still writes a valid `FINGERPRINT=` line; a non-zero exit only fails when
/// no fingerprint was produced, otherwise the fingerprint is used and the
/// result is flagged partial. Second, this parser expects the plain (not
/// `-raw`) compressed fingerprint: AcoustID's `/v2/lookup` rejects the raw
/// comma-separated integers with HTTP 400, so the spawner must never pass
/// `-raw` (v2 calls this out after every lookup silently failed).
pub fn parse_fpcalc_output(
    stdout: &str,
    exit_success: bool,
    stderr: &str,
) -> Result<FpCalcOutput, FpCalcError> {
    let mut duration_secs: Option<i64> = None;
    let mut fingerprint: Option<String> = None;
    for line in stdout.split('\n') {
        if let Some(value) = line.strip_prefix("DURATION=") {
            // v2 parses `int(float(...))`, so fractional input truncates.
            if let Ok(seconds) = value.trim().parse::<f64>() {
                duration_secs = Some(seconds as i64);
            }
        } else if let Some(value) = line.strip_prefix("FINGERPRINT=") {
            fingerprint = Some(value.to_owned());
        }
    }
    let fingerprint = match fingerprint.filter(|print| !print.is_empty()) {
        Some(fingerprint) => fingerprint,
        None => {
            return Err(FpCalcError::MissingFingerprint(stderr.trim().to_owned()));
        }
    };
    match duration_secs.filter(|seconds| *seconds > 0) {
        Some(duration_secs) => Ok(FpCalcOutput {
            fingerprint,
            duration_secs,
            partial_decode: !exit_success,
            stderr: stderr.trim().to_owned(),
        }),
        None => Err(FpCalcError::BadDuration(stderr.trim().to_owned())),
    }
}
