//! Wire shapes for changing a library: a person's own Add and Remove, and
//! an admin's library setting, add and places for each account.

use droppedneedle_auth::LibraryMode;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{AlbumPlace, AlbumQuery, FormatMode, LibraryPlace, RatingMode, TracksMode};

/// The most albums one Add, Remove or admin add names.
pub const MAX_LIBRARY_ALBUMS: usize = 100;
/// The most songs one Add or Remove names.
pub const MAX_LIBRARY_TRACKS: usize = 500;
/// The most accounts one admin add names.
pub const MAX_LIBRARY_PEOPLE: usize = 50;
/// The most albums one filtered bulk-add request may exclude by id.
pub const MAX_LIBRARY_EXCLUDE_ALBUMS: usize = 1000;

/// Albums to add to or remove from the caller's library: 1-100 local album
/// ids. An id of a merged album acts on the album that took its place.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct LibraryAlbumIds {
    /// Local album ids, 1-100.
    pub album_ids: Vec<String>,
}

/// What an Add did, one entry per album named, in the order given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct LibraryAddResponse {
    /// Each album id as given and where it stands in the caller's library
    /// now: `yours`, `waiting` (an ask an admin decides), or `not_held` for
    /// an id the server holds no music of (nothing was written for it).
    pub albums: Vec<AlbumPlace>,
}

/// What a person had of an album they took out: what an Undo sends back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RemovedAlbum {
    /// The album.
    pub album_id: String,
    /// They had the whole album, so songs that reach it later were theirs
    /// too; else only a part of it.
    pub whole: bool,
    /// Of a whole album the songs they had taken out of it, of a part the
    /// songs they had.
    pub track_ids: Vec<String>,
}

/// What a Remove took out: the albums that were in the caller's library.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct LibraryRemoveResponse {
    /// Each as it was, to undo the Remove with.
    pub removed: Vec<RemovedAlbum>,
}

/// Albums to put back as a Remove answered them, 1-100.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct LibraryRestore {
    /// The `removed` entries of the Remove to undo.
    pub albums: Vec<RemovedAlbum>,
}

/// Songs to add to or take out of the caller's library, 1-500.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct LibraryTrackIds {
    /// Local track ids, 1-500.
    pub track_ids: Vec<String>,
}

/// Where one song stands in the caller's library.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct TrackPlace {
    /// The track id as given.
    pub id: String,
    /// `yours`, `waiting`, `on_server`, or `not_held` for an id the server
    /// cannot play (nothing was written for it).
    pub place: LibraryPlace,
}

/// What adding or taking out songs did, one entry per song named, in the
/// order given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct LibraryTracksResponse {
    /// Each song and where it stands now.
    pub tracks: Vec<TrackPlace>,
}

/// An account's library setting, as an admin sets it.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct AccountLibraryUpdate {
    /// Which albums the account's library shows. A switch from the whole
    /// library to an own one starts it with the albums the person's
    /// requests brought and those of songs in their own playlists.
    pub library_mode: LibraryMode,
    /// Whether the account's adds from the server wait for an admin. Only a
    /// plain user's do; it is kept for a trusted person or an admin and
    /// counts again after a demotion.
    pub adds_need_approval: bool,
}

/// An account's library setting after a change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AccountLibrary {
    /// The account.
    pub user_id: String,
    /// Which albums its library shows.
    pub library_mode: LibraryMode,
    /// Whether its adds wait for an admin, as stored.
    pub adds_need_approval: bool,
}

/// Albums an admin adds to people's libraries.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct AdminLibraryAdd {
    /// Local album ids, 1-100.
    pub album_ids: Vec<String>,
    /// Account ids, 1-50.
    pub user_ids: Vec<String>,
}

/// Where one album stands in one account's library.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct PersonAlbumPlace {
    /// The account.
    pub user_id: String,
    /// The album id as given.
    pub album_id: String,
    /// Where it stands in that account's library now.
    pub place: LibraryPlace,
}

/// What an admin add did: each named account and album, accounts in the
/// order given, each with the albums in the order given. Unknown accounts
/// are left out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AdminLibraryAddResponse {
    /// Each account and album and where it stands now.
    pub added: Vec<PersonAlbumPlace>,
}

