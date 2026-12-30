//! The views and records the Jellyfin routes exchange with what they call.
//!
//! - Auth: the routes name the app-password store,
//!   [`droppedneedle_auth::compat_auth::prod::CompatPasswords`],
//!   directly; this file only adds the thin [`Principal`] view over its
//!   `JellyfinUser`. Login bodies reuse `compat_auth`'s
//!   `login_echo_json`, so the Finamp/Manet login contract has one owner.
//! - Library reads:
//!   [`JellyfinLibrary`](crate::jellyfin::library::JellyfinLibrary).
//!   The routes describe one page ([`TrackFilter`], [`AlbumFilter`],
//!   [`ItemSort`], start, limit) and the library answers that page plus the
//!   match total, so it filters, orders and pages in SQL and the routes
//!   shape only the page.
//! - Streaming: [`GatewayAudio`](crate::audio::GatewayAudio)
//!   over the stream gateway, which makes the one transcode decision (byte
//!   contract, ffmpeg pipe, concurrency leases). The routes only translate
//!   Jellyfin's parameters into
//!   [`StreamParams`](droppedneedle_media::stream::engine::StreamParams).
//! - Ids: [`CatalogIds`](crate::jellyfin::library::CatalogIds),
//!   the stored ids, album and artist ids made with the data key.
//! - Playback sessions:
//!   [`CompatPlayback`](crate::playback::CompatPlayback)
//!   (presence and scrobble forwarding).

use droppedneedle_auth::compat_auth::jellyfin::{JellyfinUser, PolicyFacts, effective_name};
use droppedneedle_auth::{LibrarySetting, Role};
use droppedneedle_catalog::local::player::AlbumArtistCredit;
use droppedneedle_catalog::local::view::LibraryView;

use super::models::UserDto;

// ===== Auth =====

/// Authenticated caller: id, display name, role, and the presented token
/// (needed to embed `api_key` in `DirectStreamUrl`).
#[derive(Clone)]
pub struct Principal {
    pub id: String,
    pub name: String,
    pub role: String,
    /// The account's library setting, read with the role.
    pub library: LibrarySetting,
    pub token: String,
    /// When the presented app password was last used before this request,
    /// unix seconds.
    pub last_used_at: Option<i64>,
}

impl std::fmt::Debug for Principal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Principal")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("role", &self.role)
            .field("library", &self.library)
            .field("token", &"[REDACTED]")
            .field("last_used_at", &self.last_used_at)
            .finish()
    }
}

impl Principal {
    /// Build from `compat_auth`'s user; the name comes from
    /// `effective_name`.
    pub fn from_user(user: &JellyfinUser, token: &str) -> Self {
        Self {
            id: user.id.clone(),
            name: effective_name(user).to_owned(),
            role: user.role.clone(),
            library: user.library,
            token: token.to_owned(),
            last_used_at: user.last_used_at,
        }
    }

    /// The caller's own library, which their lists keep.
    pub fn view(&self) -> LibraryView {
        LibraryView::of_app(&self.id, Role::from_stored(&self.role), self.library)
    }

    /// Whether the caller may play only what their library holds approved.
    pub fn restricted(&self) -> bool {
        self.library.restricted(Role::from_stored(&self.role))
    }

    /// The full non-null user object strict clients hard-cast on (Finamp
    /// #144/#376, Manet `EnableAllFolders`). `now` is the time of this
    /// request in unix seconds. An app password with no recorded use is
    /// being used for the first time by this request, so its last use is
    /// `now` as well.
    pub fn user_dto(&self, server_id: &str, now: f64, policy: PolicyFacts) -> UserDto {
        let last_used = self.last_used_at.map_or(now, |at| at as f64);
        UserDto {
            id: self.id.clone(),
            name: self.name.clone(),
            server_id: server_id.to_owned(),
            has_password: true,
            has_configured_password: true,
            has_configured_easy_password: false,
            enable_auto_login: false,
            last_login_date: super::builders::iso_o(Some(last_used)),
            last_activity_date: super::builders::iso_o(Some(now)),
            configuration: super::models::UserConfiguration::default(),
            policy: super::models::UserPolicy::for_user(self.role == "admin", policy),
        }
    }
}

// ===== Library views =====

/// Ticks per second.
pub const TICKS_PER_SECOND: i64 = 10_000_000;

