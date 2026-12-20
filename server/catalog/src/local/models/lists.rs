//! Query parameters, sort/scope enums, and letter index shapes for library lists.

use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

/// Which way a list runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ListOrder {
    /// Smallest or earliest first.
    #[default]
    Asc,
    /// Largest or latest first.
    Desc,
}

impl ListOrder {
    /// Every allowed value of `ListOrder`.
    pub const ALL: [Self; 2] = [Self::Asc, Self::Desc];

    /// Stored SQLite spelling for `catalog_smart_playlists.sort_order`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Asc => "asc",
            Self::Desc => "desc",
        }
    }

    /// Decode a stored SQLite `sort_order` value.
    pub fn parse_db(raw: &str) -> Option<Self> {
        match raw {
            "asc" => Some(Self::Asc),
            "desc" => Some(Self::Desc),
            _ => None,
        }
    }

    /// True when descending.
    pub const fn is_desc(self) -> bool {
        matches!(self, Self::Desc)
    }
}

/// Which part of the server's albums a list shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LibraryViewKind {
    /// The caller's library.
    #[default]
    Mine,
    /// Every album the server holds.
    Server,
    /// The albums the server holds that the caller's library does not show.
    NotMine,
    /// The albums no one's library shows. Administrators only.
    Nobody,
}

impl LibraryViewKind {
    /// What tells a list over this part from the caller's own in a cursor;
    /// nothing for their own.
    pub(crate) const fn tag(self) -> &'static str {
        match self {
            Self::Mine => "",
            Self::Server => "/server",
            Self::NotMine => "/not-mine",
            Self::Nobody => "/nobody",
        }
    }
}

/// The part of the library a count or grouping reads.
#[derive(Debug, Clone, Copy, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ViewQuery {
    /// Default `mine`. `nobody` is for administrators.
    pub view: Option<LibraryViewKind>,
}

/// How the album list is sorted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AlbumListSort {
    /// All listeners' plays. Administrators only.
    ServerPlays,
    /// Title.
    Name,
    /// Import time.
    DateAdded,
    /// Release year, unknowns last.
    Year,
    /// Album artist.
    Artist,
    /// One shuffle per walk, kept across its pages.
    Random,
    /// Oldest imports first.
    Rediscover,
}

/// How the artist list is sorted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArtistListSort {
    /// Display name.
    Name,
    /// Albums the artist leads.
    AlbumCount,
    /// Albums the artist appears on without leading.
    AppearanceCount,
    /// The caller's plays filed under the artist.
    MyPlays,
    /// Server-wide plays filed under the artist. Administrators only.
    ServerPlays,
    /// First import time.
    DateAdded,
}

/// Which artists the artist list covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArtistListScope {
    /// Every credited artist.
    All,
    /// Artists leading at least one album.
    AlbumArtists,
    /// Artists appearing without leading, and album artists who also
    /// appear on albums someone else leads.
    Contributors,
}

/// How the track list is sorted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrackListSort {
    /// All listeners' plays. Administrators only.
    ServerPlays,
    /// Title.
    Title,
    /// Import time.
    DateAdded,
    /// Track artist, then album, disc and track number.
    Artist,
    /// Album, then disc and track number.
    Album,
    /// One shuffle per walk, kept across its pages.
    Random,
}

/// Whether a list keeps the items in its `formats` or the ones in none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FormatMode {
    /// Only items in one of the formats.
    With,
    /// Only items in none of them.
    Without,
}

/// Which side of `min_tracks` a list keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TracksMode {
    /// `min_tracks` tracks or more.
    AtLeast,
    /// Fewer than `min_tracks` tracks.
    Below,
}

/// Which side of `rating` a list keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RatingMode {
    /// `rating` stars or more.
    AtLeast,
    /// `rating` stars or fewer.
    AtMost,
}

/// Where a page of the album, artist or track list starts, and how long it
/// is. A page starts at the top, after a cursor, or at a position.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListPageQuery {
    /// Page size, default 50: 1-200 albums or artists, 1-500 tracks.
    pub limit: Option<i64>,
    /// The `next` of the page before, with the same filters, sort and
    /// order. Absent for the first page. Not with `offset` or `seed`.
    pub after: Option<String>,
    /// The position of the page's first row in the list, from 0, with the
    /// same filters, sort and order. At or past the end the page is empty.
    /// The page's `next` reads on from it. Not with `after`.
    pub offset: Option<i64>,
    /// The shuffle `sort=random` reads. Without one, a first page draws its
    /// own and its `next` carries it on; pass the same seed with every
    /// `offset` to read one shuffle by position. Not with `after`.
    pub seed: Option<u32>,
}