/// One account as the "Add to someone's library" picker shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AlbumPerson {
    /// The account.
    pub user_id: String,
    /// Its display name.
    pub display_name: String,
    /// Which albums its library shows. With `on_server`, `whole` means the
    /// person removed the album, `own` that they never added it.
    pub library_mode: LibraryMode,
    /// Where the album stands in that account's library.
    pub place: LibraryPlace,
}

/// Every account with where one album stands in its library, by display
/// name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AlbumPeopleResponse {
    /// The accounts.
    pub people: Vec<AlbumPerson>,
}

/// Album list filters carried by a bulk add-from-view request. Mirrors the
/// filter fields of [`AlbumQuery`]; the view itself is fixed by the route.
#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
pub struct AlbumSelectionFilter {
    /// Only copies whose accepted edition has tracks no file holds.
    pub missing_tracks: Option<bool>,
    /// Title/artist substring filter, case folded.
    pub q: Option<String>,
    /// Restrict to one album artist.
    pub artist_id: Option<String>,
    /// Restrict to one decade start year, e.g. 1990.
    pub decade: Option<i64>,
    /// Restrict to albums holding an indexed track tagged with this genre.
    pub genre: Option<String>,
    /// Restrict to albums released in or after this year (1800-2100).
    pub year_from: Option<i64>,
    /// Restrict to albums released in or before this year (1800-2100).
    pub year_to: Option<i64>,
    /// Restrict to albums whose primary track format is lossless (`true`) or lossy (`false`).
    pub lossless: Option<bool>,
    /// Restrict to one primary track format, e.g. `flac`.
    pub format: Option<String>,
    /// Primary track formats, comma-separated, e.g. `flac,mp3`.
    pub formats: Option<String>,
    /// Default `with`.
    pub format_mode: Option<FormatMode>,
    /// Only albums with at least this many indexed tracks, 1-10000.
    pub min_tracks: Option<u32>,
    /// Default `at_least`.
    pub tracks_mode: Option<TracksMode>,
    /// Only albums the caller rated, 1-5 stars.
    pub rating: Option<u8>,
    /// Default `at_least`.
    pub rating_mode: Option<RatingMode>,
    /// Only the caller's favourites.
    pub favorites: Option<bool>,
    /// JSON-encoded compound rule group (`AlbumRuleGroup`, max 4096 bytes, 1-8 rules).
    pub rule_group: Option<String>,
}

impl From<AlbumSelectionFilter> for AlbumQuery {
    fn from(filter: AlbumSelectionFilter) -> Self {
        Self {
            view: None,
            missing_tracks: filter.missing_tracks,
            sort: None,
            order: None,
            q: filter.q,
            artist_id: filter.artist_id,
            decade: filter.decade,
            genre: filter.genre,
            year_from: filter.year_from,
            year_to: filter.year_to,
            lossless: filter.lossless,
            format: filter.format,
            formats: filter.formats,
            format_mode: filter.format_mode,
            min_tracks: filter.min_tracks,
            tracks_mode: filter.tracks_mode,
            rating: filter.rating,
            rating_mode: filter.rating_mode,
            favorites: filter.favorites,
            rule_group: filter.rule_group,
        }
    }
}

/// Bulk admin add of every album matching the "In nobody's library" view
/// (minus optional unticked exceptions) to 1-50 accounts.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct AdminLibraryAddFromView {
    /// Account ids, 1-50.
    pub user_ids: Vec<String>,
    /// Active album list filters.
    pub filter: Option<AlbumSelectionFilter>,
    /// Local album ids to leave out (0-1000).
    #[serde(default)]
    pub exclude_ids: Vec<String>,
}

/// What a bulk admin add from "In nobody's library" did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AdminLibraryBulkAddResponse {
    /// Matching albums considered after exclusions.
    pub albums: u32,
    /// Existing accounts whose library changed.
    pub users: u32,
    /// Total account-album entries added or updated.
    pub added: u32,
}

/// Bulk add of every album on the server not yet in the caller's library
/// matching the active filters (minus optional unticked exceptions).
#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
pub struct MyLibraryAddFromView {
    /// Active album list filters.
    pub filter: Option<AlbumSelectionFilter>,
    /// Local album ids to leave out (0-1000).
    #[serde(default)]
    pub exclude_ids: Vec<String>,
}

/// What a bulk add from the server view did for the caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct MyLibraryBulkAddResponse {
    /// Albums that joined the caller's library at once.
    pub added: u32,
    /// Albums filed as asks waiting for an administrator.
    pub waiting: u32,
}
