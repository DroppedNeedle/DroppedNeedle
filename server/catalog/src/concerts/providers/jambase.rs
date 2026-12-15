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
//! a link is validated as an http/https web address without control chars or
//! outer whitespace and then kept byte-identical.

use droppedneedle_providers::error::ProviderError;
use droppedneedle_providers::jambase::{
    JamBaseClient, JbEvent, JbEventStatus, JbEventType, JbOfferCategory, JbQuota, SOURCE,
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
    budget_from_quota(&quota, now_ms)
}

fn budget_from_quota(quota: &JbQuota, now_ms: i64) -> Result<usize, ProviderError> {
    let period_end =
        OffsetDateTime::parse(&quota.period_end, &Rfc3339).map_err(|_| ProviderError::Invalid {
            provider: SOURCE,
            reason: "the quota period end is not a timestamp",
        })?;
    let period_end_ms =
        i64::try_from(period_end.unix_timestamp_nanos() / 1_000_000).unwrap_or(i64::MAX);
    if period_end_ms <= now_ms {
        return Err(ProviderError::Invalid {
            provider: SOURCE,
            reason: "the quota period end is in the past",
        });
    }
    let left_ms = period_end_ms.saturating_sub(now_ms);
    let days_left = (left_ms.saturating_add(DAY_MS - 1) / DAY_MS).max(1);
    let spendable = quota.remaining_calls.saturating_sub(RESERVE_CALLS).max(0);
    let mut daily = spendable / days_left;
    if let Some(limit) = quota.quota {
        let cap = ((limit.saturating_sub(RESERVE_CALLS).max(0)).saturating_add(29) / 30)
            .saturating_mul(2);
        daily = daily.min(cap);
    }
    Ok(usize::try_from(daily).unwrap_or(0))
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
    let source_event_id = event.identifier.trim();
    if event.kind == JbEventType::Other || source_event_id.is_empty() {
        return None;
    }
    let performs_on = (event.kind == JbEventType::Festival)
        .then(|| {
            event
                .performer
                .iter()
                .find(|performer| performer.identifier.as_deref() == Some(jambase_id))
                .and_then(|performer| performer.performance_date.as_deref())
                .map(str::trim)
                .filter(|date| parse_local_date(date).is_some())
                .map(str::to_owned)
        })
        .flatten();
    let start_text = performs_on.unwrap_or_else(|| event.start_date.trim().to_owned());
    let local_date = parse_local_date(&start_text)?;
    let status = match event.status {
        Some(JbEventStatus::Cancelled) => ConcertStatus::Cancelled,
        Some(JbEventStatus::Postponed | JbEventStatus::Rescheduled) => ConcertStatus::Rescheduled,
        _ => ConcertStatus::Scheduled,
    };
    let ticket_url = event
        .offers
        .iter()
        .filter(|offer| offer.category == Some(JbOfferCategory::TicketingLinkPrimary))
        .find_map(|offer| offer.url.as_deref().and_then(verbatim_link))
        .or_else(|| event.url.as_deref().and_then(verbatim_link));
    let event_name = event
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map_or_else(|| artist.name.clone(), str::to_owned);
    let venue = event.location.as_ref();
    let address = venue.and_then(|venue| venue.address.as_ref());
    let geo = venue.and_then(|venue| venue.geo.as_ref());
    Some(EventRow {
        source: EventSource::Jambase,
        source_event_id: source_event_id.to_owned(),
        artist_mbid_lower: artist.mbid_lower.clone(),
        artist_name: artist.name.clone(),
        event_name,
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

/// Strict `YYYY-MM-DD` prefix from a JamBase date or venue-local timestamp.
fn parse_local_date(start_text: &str) -> Option<String> {
    let prefix = start_text.get(..10)?;
    let format = time::macros::format_description!("[year]-[month]-[day]");
    time::Date::parse(prefix, format).ok()?;
    Some(prefix.to_owned())
}

/// `raw` unchanged when it is a safe web address with no outer whitespace
/// or control characters. Keeps affiliate URLs byte-identical.
fn verbatim_link(raw: &str) -> Option<String> {
    if raw.is_empty() || raw != raw.trim() || raw.chars().any(char::is_control) {
        return None;
    }
    WebAddress::parse(raw)?;
    Some(raw.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use droppedneedle_providers::jambase::{JbOffer, JbPerformer};

    fn artist() -> SweepArtist {
        SweepArtist {
            mbid_lower: "aaaaaaaa-0000-0000-0000-000000000001".to_owned(),
            mbid: "AAAAAAAA-0000-0000-0000-000000000001".to_owned(),
            name: "The Band".to_owned(),
            followed: true,
        }
    }

    fn base_event() -> JbEvent {
        JbEvent {
            kind: JbEventType::Concert,
            identifier: "jambase:100".to_owned(),
            start_date: "2027-03-14T20:00:00".to_owned(),
            end_date: None,
            name: Some("The Band Live".to_owned()),
            url: Some("https://www.JamBase.com/show/100?a=1|2".to_owned()),
            status: Some(JbEventStatus::Scheduled),
            location: None,
            offers: Vec::new(),
            performer: Vec::new(),
        }
    }

    fn quota(limit: Option<i64>, remaining_calls: i64, period_end: &str) -> JbQuota {
        JbQuota {
            plan: Some("developer".to_owned()),
            quota: limit,
            used_calls: None,
            remaining_calls,
            overage_calls: None,
            period_start: None,
            period_end: period_end.to_owned(),
        }
    }

    #[test]
    fn daily_budget_guards_past_period_end_reserve_and_last_day_burst() {
        let now_ms = OffsetDateTime::parse("2026-12-31T12:00:00Z", &Rfc3339)
            .unwrap()
            .unix_timestamp_nanos()
            / 1_000_000;
        let now_ms = i64::try_from(now_ms).unwrap();

        // Past or equal period_end sits JamBase out instead of collapsing to 1 day.
        let past = budget_from_quota(&quota(Some(1000), 980, "2026-12-31T00:00:00Z"), now_ms);
        assert!(
            matches!(past, Err(ProviderError::Invalid { .. })),
            "past period_end must error: {past:?}"
        );
        let exact_now = budget_from_quota(&quota(Some(1000), 980, "2026-12-31T12:00:00Z"), now_ms);
        assert!(
            matches!(exact_now, Err(ProviderError::Invalid { .. })),
            "period_end == now_ms must error: {exact_now:?}"
        );

        // Below and at reserve yield 0 calls.
        assert_eq!(
            budget_from_quota(&quota(Some(1000), 15, "2027-01-10T00:00:00Z"), now_ms).unwrap(),
            0
        );
        assert_eq!(
            budget_from_quota(&quota(Some(1000), 20, "2027-01-10T00:00:00Z"), now_ms).unwrap(),
            0
        );

        // Last day of billing period with full quota caps single-day burst to 2 * ceil((1000-20)/30) = 66.
        assert_eq!(
            budget_from_quota(&quota(Some(1000), 1000, "2027-01-01T00:00:00Z"), now_ms).unwrap(),
            66
        );
    }

    #[test]
    fn map_event_hardens_dates_blanks_offers_and_verbatim_links() {
        let artist = artist();

        // Invalid startDate strings are dropped.
        for bad_date in ["TBA 2027-01-01", "2027-02-30", "not-a-date", ""] {
            let mut event = base_event();
            event.start_date = bad_date.to_owned();
            assert!(
                map_event(&event, &artist, "jambase:1").is_none(),
                "bad date {bad_date:?} should be dropped"
            );
        }

        // Empty festival performanceDate falls back to event.start_date.
        let mut festival = base_event();
        festival.kind = JbEventType::Festival;
        festival.start_date = "2027-07-02".to_owned();
        festival.performer = vec![JbPerformer {
            name: Some("The Band".to_owned()),
            identifier: Some("jambase:1".to_owned()),
            performance_date: Some("   ".to_owned()),
            headliner: Some(true),
        }];
        let mapped = map_event(&festival, &artist, "jambase:1")
            .expect("empty festival performanceDate must fall back to start_date");
        assert_eq!(mapped.local_date, "2027-07-02");

        // Blank identifier is dropped.
        let mut blank_id = base_event();
        blank_id.identifier = "   ".to_owned();
        assert!(map_event(&blank_id, &artist, "jambase:1").is_none());

        // Blank event name falls back to artist.name.
        let mut blank_name = base_event();
        blank_name.name = Some("  ".to_owned());
        let mapped = map_event(&blank_name, &artist, "jambase:1").unwrap();
        assert_eq!(mapped.event_name, "The Band");

        // Multiple primary offers: skip None / invalid URL to pick the next valid primary offer,
        // and preserve uppercase host and '|' characters byte-identically.
        let mut offers = base_event();
        let verbatim_affiliate = "https://Tickets.Example.COM/buy?ids=1|2&aff=dn";
        offers.offers = vec![
            JbOffer {
                url: None,
                category: Some(JbOfferCategory::TicketingLinkPrimary),
                seller: None,
            },
            JbOffer {
                url: Some("javascript:alert(1)".to_owned()),
                category: Some(JbOfferCategory::TicketingLinkPrimary),
                seller: None,
            },
            JbOffer {
                url: Some(verbatim_affiliate.to_owned()),
                category: Some(JbOfferCategory::TicketingLinkPrimary),
                seller: None,
            },
        ];
        let mapped = map_event(&offers, &artist, "jambase:1").unwrap();
        assert_eq!(mapped.ticket_url.as_deref(), Some(verbatim_affiliate));

        // Event URL fallback also preserves uppercase host and '|', while rejecting control chars / outer whitespace.
        let fallback = map_event(&base_event(), &artist, "jambase:1").unwrap();
        assert_eq!(
            fallback.ticket_url.as_deref(),
            Some("https://www.JamBase.com/show/100?a=1|2")
        );
        let mut bad_link = base_event();
        bad_link.url = Some(" https://example.com/leading ".to_owned());
        assert_eq!(
            map_event(&bad_link, &artist, "jambase:1")
                .unwrap()
                .ticket_url,
            None
        );
    }
}