/// The first letter a name-sorted list files a row under, by the folded
/// text the list sorts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum LetterKey {
    /// No text, or a first character before `a`: digits, spaces and most
    /// punctuation.
    #[serde(rename = "#")]
    Hash,
    A,
    B,
    C,
    D,
    E,
    F,
    G,
    H,
    I,
    J,
    K,
    L,
    M,
    N,
    O,
    P,
    Q,
    R,
    S,
    T,
    U,
    V,
    W,
    X,
    Y,
    Z,
    /// A first character after `z`: other scripts, curly quotes, `{`, `~`,
    /// and letters folding keeps, such as `æ`.
    #[serde(rename = "other")]
    Other,
}

impl LetterKey {
    /// Every letter in ascending list order. The store counts rows per
    /// letter in this order.
    pub const ALL: [LetterKey; 28] = [
        Self::Hash,
        Self::A,
        Self::B,
        Self::C,
        Self::D,
        Self::E,
        Self::F,
        Self::G,
        Self::H,
        Self::I,
        Self::J,
        Self::K,
        Self::L,
        Self::M,
        Self::N,
        Self::O,
        Self::P,
        Self::Q,
        Self::R,
        Self::S,
        Self::T,
        Self::U,
        Self::V,
        Self::W,
        Self::X,
        Self::Y,
        Self::Z,
        Self::Other,
    ];
}

/// One letter of a list's index: where its rows start and how many there
/// are.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LetterBucket {
    /// The letter.
    pub key: LetterKey,
    /// The position of the letter's first row in the list, from 0: the
    /// `offset` that reads it.
    pub position: u64,
    /// The letter's rows, which follow one another from `position`.
    pub count: u64,
}

/// The letter index of a list sorted by a name, in the list's own order:
/// `#`, A to Z, then `other` ascending, the other way round descending.
/// Letters with no rows are left out, and a list sorted by anything else
/// has none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LetterIndex {
    /// The letters holding rows, in the list's order.
    pub letters: Vec<LetterBucket>,
}

/// Album list filters and order. Unknown `sort` values fail with
/// INVALID_INPUT.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AlbumQuery {
    /// Which part of the library to list, default `mine`. `nobody` is for
    /// administrators.
    pub view: Option<LibraryViewKind>,
    /// Only copies whose accepted edition has tracks no file holds, read
    /// from the release documents on file.
    pub missing_tracks: Option<bool>,
    /// Default `name`.
    pub sort: Option<AlbumListSort>,
    /// Default `asc`.
    pub order: Option<ListOrder>,
    /// Title/artist substring filter, case folded.
    pub q: Option<String>,
    /// Restrict to one album artist.
    pub artist_id: Option<String>,
    /// Restrict to one decade start year, e.g. 1990.
    pub decade: Option<i64>,
    /// Restrict to albums holding an indexed track tagged with this genre
    /// (case folded).
    pub genre: Option<String>,
    /// Restrict to albums released in or after this year (1800-2100).
    pub year_from: Option<i64>,
    /// Restrict to albums released in or before this year (1800-2100).
    pub year_to: Option<i64>,
    /// Restrict to albums whose primary track format is lossless (`true`) or
    /// lossy (`false`).
    pub lossless: Option<bool>,
    /// Restrict to one primary track format, e.g. `flac`. Blank reads as
    /// absent; matching is case-insensitive. `formats` wins when both are
    /// given.
    pub format: Option<String>,
    /// Primary track formats, comma-separated, e.g. `flac,mp3`; matching is
    /// case-insensitive. See `format_mode`.
    pub formats: Option<String>,
    /// Default `with`.
    pub format_mode: Option<FormatMode>,
    /// Only albums with at least this many indexed tracks, 1-10000. See
    /// `tracks_mode`.
    pub min_tracks: Option<u32>,
    /// Default `at_least`.
    pub tracks_mode: Option<TracksMode>,
    /// Only albums the caller rated, 1-5 stars. See `rating_mode`; albums
    /// they did not rate are left out.
    pub rating: Option<u8>,
    /// Default `at_least`.
    pub rating_mode: Option<RatingMode>,
    /// Only the caller's favourites. Without `sort`, the newest favourite
    /// comes first, and `order=asc` puts the oldest first.
    pub favorites: Option<bool>,
    /// JSON-encoded compound rule group (`AlbumRuleGroup`, max 4096 bytes, 1-8 rules).
    pub rule_group: Option<String>,
}

