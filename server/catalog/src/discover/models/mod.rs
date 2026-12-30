//! Discover and home DTOs for `/api/v3`.
//!
//! Album and artist rows are the catalog's [`AlbumRef`] and [`ArtistRef`],
//! so a row reads the same on every page. Fields with a closed set of
//! values are enums.

mod home;
mod page;
mod radio;
mod weekly;

pub use {home::*, page::*, radio::*, weekly::*};

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub use super::feedback::{FeedbackKind, FeedbackTarget};
pub use super::health::PageHealth;
pub use super::record::{MadeFrom, PickEvent};
pub use super::sections::{SectionKey, SectionZone};
pub use super::tunings::TuningKind;
pub use crate::metadata::models::{AlbumRef, ArtistRef};
pub use droppedneedle_kernel::runtime_config::sections::ListenSource;

// ---------------------------------------------------------------------------
// Shared section items
// ---------------------------------------------------------------------------

/// One track inside a section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TrackRef {
    /// Track title.
    pub title: String,
    /// MusicBrainz recording id, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub musicbrainz_id: Option<String>,
    /// Artist name, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist_name: Option<String>,
    /// The artist's MusicBrainz id, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist_id: Option<String>,
    /// Album title, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_name: Option<String>,
    /// Listen or play count behind the row, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_count: Option<i64>,
    /// Last listen timestamp (RFC 3339), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listened_at: Option<String>,
    /// Cover URL, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
    /// Local library album id, when the track belongs to a live library album.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_album_id: Option<String>,
    /// Local library artist id, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_artist_id: Option<String>,
}

/// One genre inside a section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GenreRef {
    /// Genre name.
    pub name: String,
    /// Listen or play count behind the row, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_count: Option<i64>,
    /// Owned artists tagged with this genre, when counted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist_count: Option<i64>,
    /// MusicBrainz id of the seed artist behind the row, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist_id: Option<String>,
}

/// One row inside a section, tagged by `kind`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SectionItem {
    /// An artist row.
    Artist(ArtistRef),
    /// An album row.
    Album(AlbumRef),
    /// A track row.
    Track(TrackRef),
    /// A genre row.
    Genre(GenreRef),
}

/// What a section's rows are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SectionKind {
    /// Artist rows.
    Artists,
    /// Album rows.
    Albums,
    /// Track rows.
    Tracks,
    /// Genre rows.
    Genres,
}

/// Where a shelf's rows came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ShelfSource {
    /// ListenBrainz.
    Listenbrainz,
    /// The user's Jellyfin server.
    Jellyfin,
    /// MusicBrainz.
    Musicbrainz,
    /// The native library.
    Library,
    /// The user's own plays in DroppedNeedle.
    Local,
}

impl From<ListenSource> for ShelfSource {
    fn from(source: ListenSource) -> Self {
        match source {
            ListenSource::Listenbrainz => Self::Listenbrainz,
        }
    }
}

/// The seed a radio shelf or plan starts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RadioSeedKind {
    /// An artist MBID.
    Artist,
    /// A release-group MBID.
    Album,
    /// A genre name.
    Genre,
    /// A list of seed rows (radio plans only).
    Items,
    /// A library track id (radio plans only).
    Track,
    /// A playlist id (radio plans only).
    Playlist,
}

impl RadioSeedKind {
    /// Wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Artist => "artist",
            Self::Album => "album",
            Self::Genre => "genre",
            Self::Items => "items",
            Self::Track => "track",
            Self::Playlist => "playlist",
        }
    }
}

/// A titled shelf of rows: the unit both home and discover render.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ChartSection {
    /// Shelf title.
    pub title: String,
    /// What the rows are.
    #[serde(rename = "type")]
    pub kind: SectionKind,
    /// Shelf rows.
    pub items: Vec<SectionItem>,
    /// Where the rows came from, when the shelf names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ShelfSource>,
    /// Explanation shown in place of rows when the shelf could not fill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_message: Option<String>,
    /// Radio seed kind, when the shelf is playable as radio.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radio_seed_type: Option<RadioSeedKind>,
    /// Radio seed id, when playable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radio_seed_id: Option<String>,
}

/// A service a connect-a-service card points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PromptService {
    /// ListenBrainz.
    Listenbrainz,
    /// Jellyfin.
    Jellyfin,
    /// A download client.
    DownloadClient,
}

/// A card nudging the user to connect a service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ServicePrompt {
    /// The service to connect.
    pub service: PromptService,
    /// Card title.
    pub title: String,
    /// Card body.
    pub description: String,
    /// Icon name.
    pub icon: String,
    /// Feature bullets.
    pub features: Vec<String>,
}

/// Which integrations back the shelves right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct IntegrationStatus {
    /// ListenBrainz reads are switched on for this server. The home page's
    /// copy is also false while the person has no ListenBrainz link.
    pub listenbrainz: bool,
    /// A Jellyfin source is connected.
    pub jellyfin: bool,
    /// A download client is configured.
    pub download_client: bool,
    /// YouTube playback is configured.
    pub youtube: bool,
    /// The admin has switched Last.fm on for this server.
    pub lastfm: bool,
    /// A Navidrome source is connected.
    pub navidrome: bool,
    /// The YouTube data API (quota'd) is configured.
    pub youtube_api: bool,
    /// A Plex source is connected.
    pub plex: bool,
    /// The native library has files.
    pub library: bool,
    /// Local files back playback. Home-only; discover leaves it false.
    pub localfiles: bool,
    /// Sound analysis is switched on for this server.
    pub sound_analysis: bool,
    /// Speaker playback (such as local Sonos) is switched on for this server.
    pub speakers: bool,
}

/// One track of the weekly exploration playlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WeeklyTrack {
    /// Track title.
    pub title: String,
    /// Artist name.
    pub artist_name: String,
    /// Album title.
    pub album_name: String,
    /// MusicBrainz recording id, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_mbid: Option<String>,
    /// MusicBrainz artist id, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist_mbid: Option<String>,
    /// MusicBrainz release-group id, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_group_mbid: Option<String>,
    /// Cover art URL, when resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
    /// Duration in milliseconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
}

/// The weekly exploration playlist shelf.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WeeklyExploration {
    /// Shelf title.
    pub title: String,
    /// Playlist date (`YYYY-MM-DD`).
    pub playlist_date: String,
    /// Playlist tracks in order.
    pub tracks: Vec<WeeklyTrack>,
    /// Provider playlist URL, when there is one.
    pub source_url: String,
}
