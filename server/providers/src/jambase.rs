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
//! is not billed, and reads as absence. A name search (`GET /artists`) is
//! billed on success and answers the matching artists without their events;
//! any 2xx is charged before its body is decoded. `/quota` is free and tells
//! the caller how many calls the period has left; the monthly plan budget is
//! the caller's to keep.
//!
//! The wire shapes are in `jambase/models.rs`.

use std::time::Duration;

use crate::RequestPriority;
use crate::client::{decode, header_safe_token, parse_base, unusable_base};
use crate::error::{MAX_RETRY_AFTER, ProviderError};
use crate::executor::{Answer, Backoff, Executor, Reply, Request, Spec, Url, standard_classify};

mod models;

use models::{ArtistAnswer, ArtistsSearchAnswer, ErrorAnswer};
pub use models::{
    JbAddress, JbArtist, JbCountry, JbDeletionStatus, JbEvent, JbEventStatus, JbEventType,
    JbExternalIdentifier, JbGeo, JbOffer, JbOfferCategory, JbPerformer, JbQuota, JbRegion,
    JbSameAs, JbSeller, JbVenue,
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

/// One call's answer and whether JamBase billed it. Any 2xx is billed even
/// when its body fails to decode; an unknown-id 400 and every other refusal
/// are not billed.
#[derive(Debug)]
pub struct BilledOutcome<T> {
    /// The decoded answer or typed failure.
    pub result: Result<T, ProviderError>,
    /// Whether the call counts against the plan's quota.
    pub billed: bool,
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
        self.artist_by_id_call(key, &id, priority).await.result
    }

    /// The artist with JamBase id `qualified_id` (such as `musicbrainz:<mbid>`
    /// or `jambase:<id>`) and its upcoming events, with whether the call was
    /// billed. `None` means JamBase knows no such id (HTTP 400
    /// `identifier_invalid`, unbilled). Any 2xx is billed before decoding, so
    /// a decode failure still charges the call.
    ///
    /// # Errors
    ///
    /// The typed failure of the call or of its answer, in `result`.
    pub async fn artist_by_id_call(
        &self,
        key: &str,
        qualified_id: &str,
        priority: RequestPriority,
    ) -> BilledOutcome<Option<JbArtist>> {
        let request = match self
            .request(
                key,
                &["artists", "id", qualified_id],
                &[("expandUpcomingEvents", "true")],
            )
            .map(|request| request.idempotent(false))
        {
            Ok(request) => request,
            Err(error) => {
                return BilledOutcome {
                    result: Err(error),
                    billed: false,
                };
            }
        };
        let reply = match self.executor.send(request, priority).await {
            Ok(reply) => reply,
            Err(error) => {
                return BilledOutcome {
                    result: Err(error),
                    billed: false,
                };
            }
        };
        // Only the unknown-identifier 400 gets past `classify`.
        if reply.status() == 400 {
            return BilledOutcome {
                result: Ok(None),
                billed: false,
            };
        }
        let billed = (200..=299).contains(&reply.status());
        let result = decode::<ArtistAnswer>(&reply).map(|answer| Some(answer.artist));
        BilledOutcome { result, billed }
    }

    /// Artists matching `name`, with whether the call was billed. A 400 is a
    /// refusal, never absence; any 2xx is billed before decoding.
    ///
    /// # Errors
    ///
    /// The typed failure of the call or of its answer, in `result`.
    pub async fn search_artists_call(
        &self,
        key: &str,
        name: &str,
        priority: RequestPriority,
    ) -> BilledOutcome<Vec<JbArtist>> {
        let request = match self
            .request(
                key,
                &["artists"],
                &[("artistName", name), ("perPage", "25")],
            )
            .map(|request| request.idempotent(false))
        {
            Ok(request) => request,
            Err(error) => {
                return BilledOutcome {
                    result: Err(error),
                    billed: false,
                };
            }
        };
        let reply = match self.executor.send(request, priority).await {
            Ok(reply) => reply,
            Err(error) => {
                return BilledOutcome {
                    result: Err(error),
                    billed: false,
                };
            }
        };
        if reply.status() == 400 {
            return BilledOutcome {
                result: Err(ProviderError::BadRequest {
                    provider: SOURCE,
                    status: 400,
                }),
                billed: false,
            };
        }
        let billed = (200..=299).contains(&reply.status());
        let result = decode::<ArtistsSearchAnswer>(&reply).map(|answer| answer.artists);
        BilledOutcome { result, billed }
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn artist_models_extract_musicbrainz_ids_and_tolerate_null_arrays() {
        let first = "5b11f4ce-a62d-471e-81fc-a69a8278c7da";
        let second = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
        let artist: JbArtist = serde_json::from_value(json!({
            "identifier": "jambase:1",
            "name": "The Band",
            "sameAs": [
                {"identifier": "musicbrainz",
                 "url": format!("https://musicbrainz.org/artist/{}", first.to_uppercase())},
                {"identifier": "website", "url": "https://example.com"}
            ],
            "x-externalIdentifiers": [
                {"source": "MusicBrainz", "identifier": format!("  {}  ", second.to_uppercase())},
                {"source": "musicbrainz", "identifier": first}
            ],
            "events": [
                {"@type": "Concert", "identifier": "jambase:e1",
                 "startDate": null, "offers": null, "performer": null}
            ]
        }))
        .unwrap();
        assert_eq!(
            artist.musicbrainz_ids(),
            vec![first.to_owned(), second.to_owned()]
        );
        assert_eq!(artist.events[0].start_date, None);
        assert!(artist.events[0].offers.is_empty());
        assert!(artist.events[0].performer.is_empty());

        let null_artist: JbArtist = serde_json::from_value(json!({
            "identifier": "jambase:2",
            "sameAs": null,
            "x-externalIdentifiers": null,
            "events": null
        }))
        .unwrap();
        assert!(null_artist.same_as.is_empty());
        assert!(null_artist.external_identifiers.is_empty());
        assert!(null_artist.events.is_empty());

        let merged: JbArtist = serde_json::from_value(json!({
            "identifier": "jambase:1",
            "deletionStatus": "merged",
            "mergedInto": "jambase:2"
        }))
        .unwrap();
        assert_eq!(merged.deletion_status, Some(JbDeletionStatus::Merged));
        assert_eq!(merged.merged_into.as_deref(), Some("jambase:2"));
    }
}
