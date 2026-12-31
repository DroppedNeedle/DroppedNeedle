//! JamBase Data API v3 wire shapes (schema.org-style JSON-LD).
//!
//! Tolerant of unknown fields: serde skips what is not declared. Identity is
//! required, so an artist without its `identifier`, and an event without its
//! `identifier` or `@type`, fail decoding. A TBA event's `startDate` may be
//! absent or null and is dropped per event. An event type or status this
//! client does not name decodes as `Other`, so a caller can skip it instead
//! of losing the whole answer. Every other field is `Option` or an empty
//! list; an explicit null list decodes as empty.
//!
//! Shapes checked against the live API on 2026-12-14. The terms forbid
//! redistributing JamBase data, so the fixtures in `tests/fixtures/jambase/`
//! are hand-written in these shapes, not recordings.
//!
//! - `startDate` is venue-local without an offset (`2027-03-14T20:00:00`);
//!   festivals carry a date only (`2027-07-02`). `x-timezone` on the
//!   address names the venue's zone.
//! - Ids are prefixed strings such as `jambase:219057`.
//! - Vendor fields carry an `x-` prefix.

use droppedneedle_kernel::text::normalize_mbid;
use serde::{Deserialize, Deserializer};

/// Decode an explicit JSON `null` as the type's default (an empty list).
fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// `GET /artists/id/musicbrainz:<mbid>?expandUpcomingEvents=true`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ArtistAnswer {
    /// The artist, events inline.
    pub artist: JbArtist,
}

/// `GET /artists?artistName=<name>&perPage=25`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ArtistsSearchAnswer {
    /// Matching artists.
    #[serde(default, deserialize_with = "null_as_default")]
    pub artists: Vec<JbArtist>,
}

/// The body of a refused request. Only the codes are read.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ErrorAnswer {
    /// The refusals.
    #[serde(default, deserialize_with = "null_as_default")]
    pub errors: Vec<ErrorCode>,
}

/// One refusal's code, such as `identifier_invalid`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ErrorCode {
    /// JamBase's error code.
    pub code: String,
}

/// One artist with its upcoming events.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct JbArtist {
    /// JamBase artist id, such as `jambase:219057`.
    pub identifier: String,
    /// Artist name.
    #[serde(default)]
    pub name: Option<String>,
    /// The artist's ids at other sources, MusicBrainz among them.
    #[serde(default, rename = "sameAs", deserialize_with = "null_as_default")]
    pub same_as: Vec<JbSameAs>,
    /// Vendor-supplied external ids, `x-externalIdentifiers`.
    #[serde(
        default,
        rename = "x-externalIdentifiers",
        deserialize_with = "null_as_default"
    )]
    pub external_identifiers: Vec<JbExternalIdentifier>,
    /// Whether this entity is a deleted, trashed or merged tombstone.
    #[serde(default, rename = "deletionStatus")]
    pub deletion_status: Option<JbDeletionStatus>,
    /// The JamBase id a merged artist points at.
    #[serde(default, rename = "mergedInto")]
    pub merged_into: Option<String>,
    /// How many upcoming events JamBase lists for the artist.
    #[serde(default, rename = "x-numUpcomingEvents")]
    pub upcoming_events: Option<u32>,
    /// The upcoming events.
    #[serde(default, deserialize_with = "null_as_default")]
    pub events: Vec<JbEvent>,
}

impl JbArtist {
    /// Valid, lowercase MusicBrainz artist ids carried by `sameAs` and
    /// `x-externalIdentifiers`, deduplicated in order.
    #[must_use]
    pub fn musicbrainz_ids(&self) -> Vec<String> {
        let mut ids = Vec::new();
        let mut push = |raw: &str| {
            if let Some(id) = normalize_mbid(raw)
                && !ids.contains(&id)
            {
                ids.push(id);
            }
        };
        for link in &self.same_as {
            if let Some(id) = link.url.as_deref().and_then(musicbrainz_artist_url_id) {
                push(&id);
            }
        }
        for link in &self.external_identifiers {
            if link
                .source
                .as_deref()
                .is_some_and(|source| source.eq_ignore_ascii_case("musicbrainz"))
                && let Some(raw) = link.identifier.as_deref()
            {
                push(raw);
            }
        }
        ids
    }
}

/// The MusicBrainz UUID from a `musicbrainz.org/artist/<uuid>` URL.
fn musicbrainz_artist_url_id(url: &str) -> Option<String> {
    let lower = url.to_ascii_lowercase();
    let marker = "musicbrainz.org/artist/";
    let start = lower.find(marker)? + marker.len();
    let rest = &url[start..];
    let end = rest
        .find(|ch: char| matches!(ch, '/' | '?' | '#' | ' '))
        .unwrap_or(rest.len());
    normalize_mbid(&rest[..end])
}

/// The artist at another source.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct JbSameAs {
    /// The source, such as `musicbrainz`.
    #[serde(default)]
    pub identifier: Option<String>,
    /// The artist's page there.
    #[serde(default)]
    pub url: Option<String>,
}

/// An artist id at another source from `x-externalIdentifiers`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct JbExternalIdentifier {
    /// The source, such as `musicbrainz`.
    #[serde(default)]
    pub source: Option<String>,
    /// The artist's id there.
    #[serde(default)]
    pub identifier: Option<String>,
}

/// Whether an artist entity is a tombstone, from `deletionStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JbDeletionStatus {
    /// Deleted from JamBase.
    Deleted,
    /// Moved to the trash.
    Trashed,
    /// Merged into another artist.
    Merged,
    /// A status this client does not name.
    #[serde(other)]
    Other,
}

