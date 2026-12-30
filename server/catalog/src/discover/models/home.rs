//! Home page, genre detail, and chart range DTOs for `/api/v3`.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{AlbumRef, ArtistRef, IntegrationStatus, PageSection, ServicePrompt};

// ---------------------------------------------------------------------------
// Home
// ---------------------------------------------------------------------------

/// How a genre's mosaic art is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArtworkKind {
    /// A collage of owned covers.
    Collage,
    /// A flat gradient.
    Gradient,
}

/// Genre mosaic art: a collage of owned covers or a flat gradient.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GenreArtwork {
    /// How the art is drawn.
    pub kind: ArtworkKind,
    /// Artwork schema version.
    pub version: String,
    /// Owned covers composing the collage (empty for gradients).
    pub albums: Vec<GenreArtworkAlbum>,
}

/// One cover inside a genre collage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GenreArtworkAlbum {
    /// Native album id.
    pub album_id: String,
    /// Album title.
    pub album_title: String,
    /// Cover revision for cache busting.
    pub cover_version: i64,
    /// Album artist name, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_artist_name: Option<String>,
}

/// Home's way into Discover: the person's newest set, with the first pick
/// they have not answered, or none once every pick is answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DiscoverPreview {
    /// The ISO week number of the set's first day.
    pub week_number: i64,
    /// When the next set comes out (unix ms).
    pub next_set_at: i64,
    /// The set's albums, in pick order.
    pub albums: Vec<AlbumRef>,
    /// The first pick not answered yet; null once every pick is answered.
    #[serde(default)]
    pub next: Option<TeaserPick>,
}

/// The pick Home's teaser shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TeaserPick {
    /// Its place in the set, from 1.
    pub pick_no: i64,
    /// The album, with its year and type.
    pub album: AlbumRef,
    /// Why it is in the set, as shown when the set was built.
    pub reason: String,
}

/// Home: its sections, in page order, plus the page-level fields. A
/// section with no rows is left out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct HomeResponse {
    /// The sections, in page order.
    pub sections: Vec<PageSection>,
    /// Connect-a-service cards.
    pub service_prompts: Vec<ServicePrompt>,
    /// Integration availability behind the shelves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_status: Option<IntegrationStatus>,
    /// Discover teaser: the newest set's next pick. Not sent while the
    /// person has no set, nor while a new set is due and every pick of the
    /// last one is answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discover_preview: Option<DiscoverPreview>,
    /// True while a fuller build runs in the background (the UI polls).
    pub refreshing: bool,
}

/// Owned plus popular rows behind one genre page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GenreDetailResponse {
    /// Genre name as requested.
    pub genre: String,
    /// Mosaic art for the genre.
    pub genre_artwork: GenreArtwork,
    /// Owned rows for the genre.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library: Option<GenreLibrarySection>,
    /// Popular rows for the genre.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub popular: Option<GenrePopularSection>,
    /// Total popular rows, when counted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_count: Option<i64>,
}

/// Owned artists and albums for a genre.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GenreLibrarySection {
    /// Owned artists.
    pub artists: Vec<ArtistRef>,
    /// Owned albums.
    pub albums: Vec<AlbumRef>,
    /// Total owned artists.
    pub artist_count: i64,
    /// Total owned albums.
    pub album_count: i64,
}

/// Popular artists and albums for a genre.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GenrePopularSection {
    /// Popular artists.
    pub artists: Vec<ArtistRef>,
    /// Popular albums.
    pub albums: Vec<AlbumRef>,
    /// More artists behind the offsets.
    pub has_more_artists: bool,
    /// More albums behind the offsets.
    pub has_more_albums: bool,
}

// ---------------------------------------------------------------------------
// Charts
// ---------------------------------------------------------------------------

/// A listening-statistics window: the chart pages' `range`, and the
/// ListenBrainz statistics range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum StatsRange {
    /// This week.
    #[default]
    ThisWeek,
    /// This month.
    ThisMonth,
    /// This year.
    ThisYear,
    /// All time.
    AllTime,
}

impl StatsRange {
    /// Parse a `range` query value. Unknown values fail rather than fall
    /// back, which would hide client bugs.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "this_week" => Some(Self::ThisWeek),
            "this_month" => Some(Self::ThisMonth),
            "this_year" => Some(Self::ThisYear),
            "all_time" => Some(Self::AllTime),
            _ => None,
        }
    }

    /// Wire spelling, which is also ListenBrainz's.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ThisWeek => "this_week",
            Self::ThisMonth => "this_month",
            Self::ThisYear => "this_year",
            Self::AllTime => "all_time",
        }
    }

    /// Human label.
    pub fn label(self) -> &'static str {
        match self {
            Self::ThisWeek => "This Week",
            Self::ThisMonth => "This Month",
            Self::ThisYear => "This Year",
            Self::AllTime => "All Time",
        }
    }
}

/// One page of a ranked chart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ChartPage<T> {
    /// Range behind this page.
    pub range_key: StatsRange,
    /// Human range label.
    pub label: String,
    /// Ranked rows for the page.
    pub items: Vec<T>,
    /// Offset behind this page.
    pub offset: i64,
    /// Limit behind this page.
    pub limit: i64,
    /// True when more rows follow.
    pub has_more: bool,
}
