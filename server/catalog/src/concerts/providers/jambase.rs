//! JamBase: look up by MusicBrainz id first, then fall back to a cached name
//! search when JamBase does not know the MBID. One artist call returns the
//! artist and all its upcoming events; a name search returns candidate
//! artists without events. Every 2xx is billed, while an unknown-id 400 and a
//! refused search are free.
//!
//! The plan's calls are counted per month and overage is billed, so the
//! day's budget comes from the free quota read: what is left past a small
//! reserve, spread over the days left in the period, capped by the period's
//! remaining spendable calls. A failed quota read fails the run for JamBase,
//! never guesses.
//!
//! The terms forbid changing ticket links (they carry affiliate codes), so
//! a link is validated as an http/https web address without control chars or
//! outer whitespace and then kept byte-identical.

use droppedneedle_providers::error::ProviderError;
use droppedneedle_providers::jambase::{
    BilledOutcome, JamBaseClient, JbArtist, JbDeletionStatus, JbEvent, JbEventStatus, JbEventType,
    JbOfferCategory, JbQuota, SOURCE,
};
use droppedneedle_providers::{RequestPriority, WebAddress};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use super::rested;
use crate::concerts::matching::{
    Confidence, EventRow, MatchBasis, SweepArtist, match_exact_name_indices, parse_local_date,
    sanitize_search_query,
};
use crate::concerts::models::{ConcertStatus, EventSource};

const PRIORITY: RequestPriority = RequestPriority::BackgroundSync;
/// Calls held back each period for key tests and retried answers.
const RESERVE_CALLS: i64 = 20;
const DAY_MS: i64 = 86_400_000;

/// One JamBase sweep's call allowance: the day's share and the period's
/// remaining spendable calls past the reserve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DailyBudget {
    /// Calls the daily pace allows.
    pub daily: usize,
    /// Calls left in the period past the reserve.
    pub remaining_spendable: usize,
}

/// Artists JamBase may check in one day: the period's calls left past the
/// reserve, spread evenly over the days left in it.
pub(super) async fn daily_budget(
    client: &JamBaseClient,
    key: &str,
    now_ms: i64,
) -> Result<DailyBudget, ProviderError> {
    rested(
        SOURCE,
        client.cooling_for(),
        client.resting_after_failures(),
        PRIORITY,
    )?;
    let quota = client.quota(key, PRIORITY).await?;
    budget_from_quota(&quota, now_ms)
}

fn budget_from_quota(quota: &JbQuota, now_ms: i64) -> Result<DailyBudget, ProviderError> {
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
    Ok(DailyBudget {
        daily: usize::try_from(daily).unwrap_or(0),
        remaining_spendable: usize::try_from(spendable).unwrap_or(usize::MAX),
    })
}

/// One artist-by-id call, declined before sending while the source rests.
pub(super) async fn artist_by_id(
    client: &JamBaseClient,
    key: &str,
    qualified_id: &str,
) -> Result<BilledOutcome<Option<JbArtist>>, ProviderError> {
    rested(
        SOURCE,
        client.cooling_for(),
        client.resting_after_failures(),
        PRIORITY,
    )?;
    Ok(client.artist_by_id_call(key, qualified_id, PRIORITY).await)
}

/// One name-search call, declined before sending while the source rests.
pub(super) async fn search_artists(
    client: &JamBaseClient,
    key: &str,
    name: &str,
) -> Result<BilledOutcome<Vec<JbArtist>>, ProviderError> {
    rested(
        SOURCE,
        client.cooling_for(),
        client.resting_after_failures(),
        PRIORITY,
    )?;
    Ok(client.search_artists_call(key, name, PRIORITY).await)
}

/// Validate a JamBase qualified id (`jambase:<id>`), trimming and rejecting
/// empty, whitespace, control or slash characters. A bare ASCII alphanumeric
/// id gets the `jambase:` prefix.
pub(crate) fn normalize_jambase_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '/')
    {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("jambase:") {
        return (!rest.is_empty()).then(|| trimmed.to_owned());
    }
    trimmed
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric())
        .then(|| format!("jambase:{trimmed}"))
}

/// What one artist-by-id answer is, after validating its ids and tombstone.
#[derive(Debug)]
pub(crate) enum ArtistAnswer {
    /// A live artist entity with its normalized JamBase id.
    Live { artist: JbArtist, id: String },
    /// A merged tombstone pointing at a different JamBase id.
    Merged { target_id: String },
    /// Deleted, trashed, other or an invalid/self merge tombstone.
    Removed,
}

