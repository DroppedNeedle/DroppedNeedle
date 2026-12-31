//! Ticketmaster: an attraction whose external links carry our MBID wins.
//! Otherwise an exact-ish name match with no MBID at all; a name match
//! carrying a different MBID is vetoed. Phrase containment is never enough
//! ("Fontaines D.C. DJ Set" is not the band).

use droppedneedle_providers::error::ProviderError;
use droppedneedle_providers::ticketmaster::{SOURCE, TicketmasterClient, TmAttraction, TmEvent};
use droppedneedle_providers::{RequestPriority, WebAddress};

use super::{Resolution, rested};
use crate::concerts::matching::{
    Confidence, EventRow, MatchBasis, SweepArtist, match_exact_name_indices, parse_local_date,
    sanitize_search_query, strict_name_key,
};
use crate::concerts::models::{ConcertStatus, EventSource};

const PRIORITY: RequestPriority = RequestPriority::BackgroundSync;

/// The artist's attraction, by MBID or exact-ish name.
pub(super) async fn resolve(
    client: &TicketmasterClient,
    key: &str,
    artist: &SweepArtist,
) -> Result<Resolution, ProviderError> {
    if strict_name_key(&artist.name).is_empty() {
        return Ok(Resolution {
            basis: MatchBasis::None,
            ids: Vec::new(),
        });
    }
    rested(
        SOURCE,
        client.cooling_for(),
        client.resting_after_failures(),
        PRIORITY,
    )?;
    let query = sanitize_search_query(&artist.name);
    let attractions = client.search_attractions(key, &query, PRIORITY).await?;
    let (id, basis) = pick_attraction(&attractions, &artist.name, &artist.mbid_lower);
    Ok(Resolution {
        basis,
        ids: id.into_iter().collect(),
    })
}

/// Upcoming events for the resolved attraction, every page.
pub(super) async fn events(
    client: &TicketmasterClient,
    key: &str,
    artist: &SweepArtist,
    resolution: &Resolution,
) -> Result<Vec<EventRow>, ProviderError> {
    let Some(attraction_id) = resolution.ids.first() else {
        return Ok(Vec::new());
    };
    rested(
        SOURCE,
        client.cooling_for(),
        client.resting_after_failures(),
        PRIORITY,
    )?;
    let confidence = if resolution.basis == MatchBasis::Mbid {
        Confidence::Mbid
    } else {
        Confidence::Name
    };
    let events = client
        .events_for_attraction(key, attraction_id, PRIORITY)
        .await?;
    Ok(events
        .iter()
        .filter_map(|event| map_event(event, artist, confidence))
        .collect())
}

/// Resolve the attraction for an artist.
fn pick_attraction(
    attractions: &[TmAttraction],
    artist_name: &str,
    artist_mbid_lower: &str,
) -> (Option<String>, MatchBasis) {
    if let Some(found) = attractions.iter().find(|attraction| {
        !attraction.id.trim().is_empty()
            && attraction
                .musicbrainz_ids()
                .iter()
                .any(|id| id == artist_mbid_lower)
    }) {
        return (Some(found.id.trim().to_owned()), MatchBasis::Mbid);
    }
    let eligible: Vec<&TmAttraction> = attractions
        .iter()
        .filter(|attraction| {
            !attraction.id.trim().is_empty() && attraction.musicbrainz_ids().is_empty()
        })
        .collect();
    let matches = match_exact_name_indices(
        artist_name,
        eligible.iter().map(|attraction| attraction.name.as_str()),
    );
    match matches.as_slice() {
        [index] => (
            Some(eligible[*index].id.trim().to_owned()),
            MatchBasis::ExactName,
        ),
        [] => (None, MatchBasis::None),
        _ => {
            tracing::debug!(
                artist = %artist_name,
                matches = matches.len(),
                "ticketmaster name match is ambiguous"
            );
            (None, MatchBasis::None)
        }
    }
}

