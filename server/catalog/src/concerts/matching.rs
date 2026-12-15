//! The source-independent rules behind the concerts feed.
//!
//! Each source resolves an artist to its own artist entity once (see
//! `providers`), never per event. When several sources list the same gig
//! for one artist, the feed keeps the MBID-grade match, ties going to the
//! admin's source order ([`dedupe`]).

use std::collections::HashMap;

use super::models::{ConcertStatus, EventCity, EventSource};

/// Two listings within this distance on the same date are one gig.
const DEDUPE_KM: f64 = 1.0;

/// One artist the sweep walks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SweepArtist {
    /// MBID as followed (original case).
    pub mbid: String,
    /// Lowercase MBID, the feed key.
    pub mbid_lower: String,
    /// Name used for source searches.
    pub name: String,
    /// Whether at least one user follows this artist (distinguishes followed
    /// acts from library-only additions in Library scope).
    pub followed: bool,
}

/// How an artist was resolved to a source's own artist entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchBasis {
    /// The source's entity carried our MBID.
    Mbid,
    /// Exact-ish name match with no conflicting MBID.
    ExactName,
    /// No presence on the source.
    None,
}

droppedneedle_kernel::spelled!(MatchBasis {
    Mbid => "mbid",
    ExactName => "exact_name",
    None => "none",
});

/// How sure the feed is that a row belongs to the artist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confidence {
    /// Matched through the MBID.
    Mbid,
    /// Matched by name.
    Name,
}

droppedneedle_kernel::spelled!(Confidence {
    Mbid => "mbid",
    Name => "name",
});

/// One feed row as a sweep produces it.
#[derive(Debug, Clone, PartialEq)]
pub struct EventRow {
    /// Source of the listing.
    pub source: EventSource,
    /// Listing id, unique per source.
    pub source_event_id: String,
    /// Lowercase artist MBID.
    pub artist_mbid_lower: String,
    /// Artist name.
    pub artist_name: String,
    /// Event title.
    pub event_name: String,
    /// Venue-local date, `YYYY-MM-DD`.
    pub local_date: String,
    /// Normalized status.
    pub status: ConcertStatus,
    /// Resolution basis.
    pub confidence: Confidence,
    /// Venue name.
    pub venue_name: Option<String>,
    /// Venue town or city.
    pub city: Option<String>,
    /// Venue region.
    pub region: Option<String>,
    /// Venue country code.
    pub country_code: Option<String>,
    /// Venue latitude.
    pub latitude: Option<f64>,
    /// Venue longitude.
    pub longitude: Option<f64>,
    /// The start as the source wrote it, relayed as given and never
    /// compared: Ticketmaster's absolute time, Skiddle's venue-local one.
    pub start_text: Option<String>,
    /// Ticket or listing link, only ever an http or https address.
    pub ticket_url: Option<String>,
}

/// A stored feed row joined to the artist MBID the caller sees.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredConcert {
    /// The row.
    pub event: EventRow,
    /// MBID for artist links: the follow's spelling, or lowercase in
    /// library scope.
    pub artist_mbid: String,
    /// When the row was first stored, unix milliseconds.
    pub first_seen: i64,
}

/// A stored concert inside one of the user's cities.
#[derive(Debug, Clone, PartialEq)]
pub struct MatchedConcert {
    /// The row and its MBID.
    pub concert: StoredConcert,
    /// The saved city it matched.
    pub matched_city: String,
    /// Distance in km rounded to one decimal; `None` for a city-name match.
    pub distance_km: Option<f64>,
}

/// Exact-ish name key: lowercase ASCII letters and digits only, so
/// "Fontaines D.C." equals "Fontaines DC" but not "Fontaines CD".
pub fn normalize_name(name: &str) -> String {
    name.to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .collect()
}

/// Great-circle distance in km.
pub fn haversine_km(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let radius = 6371.0;
    let (phi1, phi2) = (lat1.to_radians(), lat2.to_radians());
    let d_phi = (lat2 - lat1).to_radians();
    let d_lambda = (lon2 - lon1).to_radians();
    let a = (d_phi / 2.0).sin().powi(2) + phi1.cos() * phi2.cos() * (d_lambda / 2.0).sin().powi(2);
    // Float error can push `a` past 1 for near-antipodal pairs.
    2.0 * radius * a.clamp(0.0, 1.0).sqrt().asin()
}

/// Same local date and either the same folded venue name or venues within
/// [`DEDUPE_KM`].
pub(crate) fn same_gig(a: &EventRow, b: &EventRow) -> bool {
    if a.local_date != b.local_date {
        return false;
    }
    let name_a = normalize_name(a.venue_name.as_deref().unwrap_or(""));
    if !name_a.is_empty() && name_a == normalize_name(b.venue_name.as_deref().unwrap_or("")) {
        return true;
    }
    match (a.latitude, a.longitude, b.latitude, b.longitude) {
        (Some(lat_a), Some(lon_a), Some(lat_b), Some(lon_b)) => {
            haversine_km(lat_a, lon_a, lat_b, lon_b) <= DEDUPE_KM
        }
        _ => false,
    }
}