/// Classify a decoded artist answer, validating its identifier and
/// `mergedInto` id.
pub(crate) fn classify_artist(found: JbArtist) -> Result<ArtistAnswer, ProviderError> {
    let normalized = normalize_jambase_id(&found.identifier);
    match found.deletion_status {
        Some(JbDeletionStatus::Merged) => {
            let Some(current_id) = normalized else {
                return Ok(ArtistAnswer::Removed);
            };
            let Some(target_id) = found.merged_into.as_deref().and_then(normalize_jambase_id)
            else {
                return Ok(ArtistAnswer::Removed);
            };
            if target_id == current_id {
                return Ok(ArtistAnswer::Removed);
            }
            Ok(ArtistAnswer::Merged { target_id })
        }
        Some(JbDeletionStatus::Deleted | JbDeletionStatus::Trashed | JbDeletionStatus::Other) => {
            Ok(ArtistAnswer::Removed)
        }
        None => {
            let Some(id) = normalized else {
                return Err(ProviderError::Invalid {
                    provider: SOURCE,
                    reason: "the artist identifier is not a JamBase id",
                });
            };
            Ok(ArtistAnswer::Live { artist: found, id })
        }
    }
}

/// A name-search candidate accepted for an artist.
#[derive(Debug, Clone)]
pub(crate) struct PickedArtist {
    /// The matched JamBase artist entity.
    pub artist: JbArtist,
    /// Its normalized JamBase id.
    pub id: String,
    /// MBID when the candidate carried ours, otherwise exact name.
    pub basis: MatchBasis,
}

/// Pick the one search candidate for `artist`: our MBID wins first, else a
/// unique exact-name match among candidates with no MBID at all. Tombstoned
/// and blank/invalid-id candidates are ignored.
pub(crate) fn pick_search_artist(
    candidates: &[JbArtist],
    artist: &SweepArtist,
) -> Option<PickedArtist> {
    let eligible: Vec<(&JbArtist, String)> = candidates
        .iter()
        .filter(|candidate| candidate.deletion_status.is_none())
        .filter_map(|candidate| {
            normalize_jambase_id(&candidate.identifier).map(|id| (candidate, id))
        })
        .collect();
    if let Some((candidate, id)) = eligible.iter().find(|(candidate, _)| {
        candidate
            .musicbrainz_ids()
            .iter()
            .any(|mbid| mbid == &artist.mbid_lower)
    }) {
        return Some(PickedArtist {
            artist: (*candidate).clone(),
            id: id.clone(),
            basis: MatchBasis::Mbid,
        });
    }
    let without_mbid: Vec<usize> = eligible
        .iter()
        .enumerate()
        .filter(|(_, (candidate, _))| candidate.musicbrainz_ids().is_empty())
        .map(|(index, _)| index)
        .collect();
    let names: Vec<&str> = without_mbid
        .iter()
        .map(|&index| eligible[index].0.name.as_deref().unwrap_or(""))
        .collect();
    let matches = match_exact_name_indices(&artist.name, names);
    match matches.as_slice() {
        [index] => {
            let (candidate, id) = &eligible[without_mbid[*index]];
            Some(PickedArtist {
                artist: (*candidate).clone(),
                id: id.clone(),
                basis: MatchBasis::ExactName,
            })
        }
        [] => None,
        _ => {
            tracing::debug!(
                artist = %artist.mbid_lower,
                matches = matches.len(),
                "jambase name search is ambiguous"
            );
            None
        }
    }
}

/// Search text for a JamBase artist-name query: `|` becomes a space so
/// JamBase does not split one artist into pipe-delimited queries, typographic
/// punctuation becomes ASCII, and whitespace collapses.
pub(crate) fn search_query(artist_name: &str) -> String {
    sanitize_search_query(&artist_name.replace('|', " "))
}

/// Map every upcoming event of `found` for `artist`, dropping dateless and
/// unreadable events.
pub(crate) fn map_events(
    found: &JbArtist,
    artist: &SweepArtist,
    jambase_id: &str,
    confidence: Confidence,
) -> Vec<EventRow> {
    found
        .events
        .iter()
        .filter_map(|event| map_event(event, artist, jambase_id, confidence))
        .collect()
}