/// Track row the builders shape into an `Audio` DTO.
#[derive(Debug, Clone, Default)]
pub struct TrackView {
    pub file_id: String,
    pub title: String,
    pub duration_seconds: Option<f64>,
    pub year: Option<i32>,
    pub track_number: Option<i32>,
    pub disc_number: Option<i32>,
    pub album_title: Option<String>,
    /// Local album id.
    pub album_id: Option<String>,
    pub artist_name: Option<String>,
    /// Local id of the track artist.
    pub artist_id: Option<String>,
    pub album_artist_name: Option<String>,
    /// Local id of the album artist.
    pub album_artist_id: Option<String>,
    /// All credited live album artists in tag position order.
    pub album_artists: Vec<AlbumArtistCredit>,
    pub genres: Vec<String>,
    pub file_format: Option<String>,
    /// Source bitrate in kbps.
    pub bitrate: Option<u32>,
    pub channels: Option<u32>,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u32>,
    pub file_size_bytes: Option<u64>,
    /// Unix seconds added.
    pub created_at: Option<f64>,
    pub recording_mbid: Option<String>,
    /// MusicBrainz ids of the track artist, the album artist, and the
    /// album's release group and release: the accepted match's, else the
    /// ones the files' tags agree on (the album artist's accepted only).
    pub artist_musicbrainz_id: Option<String>,
    pub album_artist_musicbrainz_id: Option<String>,
    pub release_group_mbid: Option<String>,
    pub release_mbid: Option<String>,
    /// Path under the track's own library folder (the Subsonic `path`),
    /// never a host path.
    pub path: Option<String>,
    /// Caller-scoped favorite flag, filled by the read methods.
    pub starred: bool,
    /// Caller-scoped play state, with the caller's played and unplayed
    /// marks weighed in: played, play count, and the last play in unix
    /// seconds.
    pub played: bool,
    pub play_count: u64,
    pub last_played: Option<f64>,
    /// `AlbumPrimaryImageTag` of the owning album, when it has art.
    pub album_image_tag: Option<String>,
    /// The track's file carries lyrics (a `.lrc` beside it or a tag).
    pub has_lyrics: bool,
    /// Curated acoustic sound tags hydrated from `library_track_sound_tags` when sound analysis is on.
    pub tags: Vec<String>,
}

/// One track's lyrics, as the lyrics address answers them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LyricsView {
    /// Lines in order: text plus the start in milliseconds, when timed.
    pub lines: Vec<(String, Option<i64>)>,
    /// True when the lines carry timestamps.
    pub synced: bool,
}

/// One track, album or artist, as the browse reads give it.
#[derive(Debug, Clone)]
pub enum ItemView {
    Track(Box<TrackView>),
    Album(Box<AlbumView>),
    Artist(Box<ArtistView>),
}

/// A library or id read failed, which is never absence. It answers through
/// the compat boundary, status only: a busy database 503 with
/// `Retry-After`, anything else 500. The text is the cause, for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadFailed {
    /// The database was too busy to answer in time.
    Busy(String),
    /// Any other failure.
    Failed(String),
}

impl From<ReadFailed> for droppedneedle_kernel::error::ApiError {
    fn from(failed: ReadFailed) -> Self {
        use droppedneedle_kernel::error::Unavailable;
        match failed {
            ReadFailed::Busy(cause) => Self::unavailable(Unavailable::ServerBusy, cause),
            ReadFailed::Failed(cause) => Self::internal(cause),
        }
    }
}

/// Album row.
#[derive(Debug, Clone, Default)]
pub struct AlbumView {
    /// Local album id: the Jellyfin item id and image tag come from it.
    pub id: String,
    /// MusicBrainz release group: the accepted match's, else the one the
    /// album's files' tags agree on.
    pub release_group_mbid: Option<String>,
    /// MusicBrainz release, the same way.
    pub release_mbid: Option<String>,
    /// MusicBrainz id of the album artist, when identified.
    pub artist_musicbrainz_id: Option<String>,
    pub title: String,
    pub artist_name: Option<String>,
    /// Local id of the album artist.
    pub artist_id: Option<String>,
    /// All credited live album artists in tag position order.
    pub album_artists: Vec<AlbumArtistCredit>,
    pub year: Option<i32>,
    /// Original release date, `YYYY[-MM[-DD]]`, when the catalog has one.
    pub release_date: Option<String>,
    pub genres: Vec<String>,
    pub track_count: usize,
    pub total_duration_seconds: Option<f64>,
    /// Unix seconds added.
    pub date_added: Option<f64>,
    pub starred: bool,
    /// Caller-scoped play state, as for a track: played once every
    /// streamable track on it is.
    pub played: bool,
    pub play_count: u64,
    pub last_played: Option<f64>,
    /// `ImageTags.Primary`, when the album has art.
    pub image_tag: Option<String>,
}