/// What kind of event, from `@type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum JbEventType {
    /// One show.
    Concert,
    /// A festival, dated by day.
    Festival,
    /// A type this client does not read; skip the event.
    #[serde(other)]
    Other,
}

/// Whether the event goes ahead, from `eventStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JbEventStatus {
    /// Going ahead as dated.
    Scheduled,
    /// Put off with no new date yet.
    Postponed,
    /// Moved to the date now listed.
    Rescheduled,
    /// Called off.
    Cancelled,
    /// A status this client does not name.
    #[serde(other)]
    Other,
}

/// One upcoming event.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct JbEvent {
    /// Concert, Festival, or a type to skip.
    #[serde(rename = "@type")]
    pub kind: JbEventType,
    /// JamBase event id.
    pub identifier: String,
    /// Venue-local start without an offset; a date only for festivals. A TBA
    /// event may carry null or omit it.
    #[serde(default, rename = "startDate")]
    pub start_date: Option<String>,
    /// Venue-local end, in the same form as the start.
    #[serde(default, rename = "endDate")]
    pub end_date: Option<String>,
    /// Event title.
    #[serde(default)]
    pub name: Option<String>,
    /// JamBase event page.
    #[serde(default)]
    pub url: Option<String>,
    /// Whether the event goes ahead.
    #[serde(default, rename = "eventStatus")]
    pub status: Option<JbEventStatus>,
    /// The venue.
    #[serde(default)]
    pub location: Option<JbVenue>,
    /// Ticket links.
    #[serde(default, deserialize_with = "null_as_default")]
    pub offers: Vec<JbOffer>,
    /// The lineup.
    #[serde(default, deserialize_with = "null_as_default")]
    pub performer: Vec<JbPerformer>,
}

/// An event venue.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct JbVenue {
    /// Venue name.
    #[serde(default)]
    pub name: Option<String>,
    /// JamBase venue id.
    #[serde(default)]
    pub identifier: Option<String>,
    /// Postal address.
    #[serde(default)]
    pub address: Option<JbAddress>,
    /// Coordinates.
    #[serde(default)]
    pub geo: Option<JbGeo>,
}

/// A venue's address.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct JbAddress {
    /// Town or city.
    #[serde(default, rename = "addressLocality")]
    pub locality: Option<String>,
    /// State or region.
    #[serde(default, rename = "addressRegion")]
    pub region: Option<JbRegion>,
    /// Country.
    #[serde(default, rename = "addressCountry")]
    pub country: Option<JbCountry>,
    /// The venue's IANA time zone, which `startDate` is local to.
    #[serde(default, rename = "x-timezone")]
    pub timezone: Option<String>,
}

/// A state or region.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct JbRegion {
    /// Region code, such as `CA`.
    #[serde(default)]
    pub identifier: Option<String>,
    /// Region name.
    #[serde(default)]
    pub name: Option<String>,
}

/// A country.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct JbCountry {
    /// ISO country code, such as `US`.
    #[serde(default)]
    pub identifier: Option<String>,
}

/// Venue coordinates in degrees.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct JbGeo {
    /// Latitude.
    #[serde(default)]
    pub latitude: Option<f64>,
    /// Longitude.
    #[serde(default)]
    pub longitude: Option<f64>,
}

/// Which ticket link an offer is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum JbOfferCategory {
    /// The primary seller.
    TicketingLinkPrimary,
    /// A resale market.
    TicketingLinkSecondary,
    /// A category this client does not name.
    #[serde(other)]
    Other,
}

/// One ticket link.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct JbOffer {
    /// Ticket page.
    #[serde(default)]
    pub url: Option<String>,
    /// Primary or secondary.
    #[serde(default)]
    pub category: Option<JbOfferCategory>,
    /// Who sells.
    #[serde(default)]
    pub seller: Option<JbSeller>,
}

/// A ticket seller.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct JbSeller {
    /// Seller id, such as `ticketmaster`.
    #[serde(default)]
    pub identifier: Option<String>,
}

/// One act on the lineup.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct JbPerformer {
    /// Act name.
    #[serde(default)]
    pub name: Option<String>,
    /// JamBase artist id.
    #[serde(default)]
    pub identifier: Option<String>,
    /// The day this act plays, for a festival.
    #[serde(default, rename = "x-performanceDate")]
    pub performance_date: Option<String>,
    /// Whether the act headlines.
    #[serde(default, rename = "x-isHeadliner")]
    pub headliner: Option<bool>,
}

/// `GET /quota`: the plan's calls for the current period. Remaining calls
/// and the period end are what a caller budgets by, so both are required.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct JbQuota {
    /// Plan name, such as `developer`.
    #[serde(default)]
    pub plan: Option<String>,
    /// Calls included in the period.
    #[serde(default)]
    pub quota: Option<i64>,
    /// Calls made this period.
    #[serde(default, rename = "usedCalls")]
    pub used_calls: Option<i64>,
    /// Calls left before overage billing starts.
    #[serde(rename = "remainingCalls")]
    pub remaining_calls: i64,
    /// Calls past the quota this period, billed as overage.
    #[serde(default, rename = "overageCalls")]
    pub overage_calls: Option<i64>,
    /// When the period started.
    #[serde(default, rename = "periodStart")]
    pub period_start: Option<String>,
    /// When the period ends and the quota resets.
    #[serde(rename = "periodEnd")]
    pub period_end: String,
}