/// Map one event. A festival is dated by the day this artist plays; a
/// dateless (TBA) event is dropped.
fn map_event(
    event: &JbEvent,
    artist: &SweepArtist,
    jambase_id: &str,
    confidence: Confidence,
) -> Option<EventRow> {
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
    let start_text = performs_on.or_else(|| {
        event
            .start_date
            .as_deref()
            .map(str::trim)
            .filter(|date| !date.is_empty())
            .map(str::to_owned)
    })?;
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
        confidence,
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
    use serde_json::json;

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
            start_date: Some("2027-03-14T20:00:00".to_owned()),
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

    fn candidate(identifier: &str, name: &str, mbids: &[&str]) -> JbArtist {
        let same_as: Vec<serde_json::Value> = mbids
            .iter()
            .map(|mbid| {
                json!({
                    "identifier": "musicbrainz",
                    "url": format!("https://musicbrainz.org/artist/{mbid}")
                })
            })
            .collect();
        serde_json::from_value(json!({
            "identifier": identifier,
            "name": name,
            "sameAs": same_as
        }))
        .unwrap()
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
            budget_from_quota(&quota(Some(1000), 15, "2027-01-10T00:00:00Z"), now_ms)
                .unwrap()
                .daily,
            0
        );
        assert_eq!(
            budget_from_quota(&quota(Some(1000), 20, "2027-01-10T00:00:00Z"), now_ms)
                .unwrap()
                .daily,
            0
        );

        // Last day of billing period with full quota caps single-day burst to 2 * ceil((1000-20)/30) = 66.
        let burst =
            budget_from_quota(&quota(Some(1000), 1000, "2027-01-01T00:00:00Z"), now_ms).unwrap();
        assert_eq!(burst.daily, 66);
        assert_eq!(burst.remaining_spendable, 980);
    }

    #[test]
    fn map_event_hardens_dates_blanks_offers_and_verbatim_links() {
        let artist = artist();

        // Invalid startDate strings and dateless TBA events are dropped.
        for bad_date in [
            Some("TBA 2027-01-01"),
            Some("2027-02-30"),
            Some("not-a-date"),
            Some(""),
            None,
        ] {
            let mut event = base_event();
            event.start_date = bad_date.map(str::to_owned);
            assert!(
                map_event(&event, &artist, "jambase:1", Confidence::Mbid).is_none(),
                "bad date {bad_date:?} should be dropped"
            );
        }

        // Empty festival performanceDate falls back to event.start_date.
        let mut festival = base_event();
        festival.kind = JbEventType::Festival;
        festival.start_date = Some("2027-07-02".to_owned());
        festival.performer = vec![JbPerformer {
            name: Some("The Band".to_owned()),
            identifier: Some("jambase:1".to_owned()),
            performance_date: Some("   ".to_owned()),
            headliner: Some(true),
        }];
        let mapped = map_event(&festival, &artist, "jambase:1", Confidence::Mbid)
            .expect("empty festival performanceDate must fall back to start_date");
        assert_eq!(mapped.local_date, "2027-07-02");

        // Blank identifier is dropped.
        let mut blank_id = base_event();
        blank_id.identifier = "   ".to_owned();
        assert!(map_event(&blank_id, &artist, "jambase:1", Confidence::Mbid).is_none());

        // Blank event name falls back to artist.name.
        let mut blank_name = base_event();
        blank_name.name = Some("  ".to_owned());
        let mapped = map_event(&blank_name, &artist, "jambase:1", Confidence::Name).unwrap();
        assert_eq!(mapped.event_name, "The Band");
        assert_eq!(mapped.confidence, Confidence::Name);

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
        let mapped = map_event(&offers, &artist, "jambase:1", Confidence::Mbid).unwrap();
        assert_eq!(mapped.ticket_url.as_deref(), Some(verbatim_affiliate));

        // Event URL fallback also preserves uppercase host and '|', while rejecting control chars / outer whitespace.
        let fallback = map_event(&base_event(), &artist, "jambase:1", Confidence::Mbid).unwrap();
        assert_eq!(
            fallback.ticket_url.as_deref(),
            Some("https://www.JamBase.com/show/100?a=1|2")
        );
        let mut bad_link = base_event();
        bad_link.url = Some(" https://example.com/leading ".to_owned());
        assert_eq!(
            map_event(&bad_link, &artist, "jambase:1", Confidence::Mbid)
                .unwrap()
                .ticket_url,
            None
        );
    }

    #[test]
    fn musicbrainz_ids_read_same_as_and_external_identifiers() {
        let first = "5b11f4ce-a62d-471e-81fc-a69a8278c7da";
        let second = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
        let third = "00000000-0000-4000-8000-000000000001";
        let artist: JbArtist = serde_json::from_value(json!({
            "identifier": "jambase:1",
            "name": "The Band",
            "sameAs": [
                {"identifier": "musicbrainz",
                 "url": format!("https://musicbrainz.org/artist/{}", first.to_uppercase())},
                {"identifier": "website", "url": "https://example.com/artist"},
                {"identifier": "musicbrainz",
                 "url": format!("https://musicbrainz.org/artist/{second}/?x=1")},
                {"identifier": "musicbrainz",
                 "url": format!("https://musicbrainz.org/artist/{first}")}
            ],
            "x-externalIdentifiers": [
                {"source": "MusicBrainz", "identifier": format!("  {}  ", third.to_uppercase())},
                {"source": "spotify", "identifier": "spotify-id"},
                {"source": "musicbrainz", "identifier": "not-an-mbid"}
            ]
        }))
        .unwrap();
        assert_eq!(
            artist.musicbrainz_ids(),
            vec![first.to_owned(), second.to_owned(), third.to_owned()]
        );
    }

    #[test]
    fn normalize_and_classify_validate_jambase_ids_and_tombstones() {
        assert_eq!(
            normalize_jambase_id("  jambase:219057  ").as_deref(),
            Some("jambase:219057")
        );
        assert_eq!(
            normalize_jambase_id("219057").as_deref(),
            Some("jambase:219057")
        );
        for bad in [
            "",
            "   ",
            "jambase:",
            "jambase:a b",
            "jambase:a/b",
            "jambase:a\nb",
            "a-b",
            "musicbrainz:123",
        ] {
            assert_eq!(normalize_jambase_id(bad), None, "{bad:?}");
        }

        let live: JbArtist = serde_json::from_value(json!({
            "identifier": "jambase:1", "name": "Live"
        }))
        .unwrap();
        assert!(matches!(
            classify_artist(live),
            Ok(ArtistAnswer::Live { id, .. }) if id == "jambase:1"
        ));
        let merged: JbArtist = serde_json::from_value(json!({
            "identifier": "jambase:1", "deletionStatus": "merged", "mergedInto": "jambase:2"
        }))
        .unwrap();
        assert!(matches!(
            classify_artist(merged),
            Ok(ArtistAnswer::Merged { target_id }) if target_id == "jambase:2"
        ));
        let self_merge: JbArtist = serde_json::from_value(json!({
            "identifier": "jambase:1", "deletionStatus": "merged", "mergedInto": "jambase:1"
        }))
        .unwrap();
        assert!(matches!(
            classify_artist(self_merge),
            Ok(ArtistAnswer::Removed)
        ));
        let invalid_merge: JbArtist = serde_json::from_value(json!({
            "identifier": "jambase:1", "deletionStatus": "merged", "mergedInto": "bad/id"
        }))
        .unwrap();
        assert!(matches!(
            classify_artist(invalid_merge),
            Ok(ArtistAnswer::Removed)
        ));
        for status in ["deleted", "trashed", "archived"] {
            let tombstone: JbArtist = serde_json::from_value(json!({
                "identifier": "jambase:1", "deletionStatus": status
            }))
            .unwrap();
            assert!(matches!(
                classify_artist(tombstone),
                Ok(ArtistAnswer::Removed)
            ));
        }
        let invalid_live: JbArtist = serde_json::from_value(json!({
            "identifier": "bad/id", "name": "Live"
        }))
        .unwrap();
        assert!(matches!(
            classify_artist(invalid_live),
            Err(ProviderError::Invalid { .. })
        ));
    }

    #[test]
    fn search_query_replaces_pipes_and_sanitizes_typography() {
        assert_eq!(search_query("AC|DC"), "AC DC");
        assert_eq!(search_query("  A  |  B  "), "A B");
        assert_eq!(search_query("Rock ‘n’ Roll"), "Rock 'n' Roll");
        assert_eq!(search_query("   "), "");
    }

    #[test]
    fn search_pick_prefers_mbid_filters_tombstones_and_rejects_homonyms() {
        let artist = artist();
        let ours = &artist.mbid_lower;

        let by_mbid = pick_search_artist(
            &[
                candidate("jambase:1", "The Band", &[]),
                candidate("jambase:2", "Another Name", &[ours.as_str()]),
            ],
            &artist,
        )
        .expect("mbid match wins");
        assert_eq!(by_mbid.id, "jambase:2");
        assert_eq!(by_mbid.basis, MatchBasis::Mbid);

        let homonyms = [
            candidate("jambase:1", "The Band", &[]),
            candidate("jambase:2", "the band", &[]),
        ];
        assert!(
            pick_search_artist(&homonyms, &artist).is_none(),
            "two homonyms must be rejected"
        );

        let filtered = [
            candidate("jambase:3", "The Band", &[]),
            serde_json::from_value(json!({
                "identifier": "jambase:4", "name": "The Band", "deletionStatus": "deleted"
            }))
            .unwrap(),
            serde_json::from_value(json!({
                "identifier": "  ", "name": "The Band"
            }))
            .unwrap(),
            serde_json::from_value(json!({
                "identifier": "bad/id", "name": "The Band"
            }))
            .unwrap(),
        ];
        let picked = pick_search_artist(&filtered, &artist).expect("live valid candidate wins");
        assert_eq!(picked.id, "jambase:3");
        assert_eq!(picked.basis, MatchBasis::ExactName);

        let mut symbol_artist = artist.clone();
        symbol_artist.name = "$NOT".to_owned();
        assert!(
            pick_search_artist(&[candidate("jambase:5", "Not", &[])], &symbol_artist).is_none()
        );
        let picked = pick_search_artist(&[candidate("jambase:6", "$NOT", &[])], &symbol_artist)
            .expect("symbol names match strictly");
        assert_eq!(picked.id, "jambase:6");
    }
}