/// Artist row.
#[derive(Debug, Clone, Default)]
pub struct ArtistView {
    /// Local artist id: the Jellyfin item id and image tag come from it.
    pub id: String,
    /// Accepted MusicBrainz artist id, when the artist has one.
    pub artist_mbid: Option<String>,
    pub name: String,
    /// Albums the artist leads.
    pub album_count: usize,
    /// Albums the artist appears on without leading them.
    pub appearance_album_count: usize,
    /// Playable tracks crediting the artist as track or album artist.
    pub track_count: usize,
    /// Summed length of those tracks. This is what Jellyfin 10.10.6 means
    /// by an artist's `RunTimeTicks`: `MetadataService`
    /// `UpdateCumulativeRunTimeTicks` sums the non-folder children that
    /// `ArtistMetadataService.GetChildrenForMetadataUpdates` returns, the
    /// items tagged with the artist as artist or album artist
    /// (`SqliteItemRepository`, `ArtistIds`, `Type<=1`).
    pub total_duration_seconds: f64,
    /// Unix seconds added.
    pub date_added: Option<f64>,
    pub starred: bool,
    /// `ImageTags.Primary`, when the artist has an image.
    pub image_tag: Option<String>,
}

/// Genre row.
#[derive(Debug, Clone, Default)]
pub struct GenreView {
    pub name: String,
    pub song_count: usize,
}

/// Playlist browse row. Quirk (v2): counts are streamable entries only, to match
/// the served `/Items` listing.
#[derive(Debug, Clone, Default)]
pub struct PlaylistView {
    pub id: String,
    pub name: String,
    pub track_count: usize,
    pub total_duration_seconds: Option<f64>,
}

/// One playlist entry: the per-entry remove/reorder handle plus the linked
/// library file (entries without one are never served).
#[derive(Debug, Clone)]
pub struct PlaylistEntry {
    pub id: String,
    pub file_id: Option<String>,
}

/// Playlist detail for the Items/add/remove/move routes.
#[derive(Debug, Clone, Default)]
pub struct PlaylistDetail {
    pub id: String,
    pub name: String,
    pub entries: Vec<PlaylistEntry>,
    /// Whether every user may read it (the playlist's public flag).
    pub open_access: bool,
}

/// Served image bytes plus content type.
#[derive(Debug, Clone)]
pub struct CoverBytes {
    pub bytes: Vec<u8>,
    pub content_type: String,
}

/// Artist listing scope: every artist with music vs album artists
/// (`/Artists` vs `/Artists/AlbumArtists`). Empty artist rows are never
/// listed: player apps would show them as artists with nothing in them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtistScope {
    All,
    Album,
}

/// Why a library write was refused. The routes answer 404, 403, 400, 409,
/// 503 or 500.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteRefusal {
    /// The item does not exist for this caller.
    NotFound,
    /// The item is not the caller's to change.
    Forbidden,
    /// Bad input.
    Invalid,
    /// Valid input against the wrong state.
    Conflict,
    /// The database was too busy and nothing was written; the text is for
    /// the log only.
    Busy(String),
    /// Server fault; the text is for the log only.
    Failed(String),
}

/// Track filters for one page; every set field narrows.
#[derive(Debug, Clone, Default)]
pub struct TrackFilter {
    /// Tracks of one album.
    pub album: Option<String>,
    /// Tracks crediting any of these artists.
    pub artists: Vec<String>,
    /// Tracks on albums by any of these album artists.
    pub album_artists: Vec<String>,
    /// Title, artist or album substring, case-insensitive.
    pub search: Option<String>,
    /// Only tracks that are played for the caller (`true`) or not
    /// (`false`).
    pub played: Option<bool>,
    /// Only tracks favorited by the caller.
    pub favorites: bool,
}

/// Album filters for one page; every set field narrows.
#[derive(Debug, Clone, Default)]
pub struct AlbumFilter {
    /// Albums by any of these album artists.
    pub artists: Vec<String>,
    /// Albums where one of these artists is credited on a track but is not
    /// the album artist ("appears on").
    pub appears_on: Vec<String>,
    /// Title or artist substring, case-insensitive.
    pub search: Option<String>,
    /// Only albums that are played for the caller (`true`) or not
    /// (`false`).
    pub played: Option<bool>,
    /// Only albums favorited by the caller.
    pub favorites: bool,
}

