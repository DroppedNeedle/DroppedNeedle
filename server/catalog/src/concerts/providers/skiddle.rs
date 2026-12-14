//! Skiddle: exact-ish name equality only, keeping every matching id
//! (Skiddle lists some acts more than once). "Fontaines CD" is a tribute.
//! Skiddle carries no MBIDs, so every row is a name match.

use std::collections::HashMap;

use droppedneedle_providers::error::ProviderError;
use droppedneedle_providers::skiddle::{SOURCE, SkiddleArtist, SkiddleClient, SkiddleEvent};
use droppedneedle_providers::{RequestPriority, WebAddress};

use super::{Resolution, rested};
use crate::concerts::matching::{Confidence, EventRow, MatchBasis, SweepArtist, normalize_name};
use crate::concerts::models::{ConcertStatus, EventSource};

const PRIORITY: RequestPriority = RequestPriority::BackgroundSync;

/// Every Skiddle act whose name matches the artist's.
pub(super) async fn resolve(
    client: &SkiddleClient,
    key: &str,
    artist: &SweepArtist,
) -> Result<Resolution, ProviderError> {
    rested(
        SOURCE,
        client.cooling_for(),
        client.resting_after_failures(),
        PRIORITY,
    )?;
    let candidates = client.search_artists(key, &artist.name, PRIORITY).await?;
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

/// Every id whose name matches exact-ish.
fn pick_ids(artists: &[SkiddleArtist], artist_name: &str) -> Vec<String> {
    let target = normalize_name(artist_name);
    if target.is_empty() {
        return Vec::new();
    }
    artists
        .iter()
        .filter(|artist| normalize_name(&artist.name) == target)
        .map(|artist| artist.id.clone())
        .collect()
}

/// Map one event.
fn map_event(event: &SkiddleEvent, artist: &SweepArtist) -> Option<EventRow> {
    let local_date = event.date.clone().filter(|date| !date.is_empty())?;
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