/// Page query for an artist's albums and appearances.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct CursorQuery {
    /// Page size, 1-1000. Default 200.
    pub limit: Option<i64>,
    /// The `next` of the page before. Absent for the first page.
    pub after: Option<String>,
}

/// Track list query for album and genre scopes.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PageQuery {
    /// Page size, 1-1000. Default 200.
    pub limit: Option<i64>,
    /// Page start. Default 0.
    pub offset: Option<i64>,
}

/// Whether a list page carries the caller's play figures.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PlayStatsQuery {
    /// Include the caller's play count and most recent play time for each
    /// item on this page.
    #[serde(default)]
    pub include_play_stats: bool,
    /// Include this page's server play counts. Administrators only.
    #[serde(default)]
    pub include_server_plays: bool,
}

/// Whether a list page carries aggregate server play counts.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ServerPlaysQuery {
    /// Include this page's server play counts. Administrators only.
    #[serde(default)]
    pub include_server_plays: bool,
}

/// Artist list filters and order.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ArtistQuery {
    /// Which part of the library to list, default `mine`. `nobody` is for
    /// administrators.
    pub view: Option<LibraryViewKind>,
    /// Default `name`.
    pub sort: Option<ArtistListSort>,
    /// Default `asc`.
    pub order: Option<ListOrder>,
    /// Name substring filter, case folded.
    pub q: Option<String>,
    /// Default `all`.
    pub scope: Option<ArtistListScope>,
    /// Only artists with at least this many indexed tracks in the library,
    /// 1-10000: the tracks credited to them and the tracks on the albums
    /// they lead, each once. The scope totals count the same artists. See
    /// `tracks_mode`.
    pub min_tracks: Option<u32>,
    /// Default `at_least`.
    pub tracks_mode: Option<TracksMode>,
    /// Only artists the caller rated, 1-5 stars. See `rating_mode`;
    /// artists they did not rate are left out.
    pub rating: Option<u8>,
    /// Default `at_least`.
    pub rating_mode: Option<RatingMode>,
    /// Only the caller's favourites. Without `sort`, the newest favourite
    /// comes first, and `order=asc` puts the oldest first.
    pub favorites: Option<bool>,
    /// JSON-encoded compound rule group (`ArtistRuleGroup`, max 4096 bytes, 1-8 rules).
    pub rule_group: Option<String>,
}

/// Track list filters and order.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct TrackQuery {
    /// Which part of the library to list, default `mine`. `nobody` is for
    /// administrators.
    pub view: Option<LibraryViewKind>,
    /// Default `title`.
    pub sort: Option<TrackListSort>,
    /// Default `asc`.
    pub order: Option<ListOrder>,
    /// Title/artist/album substring filter, case folded.
    pub q: Option<String>,
    /// Restrict to one album.
    pub album_id: Option<String>,
    /// Restrict to one credited artist.
    pub artist_id: Option<String>,
    /// Restrict to one genre tag, case folded.
    pub genre: Option<String>,
    /// Track formats, comma-separated, e.g. `flac,mp3`; matching is
    /// case-insensitive. See `format_mode`.
    pub formats: Option<String>,
    /// Default `with`.
    pub format_mode: Option<FormatMode>,
    /// Restrict to tracks encoded in a lossless codec (`true`, including ALAC)
    /// or a lossy codec (`false`).
    pub lossless: Option<bool>,
    /// Only tracks the caller rated, 1-5 stars. See `rating_mode`; tracks
    /// they did not rate are left out.
    pub rating: Option<u8>,
    /// Default `at_least`.
    pub rating_mode: Option<RatingMode>,
    /// Only the caller's favourites. Without `sort`, the newest favourite
    /// comes first, and `order=asc` puts the oldest first.
    pub favorites: Option<bool>,
    /// JSON-encoded compound rule group (`TrackRuleGroup`, max 4096 bytes, 1-16 rules).
    pub rule_group: Option<String>,
}
