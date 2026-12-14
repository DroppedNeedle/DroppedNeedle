//! JamBase: looked up by our MBID, so every listing is an MBID match and
//! resolving the artist needs no call. One billed call returns the artist
//! and all its upcoming events; an artist JamBase does not know costs
//! nothing and reads as no gigs.
//!
//! The plan's calls are counted per month and overage is billed, so the
//! day's budget comes from the free quota read: what is left past a small
//! reserve, spread over the days left in the period. A failed quota read
//! fails the run for JamBase, never guesses.
//!
//! The terms forbid changing ticket links (they carry affiliate codes), so
//! a link is kept only when it survives web-address checks unchanged.

use droppedneedle_providers::error::ProviderError;
use droppedneedle_providers::jambase::{
    JamBaseClient, JbEvent, JbEventStatus, JbEventType, JbOfferCategory, SOURCE,
};
use droppedneedle_providers::{RequestPriority, WebAddress};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use super::{Resolution, rested};
use crate::concerts::matching::{Confidence, EventRow, MatchBasis, SweepArtist};
use crate::concerts::models::{ConcertStatus, EventSource};

const PRIORITY: RequestPriority = RequestPriority::BackgroundSync;
/// Calls held back each period for key tests and retried answers.
const RESERVE_CALLS: i64 = 20;
const DAY_MS: i64 = 86_400_000;

/// The MBID is JamBase's lookup key, so it is the resolution.
pub(super) fn resolve(artist: &SweepArtist) -> Resolution {
    Resolution {
        basis: MatchBasis::Mbid,
        ids: vec![artist.mbid_lower.clone()],
    }
}

/// Artists JamBase may check in one day: the period's calls left past the
/// reserve, spread evenly over the days left in it.
pub(super) async fn daily_budget(
    client: &JamBaseClient,
    key: &str,
    now_ms: i64,
) -> Result<usize, ProviderError> {
    rested(
        SOURCE,
        client.cooling_for(),
        client.resting_after_failures(),
        PRIORITY,
    )?;
    let quota = client.quota(key, PRIORITY).await?;
    let period_end =
        OffsetDateTime::parse(&quota.period_end, &Rfc3339).map_err(|_| ProviderError::Invalid {
            provider: SOURCE,
            reason: "the quota period end is not a timestamp",
        })?;
    let left_ms = i64::try_from(period_end.unix_timestamp_nanos() / 1_000_000)
        .unwrap_or(i64::MAX)
        .saturating_sub(now_ms);
    let days_left = ((left_ms.max(0) + DAY_MS - 1) / DAY_MS).max(1);
    let spendable = quota.remaining_calls.saturating_sub(RESERVE_CALLS).max(0);
    Ok(usize::try_from(spendable / days_left).unwrap_or(0))
}

/// The artist's upcoming events, in one call.
pub(super) async fn events(
    client: &JamBaseClient,
    key: &str,
    artist: &SweepArtist,
    resolution: &Resolution,
) -> Result<Vec<EventRow>, ProviderError> {
    let Some(mbid) = resolution.ids.first() else {
        return Ok(Vec::new());
    };
    rested(
        SOURCE,
        client.cooling_for(),
        client.resting_after_failures(),
        PRIORITY,
    )?;
    let Some(found) = client.artist_with_events(key, mbid, PRIORITY).await? else {
        return Ok(Vec::new());
    };
    Ok(found
        .events
        .iter()
        .filter_map(|event| map_event(event, artist, &found.identifier))
        .collect())
}

/// Map one event. A festival is dated by the day this artist plays.
fn map_event(event: &JbEvent, artist: &SweepArtist, jambase_id: &str) -> Option<EventRow> {
    if event.kind == JbEventType::Other {
        return None;
    }
    let performs_on = event
        .performer
        .iter()
        .find(|performer| performer.identifier.as_deref() == Some(jambase_id))
        .and_then(|performer| performer.performance_date.clone())
        .filter(|_| event.kind == JbEventType::Festival);
    let start_text = performs_on.unwrap_or_else(|| event.start_date.clone());
    let local_date = start_text.get(..10)?.to_owned();
    let status = match event.status {
        Some(JbEventStatus::Cancelled) => ConcertStatus::Cancelled,
        Some(JbEventStatus::Postponed | JbEventStatus::Rescheduled) => ConcertStatus::Rescheduled,
        _ => ConcertStatus::Scheduled,
    };
    let primary = event
        .offers
        .iter()
        .find(|offer| offer.category == Some(JbOfferCategory::TicketingLinkPrimary))
        .and_then(|offer| offer.url.as_deref());
    let ticket_url = primary
        .and_then(unchanged_link)
        .or_else(|| event.url.as_deref().and_then(unchanged_link));
    let venue = event.location.as_ref();
    let address = venue.and_then(|venue| venue.address.as_ref());
    let geo = venue.and_then(|venue| venue.geo.as_ref());
    Some(EventRow {
        source: EventSource::Jambase,
        source_event_id: event.identifier.clone(),
        artist_mbid_lower: artist.mbid_lower.clone(),
        artist_name: artist.name.clone(),
        event_name: event.name.clone().unwrap_or_else(|| artist.name.clone()),
        local_date,
        status,
        confidence: Confidence::Mbid,
        venue_name: venue.and_then(|venue| venue.name.clone()),
        city: address.and_then(|address| address.locality.clone()),
        region: address
            .and_then(|address| address.region.as_ref())
            .and_then(|region| region.name.clone()),
        country_code: address
            .and_then(|address| address.country.as_ref())
            .and_then(|country| country.identifier.clone()),
        latitude: geo.and_then(|geo| geo.latitude).filter(|v| v.is_finite()),
        longitude: geo.and_then(|geo| geo.longitude).filter(|v| v.is_finite()),
        start_text: Some(start_text),
        ticket_url,
    })
}

/// `raw` when it is a web address that parses back to the same text.
fn unchanged_link(raw: &str) -> Option<String> {
    WebAddress::parse(raw)
        .map(String::from)
        .filter(|link| link == raw)
}