/// Page order. The play-history keys (`DatePlayed`, `PlayCount`) keep
/// every item: what the caller never played sorts last
/// when descending.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemSort {
    /// The library's own order: title for tracks and albums.
    Catalog,
    /// Disc then track number (one album's running order).
    Disc,
    /// Most recently favorited first.
    Favorited,
    /// One `SortBy` key, ascending or (`true`) descending.
    By(super::params::SortKey, bool),
}

impl ItemSort {
    /// Map a Jellyfin item sort onto a catalog track order.
    pub fn track_order(
        self,
        seed: impl FnOnce() -> u32,
    ) -> droppedneedle_catalog::local::player::TrackOrder {
        use droppedneedle_catalog::local::player::TrackOrder;
        match self {
            Self::Catalog => TrackOrder::Title,
            Self::Disc => TrackOrder::Disc,
            Self::Favorited => TrackOrder::Favorited,
            Self::By(key, descending) => match order_key(key) {
                Some(key) => TrackOrder::By(key, descending),
                None => TrackOrder::Shuffle(seed()),
            },
        }
    }

    /// Map a Jellyfin item sort onto a catalog album order.
    pub fn album_order(
        self,
        seed: impl FnOnce() -> u32,
    ) -> droppedneedle_catalog::local::player::AlbumOrder {
        use droppedneedle_catalog::local::player::AlbumOrder;
        match self {
            Self::Catalog | Self::Disc => AlbumOrder::Title,
            Self::Favorited => AlbumOrder::Favorited,
            Self::By(key, descending) => match order_key(key) {
                Some(key) => AlbumOrder::By(key, descending),
                None => AlbumOrder::Shuffle(seed()),
            },
        }
    }

    /// The caller, when this sort reads their play history.
    pub fn history_user(self, user_id: &str) -> Option<String> {
        matches!(self, Self::By(key, _) if key.is_history()).then(|| user_id.to_owned())
    }

    /// Map a Jellyfin item sort onto a catalog favorite-artist sort.
    pub fn favorite_artist_order(
        self,
        seed: impl FnOnce() -> u32,
    ) -> droppedneedle_catalog::local::player_favorites::FavoriteArtistOrder {
        use super::params::SortKey;
        use droppedneedle_catalog::local::player_favorites::FavoriteArtistOrder;
        match self {
            Self::Favorited => FavoriteArtistOrder::FavoritedDesc,
            Self::By(SortKey::Title, true) => FavoriteArtistOrder::NameDesc,
            Self::By(SortKey::Recent, false) => FavoriteArtistOrder::AddedAsc,
            Self::By(SortKey::Recent, true) => FavoriteArtistOrder::AddedDesc,
            Self::By(SortKey::Random, _) => FavoriteArtistOrder::Shuffle(seed()),
            _ => FavoriteArtistOrder::NameAsc,
        }
    }
}

fn order_key(
    key: super::params::SortKey,
) -> Option<droppedneedle_catalog::local::player::OrderKey> {
    use super::params::SortKey;
    use droppedneedle_catalog::local::player::OrderKey;
    match key {
        SortKey::Recent => Some(OrderKey::Added),
        SortKey::Title => Some(OrderKey::Title),
        SortKey::Year | SortKey::PremiereDate => Some(OrderKey::Year),
        SortKey::DatePlayed => Some(OrderKey::LastPlayed),
        SortKey::PlayCount => Some(OrderKey::PlayCount),
        SortKey::Random => None,
    }
}

/// The most items one Jellyfin list answers, whatever its `Limit` says
/// (`Limit=0` and a missing `Limit` included). Every item of a page is
/// built in memory before the answer is sent, so an unbounded ask would
/// hold a large library at once. `TotalRecordCount` still counts every
/// match, so an app that pages gets the rest.
pub const MAX_ITEMS: usize = 20_000;

// ===== Streaming =====

/// Served audio: status, headers, body (in memory or streamed).
#[derive(Debug, Clone)]
pub struct ByteOutcome {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: crate::body::AudioBody,
}

// ===== Playback sessions =====

/// Whether a stop report counts as a play: an
/// omitted position counts; otherwise past 90% or within a second of the
/// end. `Failed` stops never reach this check.
pub fn should_scrobble(position_ticks: Option<i64>, runtime_ticks: Option<i64>) -> bool {
    let Some(position) = position_ticks else {
        return true;
    };
    if let Some(runtime) = runtime_ticks
        && runtime > 0
    {
        if position as f64 / runtime as f64 * 100.0 > 90.0 {
            return true;
        }
        if position >= runtime - TICKS_PER_SECOND {
            return true;
        }
    }
    false
}
