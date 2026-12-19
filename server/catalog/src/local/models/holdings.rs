//! Wire shapes for changing a library: a person's own Add and Remove, and
//! an admin's library setting, add and places for each account.

use droppedneedle_auth::LibraryMode;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{AlbumPlace, LibraryPlace};

/// The most albums one Add, Remove or admin add names.
pub const MAX_LIBRARY_ALBUMS: usize = 100;
/// The most accounts one admin add names.
pub const MAX_LIBRARY_PEOPLE: usize = 50;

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