/// Collapse listings of one gig under one artist into the strongest
/// match, ties going to the source earlier in `order`. The kept row's
/// `first_seen` becomes its group's earliest, so a gig a second source
/// picks up later never reads as new. Returns date order.
pub fn dedupe(concerts: Vec<MatchedConcert>, order: &[EventSource]) -> Vec<MatchedConcert> {
    let rank = |matched: &MatchedConcert| {
        let event = &matched.concert.event;
        let source = order
            .iter()
            .position(|source| *source == event.source)
            .unwrap_or(order.len());
        (event.confidence != Confidence::Mbid, source)
    };
    let mut ranked = concerts;
    ranked.sort_by_key(rank);
    let mut kept: Vec<MatchedConcert> = Vec::with_capacity(ranked.len());
    let mut buckets: HashMap<(String, String), Vec<usize>> = HashMap::with_capacity(ranked.len());
    for matched in ranked {
        let key = (
            matched.concert.event.artist_mbid_lower.clone(),
            matched.concert.event.local_date.clone(),
        );
        let duplicate = buckets.get(&key).and_then(|indices| {
            indices
                .iter()
                .copied()
                .find(|&idx| same_gig(&kept[idx].concert.event, &matched.concert.event))
        });
        match duplicate {
            Some(idx) => {
                kept[idx].concert.first_seen =
                    kept[idx].concert.first_seen.min(matched.concert.first_seen);
            }
            None => {
                let idx = kept.len();
                kept.push(matched);
                buckets.entry(key).or_default().push(idx);
            }
        }
    }
    kept.sort_by(|a, b| {
        let (a, b) = (&a.concert.event, &b.concert.event);
        (&a.local_date, &a.event_name).cmp(&(&b.local_date, &b.event_name))
    });
    kept
}

/// Distance when the event falls in the city's radius, `Some(None)` for a
/// coordinate-less city-name match, `None` for no match.
fn match_city(event: &EventRow, city: &EventCity) -> Option<Option<f64>> {
    if let (Some(lat), Some(lon)) = (event.latitude, event.longitude) {
        let distance = haversine_km(city.latitude, city.longitude, lat, lon);
        return (distance <= city.radius_km).then_some(Some(distance));
    }
    let event_city = event.city.as_deref()?.trim().to_lowercase();
    (event_city == city.city_name.trim().to_lowercase()).then_some(None)
}

/// Keep the concerts inside any saved city, each tagged with its nearest
/// city. A name match counts as nearer than any distance.
pub fn filter_to_cities(concerts: Vec<StoredConcert>, cities: &[EventCity]) -> Vec<MatchedConcert> {
    concerts
        .into_iter()
        .filter_map(|concert| {
            let mut best: Option<(Option<f64>, &EventCity)> = None;
            for city in cities {
                let Some(distance) = match_city(&concert.event, city) else {
                    continue;
                };
                let closer = match (best, distance) {
                    (None, _) => true,
                    (Some((Some(current), _)), Some(candidate)) => candidate < current,
                    (Some((Some(_), _)), None) => true,
                    (Some((None, _)), _) => false,
                };
                if closer {
                    best = Some((distance, city));
                }
            }
            let (distance, city) = best?;
            Some(MatchedConcert {
                concert,
                matched_city: city.city_name.clone(),
                distance_km: distance.map(|km| (km * 10.0).round() / 10.0),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gig(
        source: EventSource,
        artist: &str,
        confidence: Confidence,
        first_seen: i64,
    ) -> MatchedConcert {
        MatchedConcert {
            concert: StoredConcert {
                event: EventRow {
                    source,
                    source_event_id: format!("{}-{artist}", source.as_str()),
                    artist_mbid_lower: artist.to_owned(),
                    artist_name: artist.to_owned(),
                    event_name: "Gig".to_owned(),
                    local_date: "2027-01-01".to_owned(),
                    status: ConcertStatus::Scheduled,
                    confidence,
                    venue_name: Some("The Hall".to_owned()),
                    city: None,
                    region: None,
                    country_code: None,
                    latitude: None,
                    longitude: None,
                    start_text: None,
                    ticket_url: None,
                },
                artist_mbid: artist.to_owned(),
                first_seen,
            },
            matched_city: "Town".to_owned(),
            distance_km: None,
        }
    }

    fn winners(kept: &[MatchedConcert]) -> Vec<(EventSource, &str, i64)> {
        kept.iter()
            .map(|m| {
                (
                    m.concert.event.source,
                    m.concert.event.artist_mbid_lower.as_str(),
                    m.concert.first_seen,
                )
            })
            .collect()
    }

    // Which listing a user sees for a gig: the MBID-grade match first, then
    // the admin's order; co-headliners stay apart; the earliest sighting
    // keeps a re-listed gig from reading as new.
    #[test]
    fn dedupe_prefers_match_strength_then_order() {
        let skiddle_first = [EventSource::Skiddle, EventSource::Ticketmaster];
        let kept = dedupe(
            vec![
                gig(EventSource::Skiddle, "a", Confidence::Name, 5),
                gig(EventSource::Ticketmaster, "a", Confidence::Mbid, 9),
                gig(EventSource::Skiddle, "b", Confidence::Name, 7),
            ],
            &skiddle_first,
        );
        assert_eq!(
            winners(&kept),
            [
                (EventSource::Ticketmaster, "a", 5),
                (EventSource::Skiddle, "b", 7)
            ]
        );

        let tied = vec![
            gig(EventSource::Ticketmaster, "a", Confidence::Name, 1),
            gig(EventSource::Skiddle, "a", Confidence::Name, 2),
        ];
        assert_eq!(
            winners(&dedupe(tied.clone(), &skiddle_first)),
            [(EventSource::Skiddle, "a", 1)]
        );
        assert_eq!(
            winners(&dedupe(tied, &EventSource::ALL)),
            [(EventSource::Ticketmaster, "a", 1)]
        );
    }
}
