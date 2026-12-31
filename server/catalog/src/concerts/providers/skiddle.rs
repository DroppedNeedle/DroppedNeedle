//! Skiddle: exact-ish name equality only, keeping every matching id
//! (Skiddle lists some acts more than once). "Fontaines CD" is a tribute.
//! Skiddle carries no MBIDs, so every row is a name match.

use std::collections::HashMap;

use droppedneedle_providers::error::ProviderError;
use droppedneedle_providers::skiddle::{SOURCE, SkiddleArtist, SkiddleClient, SkiddleEvent};
use droppedneedle_providers::{RequestPriority, WebAddress};

use super::{Resolution, rested};
use crate::concerts::matching::{
    Confidence, EventRow, MatchBasis, SweepArtist, match_exact_name_indices, parse_local_date,
    sanitize_search_query, strict_name_key,
};
use crate::concerts::models::{ConcertStatus, EventSource};

const PRIORITY: RequestPriority = RequestPriority::BackgroundSync;
/// Most Skiddle act ids kept for one artist.
const MAX_IDS_PER_ARTIST: usize = 5;

/// Every Skiddle act whose name matches the artist's.
pub(super) async fn resolve(
    client: &SkiddleClient,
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
    let candidates = client.search_artists(key, &query, PRIORITY).await?;
    let ids = pick_ids(&candidates, &artist.name);
    let basis = if ids.is_empty() {
        MatchBasis::None
    } else {
        MatchBasis::ExactName
    };
    Ok(Resolution { basis, ids })
}

/// Upcoming events for every resolved id.
pub(super) async fn events(
    client: &SkiddleClient,
    key: &str,
    artist: &SweepArtist,
    resolution: &Resolution,
) -> Result<Vec<EventRow>, ProviderError> {
    // Duplicate Skiddle ids for one act return the same events; the last
    // copy of a listing wins.
    let mut by_listing: HashMap<String, EventRow> = HashMap::new();
    for id in &resolution.ids {
        rested(
            SOURCE,
            client.cooling_for(),
            client.resting_after_failures(),
            PRIORITY,
        )?;
        for event in client.events_for_artist(key, id, PRIORITY).await? {
            if let Some(row) = map_event(&event, artist) {
                by_listing.insert(row.source_event_id.clone(), row);
            }
        }
    }
    Ok(by_listing.into_values().collect())
}

/// Every non-blank id whose name matches exact-ish, deduplicated in order
/// and capped at [`MAX_IDS_PER_ARTIST`].
fn pick_ids(artists: &[SkiddleArtist], artist_name: &str) -> Vec<String> {
    let matches = match_exact_name_indices(
        artist_name,
        artists.iter().map(|artist| artist.name.as_str()),
    );
    let mut ids = Vec::new();
    for index in matches {
        let id = artists[index].id.trim();
        if id.is_empty() || ids.iter().any(|seen| seen == id) {
            continue;
        }
        ids.push(id.to_owned());
        if ids.len() >= MAX_IDS_PER_ARTIST {
            break;
        }
    }
    ids
}

/// Map one event.
fn map_event(event: &SkiddleEvent, artist: &SweepArtist) -> Option<EventRow> {
    let local_date = event.date.as_deref().and_then(parse_local_date)?;
    let status = if event.is_cancelled() {
        ConcertStatus::Cancelled
    } else if event.is_rescheduled() {
        ConcertStatus::Rescheduled
    } else {
        ConcertStatus::Scheduled
    };
    let venue = event.venue.as_ref();
    let ticket_url = event
        .ticket_url
        .as_deref()
        .and_then(WebAddress::parse)
        .or_else(|| event.link.as_deref().and_then(WebAddress::parse))
        .map(String::from);
    Some(EventRow {
        source: EventSource::Skiddle,
        source_event_id: event.id.clone(),
        artist_mbid_lower: artist.mbid_lower.clone(),
        artist_name: artist.name.clone(),
        event_name: event.eventname.clone(),
        local_date,
        status,
        confidence: Confidence::Name,
        venue_name: venue.and_then(|venue| venue.name.clone()),
        city: venue.and_then(|venue| venue.town.clone()),
        region: venue.and_then(|venue| venue.region.clone()),
        country_code: venue.and_then(|venue| venue.country.clone()),
        latitude: venue
            .and_then(|venue| venue.latitude)
            .filter(|v| v.is_finite()),
        longitude: venue
            .and_then(|venue| venue.longitude)
            .filter(|v| v.is_finite()),
        start_text: event.startdate.clone(),
        ticket_url,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn act(id: &str, name: &str) -> SkiddleArtist {
        SkiddleArtist {
            id: id.to_owned(),
            name: name.to_owned(),
            spotifyartisturl: None,
        }
    }

    #[test]
    fn pick_ids_drops_blanks_dedupes_and_caps() {
        let artists = [
            act("  ", "The Band"),
            act(" 55 ", "The Band"),
            act("56", "the band"),
            act("55", "The Band"),
            act("57", "The Band"),
            act("58", "The Band"),
            act("59", "The Band"),
            act("60", "The Band"),
            act("61", "The Band"),
            act("bad", "The Bland"),
        ];
        assert_eq!(
            pick_ids(&artists, "The Band"),
            vec![
                "55".to_owned(),
                "56".to_owned(),
                "57".to_owned(),
                "58".to_owned(),
                "59".to_owned()
            ]
        );
        assert!(pick_ids(&[act("not", "Not")], "$NOT").is_empty());
        assert_eq!(
            pick_ids(&[act("sym", "$NOT")], "$NOT"),
            vec!["sym".to_owned()]
        );
    }
}