/// A coordinate string as a finite float.
fn parse_coord(value: Option<&str>) -> Option<f64> {
    value?.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Map one event. Dateless (TBA) events are dropped: a city
/// and date feed cannot place them.
fn map_event(event: &TmEvent, artist: &SweepArtist, confidence: Confidence) -> Option<EventRow> {
    let dates = event.dates.as_ref();
    let start = dates.and_then(|dates| dates.start.as_ref());
    let local_date = start
        .and_then(|start| start.local_date.as_deref())
        .and_then(parse_local_date)?;
    let status_code = dates
        .and_then(|dates| dates.status.as_ref())
        .and_then(|status| status.code.as_deref())
        .unwrap_or("")
        .to_lowercase();
    let status = match status_code.as_str() {
        "cancelled" | "canceled" => ConcertStatus::Cancelled,
        "rescheduled" | "postponed" => ConcertStatus::Rescheduled,
        _ => ConcertStatus::Scheduled,
    };
    let venue = event
        .embedded
        .as_ref()
        .and_then(|embedded| embedded.venues.first());
    let location = venue.and_then(|venue| venue.location.as_ref());
    Some(EventRow {
        source: EventSource::Ticketmaster,
        source_event_id: event.id.clone(),
        artist_mbid_lower: artist.mbid_lower.clone(),
        artist_name: artist.name.clone(),
        event_name: event.name.clone(),
        local_date,
        status,
        confidence,
        venue_name: venue.and_then(|venue| venue.name.clone()),
        city: venue
            .and_then(|venue| venue.city.as_ref())
            .and_then(|city| city.name.clone()),
        region: venue
            .and_then(|venue| venue.state.as_ref())
            .and_then(|state| state.name.clone()),
        country_code: venue
            .and_then(|venue| venue.country.as_ref())
            .and_then(|country| country.country_code.clone()),
        latitude: parse_coord(location.and_then(|loc| loc.latitude.as_deref())),
        longitude: parse_coord(location.and_then(|loc| loc.longitude.as_deref())),
        start_text: start.and_then(|start| start.date_time.clone()),
        ticket_url: event
            .url
            .as_deref()
            .and_then(WebAddress::parse)
            .map(String::from),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use droppedneedle_providers::ticketmaster::TmExternalId;

    fn attraction(id: &str, name: &str, mbids: &[&str]) -> TmAttraction {
        let links = (!mbids.is_empty()).then(|| {
            HashMap::from([(
                "musicbrainz".to_owned(),
                mbids
                    .iter()
                    .map(|mbid| TmExternalId {
                        id: Some((*mbid).to_owned()),
                    })
                    .collect(),
            )])
        });
        TmAttraction {
            id: id.to_owned(),
            name: name.to_owned(),
            external_links: links,
        }
    }

    // The resolution rules decide whose gigs a user sees; a regression here
    // silently shows tribute acts or hides the real band.
    #[test]
    fn tm_resolution_prefers_mbid_and_vetoes_conflicting_names() {
        let ours = "aaaaaaaa-0000-0000-0000-000000000001";
        let found = pick_attraction(
            &[
                attraction("dj", "Fontaines D.C. DJ Set", &[]),
                attraction("real", "Fontaines DC", &[ours]),
            ],
            "Fontaines D.C.",
            ours,
        );
        assert_eq!(found, (Some("real".to_owned()), MatchBasis::Mbid));

        let vetoed = pick_attraction(
            &[attraction("other", "Fontaines D.C.", &["bbbb"])],
            "Fontaines D.C.",
            ours,
        );
        assert_eq!(vetoed, (None, MatchBasis::None));

        let by_name = pick_attraction(
            &[attraction("named", "fontaines dc", &[])],
            "Fontaines D.C.",
            ours,
        );
        assert_eq!(by_name, (Some("named".to_owned()), MatchBasis::ExactName));
    }

    #[test]
    fn tm_resolution_rejects_homonyms_blank_ids_and_symbol_collisions() {
        let ours = "aaaaaaaa-0000-0000-0000-000000000001";
        let homonyms = [
            attraction("one", "The Band", &[]),
            attraction("two", "the band", &[]),
        ];
        assert_eq!(
            pick_attraction(&homonyms, "The Band", ours),
            (None, MatchBasis::None)
        );

        let blank_id = [
            attraction("  ", "The Band", &[ours]),
            attraction("real", "The Band", &[]),
        ];
        assert_eq!(
            pick_attraction(&blank_id, "The Band", ours),
            (Some("real".to_owned()), MatchBasis::ExactName)
        );
        let trimmed = [attraction("  real  ", "The Band", &[])];
        assert_eq!(
            pick_attraction(&trimmed, "The Band", ours),
            (Some("real".to_owned()), MatchBasis::ExactName)
        );

        assert_eq!(
            pick_attraction(&[attraction("not", "Not", &[])], "$NOT", ours),
            (None, MatchBasis::None)
        );
        assert_eq!(
            pick_attraction(&[attraction("symbol", "$NOT", &[])], "$NOT", ours),
            (Some("symbol".to_owned()), MatchBasis::ExactName)
        );
        assert_eq!(
            pick_attraction(&[attraction("bjork", "Bjork", &[])], "Björk", ours),
            (Some("bjork".to_owned()), MatchBasis::ExactName)
        );
        assert_eq!(
            pick_attraction(
                &[
                    attraction("plain", "44", &[]),
                    attraction("plus", "+44", &[])
                ],
                "+44",
                ours
            ),
            (Some("plus".to_owned()), MatchBasis::ExactName)
        );
    }
}
