//! JamBase Data API v3 client (live events by MusicBrainz artist id).
//!
//! Every request goes through the executor at the `jambase` rate row, which
//! retries, rests on a rate limit and types each failure as a
//! [`ProviderError`]. The key travels as `Authorization: Bearer <key>`, so it
//! is never in a URL, an error or a log line; a key that cannot ride in a
//! header is refused before sending.
//!
//! One artist lookup with `expandUpcomingEvents=true` answers the artist and
//! all its upcoming events in one billed call. A MusicBrainz id JamBase does
//! not know comes back as HTTP 400 with the error code `identifier_invalid`,
//! is not billed, and reads as absence. `/quota` is free and tells the
//! caller how many calls the period has left; the monthly plan budget is the
//! caller's to keep.
//!
//! The wire shapes are in `jambase/models.rs`.

use std::time::Duration;

use crate::RequestPriority;
use crate::client::{decode, header_safe_token, parse_base, unusable_base};
use crate::error::{MAX_RETRY_AFTER, ProviderError};
use crate::executor::{Answer, Backoff, Executor, Reply, Request, Spec, Url, standard_classify};

mod models;

use models::{ArtistAnswer, ErrorAnswer};
pub use models::{
    JbAddress, JbArtist, JbCountry, JbEvent, JbEventStatus, JbEventType, JbGeo, JbOffer,
    JbOfferCategory, JbPerformer, JbQuota, JbRegion, JbSameAs, JbSeller, JbVenue,
};

/// Provider key used in [ProviderError] and logs, and its rate row.
pub const SOURCE: &str = "jambase";

/// Production endpoint.
pub const JAMBASE_API_URL: &str = "https://api.data.jambase.com/v3";
/// Largest JamBase answer read: an artist with every upcoming event inline.
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
/// The error code of a 400 for an artist id JamBase does not know.
const IDENTIFIER_INVALID: &str = "identifier_invalid";

/// JamBase on the wire: the standard rules, except that an unknown artist
/// id is an answer, not a failure.
pub static SPEC: Spec = Spec {
    source: SOURCE,
    health_key: SOURCE,
    timeout: Duration::from_secs(30),
    max_body: MAX_BODY_BYTES,
    retry_after_default: Backoff::Fixed(Duration::from_secs(5)),
    retry_after_cap: MAX_RETRY_AFTER,
    classify,
};

/// [`standard_classify`], except a 400 whose errors name
/// `identifier_invalid` passes through for the caller to read as absence.
/// JamBase does not bill it and it is no outage.
fn classify(answer: &Answer<'_>) -> Result<(), ProviderError> {
    if answer.reply.status() == 400 && unknown_identifier(answer.reply) {
        return Ok(());
    }
    standard_classify(answer)
}

/// Whether `reply` carries the `identifier_invalid` error code. Only the
/// code is read; the message is JamBase's text and is not ours to log.
fn unknown_identifier(reply: &Reply) -> bool {
    serde_json::from_slice::<ErrorAnswer>(reply.bytes()).is_ok_and(|answer| {
        answer
            .errors
            .iter()
            .any(|error| error.code == IDENTIFIER_INVALID)
    })
}

/// The JamBase client, built once with the providers. The key is an
/// argument of each call, read from settings by the caller.
#[derive(Debug, Clone)]
pub struct JamBaseClient {
    executor: Executor,
    base: Option<Url>,
}

impl JamBaseClient {
    /// The client sending through `executor` to the API root at
    /// `base_url`.
    #[must_use]
    pub fn new(executor: Executor, base_url: &str) -> Self {
        Self {
            executor,
            base: parse_base(base_url, SOURCE),
        }
    }

    /// How much longer the bucket rests, for a caller that will not wait
    /// that long.
    #[must_use]
    pub fn cooling_for(&self) -> Duration {
        self.executor.limiter().cooling_for()
    }

    /// Whether the bucket rests after a run of failed calls (an outage).
    #[must_use]
    pub fn resting_after_failures(&self) -> bool {
        self.executor.resting_after_failures()
    }

    /// The artist with MusicBrainz id `mbid` and its upcoming events, in
    /// one billed call (never auto-retried, so a transient failure cannot
    /// multiply monthly spend). `None` means JamBase knows no such artist.
    ///
    /// # Errors
    ///
    /// The typed failure of the call or of its answer.
    pub async fn artist_with_events(
        &self,
        key: &str,
        mbid: &str,
        priority: RequestPriority,
    ) -> Result<Option<JbArtist>, ProviderError> {
        let id = format!("musicbrainz:{mbid}");
        let request = self
            .request(
                key,
                &["artists", "id", &id],
                &[("expandUpcomingEvents", "true")],
            )?
            .idempotent(false);
        let reply = self.executor.send(request, priority).await?;
        // Only the unknown-identifier 400 gets past `classify`.
        if reply.status() == 400 {
            return Ok(None);
        }
        let answer: ArtistAnswer = decode(&reply)?;
        Ok(Some(answer.artist))
    }

    /// The plan's call quota for the current period. Free: JamBase does
    /// not bill it.
    ///
    /// # Errors
    ///
    /// The typed failure of the call or of its answer.
    pub async fn quota(
        &self,
        key: &str,
        priority: RequestPriority,
    ) -> Result<JbQuota, ProviderError> {
        let request = self.request(key, &["quota"], &[])?;
        let reply = self.executor.send(request, priority).await?;
        decode(&reply)
    }

    /// Check that `key` is accepted: one free quota read, sent once, whose
    /// answer must decode.
    ///
    /// # Errors
    ///
    /// The typed failure of the call or of its answer.
    pub async fn check_key(
        &self,
        key: &str,
        priority: RequestPriority,
    ) -> Result<(), ProviderError> {
        let request = self.request(key, &["quota"], &[])?.idempotent(false);
        let reply = self.executor.send(request, priority).await?;
        decode::<JbQuota>(&reply).map(|_| ())
    }

    /// One GET of `segments` under the root, with the key as a bearer
    /// token.
    fn request(
        &self,
        key: &str,
        segments: &[&str],
        params: &[(&str, &str)],
    ) -> Result<Request, ProviderError> {
        if !header_safe_token(key) {
            return Err(ProviderError::Invalid {
                provider: SOURCE,
                reason: "the key cannot be sent in a header",
            });
        }
        let base = self.base.as_ref().ok_or_else(|| unusable_base(SOURCE))?;
        Ok(Request::get(base, segments, params)
            .map_err(|_| unusable_base(SOURCE))?
            .header("authorization", format!("Bearer {key}")))
    }
}
